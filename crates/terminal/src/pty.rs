//! The local PTY: a real shell process behind a pseudo terminal (R2).
//!
//! This is the only place that starts a process. Everything here is written so
//! that a failure is reported as what it is — a missing program, a permission
//! problem, an exit code — because the alternative, a session that looks open but
//! has nothing behind it, is the failure mode the requirement calls out.
//!
//! Reading happens on a dedicated thread: a PTY read blocks, and blocking the
//! window for as long as a shell is idle would freeze the whole application. The
//! reader hands chunks to the caller through a channel, and a second thread waits
//! for the exit status so an abnormal exit is noticed even when the shell prints
//! nothing on its way out.

use shellune_core::io_budget::{InputBudget, InputChunk};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use shellune_core::{LocalShell, SessionFailure};

use crate::metrics::GridSize;
use crate::shell::{self, ShellEnvironment};
use crate::shell_integration::{self, HostOs, IntegratedShell, ShellIntegration};

/// Value of the TERM variable handed to the shell.
///
/// Programs use it to decide which escape sequences they may send; claiming
/// 256 colours is what makes Vim and top use colour instead of monochrome.
pub const TERM_VALUE: &str = "xterm-256color";

/// Size of one read from the PTY.
const READ_BUFFER: usize = 8192;

/// How long the output has to stay quiet after the process exits before the exit is
/// reported, when the PTY does not end its output by itself.
///
/// On Linux and macOS the read ends as soon as the process is gone, so this is never
/// waited for there. Windows ConPTY keeps its output open until the pseudo console is
/// closed, so the last bytes are recognised by the pause after them instead.
const EXIT_SETTLE_QUIET: Duration = Duration::from_millis(50);

/// The longest the exit report waits for the last output, however busy the PTY is.
const EXIT_SETTLE_LIMIT: Duration = Duration::from_secs(1);

/// The longest a close waits for the session's own threads to end (R7).
///
/// The process is killed before the wait starts, so a thread that still has not
/// returned after this long is stuck in the system, not busy: the close reports
/// that instead of blocking the window forever or claiming a clean shutdown.
/// The bound is sized by what a healthy teardown really costs: a Windows console
/// host takes about three seconds to end after its client died and the pseudo
/// console was closed, and the reader cannot leave its pipe before the host does -
/// a tighter bound would report that ordinary latency as a stuck thread.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest a close waits for a thread whose end is its own (R7).
///
/// The writer, the waiter and the master close have nothing to wait on once the
/// process is dead and the channels are dropped: a healthy end is milliseconds.
/// Two seconds is therefore already a stuck thread, not a busy one - and each
/// thread waits inside a budget of its own, so one stall cannot eat the time
/// another thread legitimately needs.
const THREAD_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Why a shell could not be started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellLaunchError {
    /// The program does not exist.
    NotFound {
        /// Program that was requested.
        program: String,
    },
    /// The program exists but the system refused to run it.
    PermissionDenied {
        /// Program that was requested.
        program: String,
    },
    /// The PTY or the process could not be created for another reason.
    Failed {
        /// Program that was requested.
        program: String,
        /// What the system reported.
        reason: String,
    },
}

impl ShellLaunchError {
    /// The program this error is about.
    #[must_use]
    pub fn program(&self) -> &str {
        match self {
            Self::NotFound { program }
            | Self::PermissionDenied { program }
            | Self::Failed { program, .. } => program,
        }
    }
}

impl std::fmt::Display for ShellLaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { program } => {
                write!(
                    formatter,
                    "the shell '{program}' was not found on this machine"
                )
            }
            Self::PermissionDenied { program } => write!(
                formatter,
                "the shell '{program}' could not be started because access was denied"
            ),
            Self::Failed { program, reason } => {
                write!(
                    formatter,
                    "the shell '{program}' could not be started: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ShellLaunchError {}

impl ShellLaunchError {
    /// The session failure that records this launch problem.
    #[must_use]
    pub fn session_failure(&self) -> SessionFailure {
        match self {
            Self::NotFound { program } => SessionFailure::LocalShellUnavailable {
                shell: program.clone(),
            },
            Self::PermissionDenied { program } => SessionFailure::LocalShellPermissionDenied {
                shell: program.clone(),
            },
            Self::Failed { program, reason } => SessionFailure::LocalShellLaunchFailed {
                shell: program.clone(),
                reason: reason.clone(),
            },
        }
    }
}

/// How a shell process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExitReport {
    /// The process ended with status 0.
    Clean,
    /// The process ended with a non-zero status.
    Code {
        /// The status the system reported.
        code: i32,
    },
    /// The process was killed by a signal.
    Signal {
        /// Name of the signal.
        signal: String,
    },
}

impl ExitReport {
    /// Classifies a status the PTY reported.
    #[must_use]
    pub fn from_status(status: &portable_pty::ExitStatus) -> Self {
        if let Some(signal) = status.signal() {
            return Self::Signal {
                signal: signal.to_owned(),
            };
        }
        let code = i32::try_from(status.exit_code()).unwrap_or(i32::MAX);
        if code == 0 {
            Self::Clean
        } else {
            Self::Code { code }
        }
    }

    /// Whether the session ended in a way the user should be told about.
    #[must_use]
    pub fn is_abnormal(&self) -> bool {
        !matches!(self, Self::Clean)
    }

    /// The session failure this exit implies, if it is not a clean exit.
    #[must_use]
    pub fn session_failure(&self) -> Option<SessionFailure> {
        match self {
            Self::Clean => None,
            Self::Code { code } => Some(SessionFailure::ProcessExited { code: Some(*code) }),
            Self::Signal { signal } => Some(SessionFailure::ProcessSignalled {
                signal: signal.clone(),
            }),
        }
    }
}

/// Something that happened in the shell process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyEvent {
    /// Bytes the shell produced.
    Data(Vec<u8>),
    /// The shell ended.
    Exited(ExitReport),
    /// Reading or writing the PTY failed.
    ReadFailed(String),
}

/// Killing the shell's whole process tree, per platform (R7).
///
/// Terminating the shell alone leaves the programs it started behind: on Windows
/// `TerminateProcess` names one process, and a Unix shell that is killed does not
/// take its children with it. Both ends of that gap are closed here, each with the
/// mechanism the platform offers.
///
/// Windows puts the shell into a kill-on-close Job Object. Membership is inherited
/// by everything the shell starts afterwards, so closing the job's last handle ends
/// the tree, however deep it is. The handle is kept for the session's lifetime and
/// dropped exactly once, at the close.
///
/// One race is inherent to how the shell is spawned: `portable-pty` offers no
/// suspended creation, so between the process starting and the assignment a few
/// instructions of the shell run outside the job. A shell that managed to spawn a
/// child inside those microseconds would leave that child uncovered. The window is
/// the narrowest the available interface allows - the assignment happens before
/// `spawn_command`'s caller regains control, microseconds after the first thread
/// runs - and closing it entirely would need a spawn primitive the PTY library
/// does not expose.
#[cfg(windows)]
mod tree {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// A kill-on-close job that holds the shell and everything it started.
    ///
    /// The handle is the job's only reference this process owns: dropping it is
    /// what kills the tree, so it is dropped only in `close`, never before.
    pub struct JobObject(windows_sys::Win32::Foundation::HANDLE);

    // The handle is only ever closed or queried, never used concurrently in a way
    // the system would object to; the session owns it outright.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl JobObject {
        /// Creates the job and puts the process `pid` into it.
        ///
        /// Any step can refuse - a Windows older than 8 nests no jobs, and a
        /// process that is already in a job that forbids it cannot join another -
        /// and the caller falls back to killing the shell alone with the reason
        /// recorded, rather than pretending the tree is covered.
        pub fn holding(pid: u32) -> Result<Self, String> {
            // SAFETY: every handle is checked before use and closed exactly once,
            // either here on failure or in `Drop`.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(format!(
                        "the job object could not be created: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let mut information: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &raw const information as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    let error = std::io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(format!(
                        "the job object refused its kill-on-close limit: {error}"
                    ));
                }
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    let error = std::io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(format!(
                        "the shell process could not be opened for its job: {error}"
                    ));
                }
                let assigned = AssignProcessToJobObject(job, process);
                CloseHandle(process);
                if assigned == 0 {
                    let error = std::io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(format!(
                        "the shell refused to join the kill-on-close job: {error}"
                    ));
                }
                Ok(Self(job))
            }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// A running local shell attached to a PTY.
pub struct LocalSession {
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Sender<InputChunk>>,
    input_budget: InputBudget,
    stopped: Arc<AtomicBool>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    events: Option<Receiver<PtyEvent>>,
    /// Woken after every event the threads put in the channel.
    ready: OutputReady,
    grid: GridSize,
    /// What was added to the shell's own environment, and what could not be.
    environment: ShellEnvironment,
    /// The shell the integration was loaded into, when it was (R1).
    integrated: Option<IntegratedShell>,
    closed: bool,
    /// The shell's process id, for the Unix process-tree teardown. Windows covers
    /// the tree through the job below, which needs no pid after it is created.
    #[cfg(unix)]
    pid: Option<u32>,
    /// Unix: the shell's start time as the platform reported it at the spawn -
    /// clock ticks since boot on Linux, epoch seconds and microseconds on macOS.
    /// A pid that still exists at the close but was born at a different time is a
    /// recycled pid, and nothing may be signalled in the shell's name (R7).
    #[cfg(unix)]
    shell_start: Option<(u64, u64)>,
    /// macOS only: the shell's controlling terminal as libproc reported it at the spawn.
    /// Every process the shell starts in its session keeps the terminal - job
    /// control moves children across process groups, never across terminals - so
    /// the device is the membership test the teardown scans by, and it is recorded
    /// here because the shell itself may be gone before the close asks (R7).
    #[cfg(target_os = "macos")]
    shell_tdev: Option<u32>,
    /// Set by the waiter the moment the shell is reaped.
    ///
    /// A pid cannot be recycled while its process is un-reaped - alive or zombie,
    /// the pid is still taken - so an unreaped shell's pid needs no other identity
    /// evidence. Once the waiter has reaped it, only the recorded start time keeps
    /// a recycled pid from being signalled in the shell's name (R7).
    #[cfg(unix)]
    shell_reaped: Arc<AtomicBool>,
    /// Windows only: the kill-on-close job holding the shell's tree (R7).
    #[cfg(windows)]
    job: Option<tree::JobObject>,
    /// The writer and reader threads this session owns, joined at the close.
    threads: Vec<(&'static str, JoinHandle<()>)>,
    /// The waiter thread, joined before the master is dropped: the shell's death is
    /// what lets a Windows console host end, and closing the pseudo console while
    /// the shell still runs can block the closer instead (R7).
    waiter: Option<JoinHandle<()>>,
    /// The thread dropping the master, started early so the console close runs
    /// alongside the thread joins instead of eating their time.
    master_drop: Option<JoinHandle<()>>,
    /// What the close could not do, in the order it happened.
    close_notes: Vec<String>,
}

impl LocalSession {
    /// Starts a shell in a new PTY of the given size.
    ///
    /// On macOS the shell is started as a login shell and with the environment its
    /// own login files produce, because an application opened from the Dock has
    /// neither (R14, R15). Everywhere else the command is the one the caller asked
    /// for.
    ///
    /// # Errors
    ///
    /// Returns [`ShellLaunchError`] when the program is missing, not executable or
    /// when the PTY cannot be created. A session is only returned for a process that
    /// actually started.
    pub fn spawn(
        shell: &LocalShell,
        grid: GridSize,
        cwd: Option<&Path>,
    ) -> Result<Self, ShellLaunchError> {
        Self::spawn_integrated(shell, grid, cwd, None)
    }

    /// [`LocalSession::spawn`] with the shell integration loaded when `integration`
    /// is given and the shell is one it covers (R1).
    ///
    /// `None`, a shell the integration does not know, or scripts that could not be
    /// written start the shell exactly as [`LocalSession::spawn`] does;
    /// [`LocalSession::integrated_shell`] tells which happened.
    ///
    /// # Errors
    ///
    /// As [`LocalSession::spawn`].
    pub fn spawn_integrated(
        shell: &LocalShell,
        grid: GridSize,
        cwd: Option<&Path>,
        integration: Option<&ShellIntegration>,
    ) -> Result<Self, ShellLaunchError> {
        // A working directory the user configured for this shell has to exist: the
        // PTY layer would otherwise start the shell in the home directory without a
        // word, and the user would never learn the setting is wrong (R6). A directory
        // the caller passes keeps the old behaviour.
        if cwd.is_none()
            && let Some(directory) = shell.cwd()
            && !directory.is_dir()
        {
            return Err(ShellLaunchError::Failed {
                program: shell.program().to_owned(),
                reason: format!(
                    "the working directory {} does not exist",
                    directory.display()
                ),
            });
        }
        let (command, environment, integrated) =
            shell_command(shell, cwd, cfg!(target_os = "macos"), integration);
        let mut session = Self::spawn_command(command, grid, shell.program())?;
        session.environment = environment;
        session.integrated = integrated;
        Ok(session)
    }

    /// Starts an arbitrary command in a new PTY.
    ///
    /// Used by the session itself and by tests that need a program with a known
    /// exit status; the caller is responsible for the program name in errors.
    ///
    /// # Errors
    ///
    /// As [`LocalSession::spawn`].
    pub fn spawn_command(
        command: CommandBuilder,
        grid: GridSize,
        program: &str,
    ) -> Result<Self, ShellLaunchError> {
        let grid = grid.clamped();
        // The program is checked before the PTY is created: a missing program is
        // knowable without asking the system, and the answer is unambiguous.
        // Everything that only the system can know (permissions, a broken
        // installation) still comes from the spawn error below.
        let program = command.get_argv().first().map_or_else(
            || program.to_owned(),
            |arg| arg.to_string_lossy().into_owned(),
        );
        if !crate::shell::program_exists(&program) {
            return Err(ShellLaunchError::NotFound { program });
        }
        let program = program.as_str();
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(pty_size(grid))
            .map_err(|error| classify(error.as_ref(), program))?;

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| classify(error.as_ref(), program))?;
        let killer = child.clone_killer();
        let pid = child.process_id();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| classify(error.as_ref(), program))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|error| classify(error.as_ref(), program))?;

        // The tree teardown is set up while the shell is provably alive: a job the
        // shell never joined would kill nothing, and finding that out at the close
        // is too late to do anything about it.
        #[allow(unused_mut)]
        let mut close_notes: Vec<String> = Vec::new();
        #[cfg(windows)]
        let job = match pid {
            Some(pid) => match tree::JobObject::holding(pid) {
                Ok(job) => Some(job),
                Err(reason) => {
                    // The shell still ends with the session through the killer
                    // below; what is lost is only the cover of its children, and
                    // that is exactly what the note says.
                    close_notes.push(format!(
                        "the shell's children are not covered by the close: {reason}"
                    ));
                    None
                }
            },
            None => {
                close_notes.push(
                    "the shell's process id is unknown; only the shell itself can be killed"
                        .to_owned(),
                );
                None
            }
        };

        let (sender, receiver) = sync_channel(128);
        let ready = OutputReady::default();
        let sender = EventSender {
            tx: sender,
            ready: ready.clone(),
        };
        let stopped = Arc::new(AtomicBool::new(false));
        let (writer, writer_thread) = spawn_writer(writer, sender.clone(), stopped.clone());
        let progress = Arc::new(ReaderProgress::new());
        let reader_thread = spawn_reader(reader, sender.clone(), Arc::clone(&progress));
        let shell_reaped = Arc::new(AtomicBool::new(false));
        let waiter_thread = spawn_waiter(child, sender, progress, shell_reaped.clone());

        Ok(Self {
            master: Some(pair.master),
            writer: Some(writer),
            input_budget: InputBudget::default(),
            stopped,
            killer,
            events: Some(receiver),
            ready,
            grid,
            environment: ShellEnvironment::default(),
            integrated: None,
            closed: false,
            #[cfg(unix)]
            pid,
            #[cfg(target_os = "linux")]
            shell_start: pid.and_then(|pid| procfs::stat(pid).map(|(_, start)| (start, 0))),
            #[cfg(target_os = "macos")]
            shell_start: pid
                .and_then(|pid| procinfo::stat(pid).map(|info| (info.start_sec, info.start_usec))),
            #[cfg(target_os = "macos")]
            shell_tdev: pid.and_then(|pid| procinfo::stat(pid).map(|info| info.tdev)),
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
            shell_start: None,
            #[cfg(unix)]
            shell_reaped,
            #[cfg(windows)]
            job,
            threads: vec![("writer", writer_thread), ("reader", reader_thread)],
            waiter: Some(waiter_thread),
            master_drop: None,
            close_notes,
        })
    }

    /// Queues bytes for the shell writer without blocking the caller.
    /// A later device write failure is reported as [`PtyEvent::ReadFailed`].
    ///
    /// # Errors
    ///
    /// Returns `WouldBlock` if the entire write cannot fit in the input budget,
    /// or `BrokenPipe` when the writer is gone. Success means queued, not delivered.
    pub fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if self.try_write(bytes)? {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "terminal input buffer is full; input was not sent",
            ))
        }
    }

    /// Queues input on the writer thread. `Ok(false)` refuses the entire write.
    pub fn try_write(&mut self, bytes: &[u8]) -> std::io::Result<bool> {
        let closed = || {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the local terminal is closed",
            )
        };
        if self.closed {
            return Err(closed());
        }
        if bytes.is_empty() {
            return Ok(true);
        }
        let Some(chunk) = self.input_budget.reserve(bytes) else {
            return Ok(false);
        };
        self.writer
            .as_ref()
            .ok_or_else(closed)?
            .send(chunk)
            .map_err(|_| closed())?;
        Ok(true)
    }

    /// Tells the shell the window changed size.
    ///
    /// # Errors
    ///
    /// Returns a description when the PTY rejected the size, so a resize that did
    /// not reach the shell is not reported as done.
    pub fn resize(&mut self, grid: GridSize) -> Result<(), String> {
        let grid = grid.clamped();
        if grid == self.grid {
            return Ok(());
        }
        let Some(master) = self.master.as_ref() else {
            // A closed session has no PTY any more, and its shell cannot be told
            // anything. That is a fact about the session, not a rejected size.
            return Err("the local terminal is closed".to_owned());
        };
        master
            .resize(pty_size(grid))
            .map_err(|error| error.to_string())?;
        self.grid = grid;
        Ok(())
    }

    /// A wakeup for whoever drains this session: it fires after the shell wrote, exited
    /// or failed, so an idle shell costs its window nothing.
    #[must_use]
    pub fn output_ready(&self) -> OutputReady {
        self.ready.clone()
    }

    /// A bounded batch of pending events; poll again to consume remaining output.
    pub fn drain(&self) -> Vec<PtyEvent> {
        let mut events = Vec::new();
        let Some(receiver) = &self.events else {
            return events;
        };
        let mut bytes = 0;
        while events.len() < 64 && bytes < 64 * 1024 {
            let Ok(event) = receiver.try_recv() else {
                break;
            };
            if let PtyEvent::Data(data) = &event {
                bytes += data.len();
            }
            events.push(event);
        }
        events
    }

    /// Shuts the shell down: its process tree, its PTY and its threads (R7).
    ///
    /// The order is the one the pieces force. The process tree is ended first -
    /// a shell that kept running would only have to be killed after the PTY went -
    /// then the writer is dropped so its thread can leave its queue, and the event
    /// receiver so a thread blocked on a full channel can fail instead of waiting.
    /// The waiter is joined next, because the shell's death is what lets a Windows
    /// console host end; the master is dropped after it, which closes the pseudo
    /// console a reader may be blocked inside; and the remaining threads are joined
    /// last. Every wait is bounded: a thread that outlives the timeout is stuck in
    /// the system, and the close says so instead of blocking the window forever or
    /// passing as a clean shutdown.
    ///
    /// Killing is best effort on one point only: a process that already exited must
    /// not turn a clean close into an error. Everything that could not be done is
    /// kept in [`LocalSession::close_notes`]. Running `close` twice changes nothing
    /// the first run already changed.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.stopped.store(true, Ordering::Release);
        let tree_covered = self.end_process_tree();
        // Best effort underneath the tree teardown: a platform without its cover -
        // or a shell the job never took - still loses the shell itself. When the
        // tree teardown already ended the process, a failure here only restates
        // that death, so it is not a note.
        if let Err(error) = self.killer.kill() {
            let message = error.to_string();
            // A process that already exited is the one outcome that means the
            // shell is gone either way; anything else is a shell that may live on.
            if !tree_covered && !is_already_gone(&message) {
                self.close_notes
                    .push(format!("the shell process could not be killed: {message}"));
            }
        }
        self.writer.take();
        self.events.take(); // Wake a reader/waiter blocked on the full queue.
        // Dropping the master closes the pseudo console, a call that has deadlocked
        // on Windows when the host was still tearing down, so it runs on a thread
        // of its own - and it starts before any join, so the slowest close in the
        // system runs alongside the faster ones instead of eating their time (R7).
        // Every thread then waits inside a budget of its own, because the waits
        // are independent: a waiter that stalls must not eat the time the reader
        // needs for the console host's slow death. The reader alone keeps the
        // long bound - it is the one thread whose finishing line is the host's,
        // not its own - while the others end or are named inside the short one.
        self.start_master_drop();
        if let Some(waiter) = self.waiter.take() {
            self.join_one("waiter", waiter, Instant::now() + THREAD_JOIN_TIMEOUT);
        }
        self.join_threads();
        if let Some(dropper) = self.master_drop.take() {
            self.join_one(
                "master close",
                dropper,
                Instant::now() + THREAD_JOIN_TIMEOUT,
            );
        }
    }

    /// Starts closing the master's side of the PTY on a thread of its own.
    ///
    /// On Windows this is the pseudo-console close the reader may be waiting for;
    /// on Unix it hangs the line up. The drop moves onto its own thread because the
    /// console close can block in the system when the host is still tearing down,
    /// and it starts alongside the other joins so its slowness overlaps theirs
    /// instead of consuming the shared close budget ahead of them.
    fn start_master_drop(&mut self) {
        let Some(master) = self.master.take() else {
            return;
        };
        let dropper = thread::Builder::new()
            .name("shellune-pty-close".to_owned())
            .spawn(move || {
                drop(master);
            });
        match dropper {
            Ok(handle) => self.master_drop = Some(handle),
            Err(_) => self
                .close_notes
                .push("the thread that closes the terminal device could not be started".to_owned()),
        }
    }

    /// Ends the shell and everything it started, per platform (R7).
    ///
    /// Windows: the kill-on-close job ends the tree when its handle is dropped.
    /// Linux: the shell leads its own session, and job control can scatter its
    /// children across process groups but never across the session, so the session
    /// is enumerated in `/proc` and every member signalled. macOS: the controlling
    /// terminal the spawn recorded is the same membership test - the session that
    /// shares it is exactly the shell's own - read through libproc. Other Unix:
    /// only the shell's own process group is signalled, the narrowest cover that
    /// cannot hit an innocent - and not a failure of the close, so it is not one
    /// in the notes either.
    /// Returns whether the teardown plausibly ended the shell itself, so the
    /// killer's failure underneath it is not read as a shell that may live on.
    fn end_process_tree(&mut self) -> bool {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            // The drop is the kill: the job object ends every process inside it.
            drop(job);
            return true;
        }
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.pid {
            return self.end_linux_tree(pid);
        }
        #[cfg(target_os = "macos")]
        if let Some(pid) = self.pid {
            return self.end_macos_tree(pid);
        }
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
        if let Some(pid) = self.pid {
            return self.end_unix_group(pid);
        }
        false
    }

    /// Whether the shell's pid may still be trusted as the shell (R7).
    ///
    /// Two independent evidences, either of which suffices: the recorded start
    /// time still matches, or the waiter has not reaped the shell yet - an
    /// un-reaped pid cannot have been recycled, because recycling needs the pid
    /// freed first. A reaped shell whose start time was never recorded leaves a
    /// pid that cannot be vouched for, and nothing may be signalled in its name.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn shell_identity_confirmed(&self, present_start: Option<(u64, u64)>) -> bool {
        match (present_start, self.shell_start) {
            (Some(present), Some(recorded)) => present == recorded,
            (Some(_), None) => !self.shell_reaped.load(Ordering::Acquire),
            // The pid is gone either way: there is nothing to mistrust.
            (None, _) => true,
        }
    }

    /// Ends the shell's whole session on Linux (R7).
    ///
    /// Every process the shell started carries the shell's pid as its session id,
    /// because `setpgid` cannot cross session borders: job control scatters children
    /// across process groups, never across sessions. The scan therefore covers the
    /// background job a group signal would miss. Two evidences keep unrelated
    /// processes out: the shell's own pid is only trusted while `/proc` still shows
    /// the start time the spawn recorded, and a process can only be in this session
    /// by descending from the shell - joining another session is impossible, and
    /// leaving needs `setsid`, which a child that did so deliberately opted out of
    /// the shell's lifetime with. The one residue is a shell reaped so long ago
    /// that its pid was recycled as another session's leader; the waiter reaps the
    /// shell inside this same close, so the window barely exists, and it is the
    /// reason the scan is preferred over the signal only when the shell's identity
    /// is confirmed.
    #[cfg(target_os = "linux")]
    fn end_linux_tree(&mut self, pid: u32) -> bool {
        let present = procfs::stat(pid).map(|(_, start)| (start, 0));
        if !self.shell_identity_confirmed(present) {
            self.close_notes.push(format!(
                "the shell's pid {pid} was recycled while the session ran; nothing was signalled in its name"
            ));
            return false;
        }
        let Some(members) = procfs::session_members(pid) else {
            self.close_notes.push(
                "the process table could not be read; only the shell itself was killed".to_owned(),
            );
            return false;
        };
        let mut ended_shell = procfs::stat(pid).is_none();
        for member in members {
            // SAFETY: signal numbers and pid arithmetic are the platform's own;
            // no memory is touched.
            let failed = unsafe { libc::kill(member as libc::pid_t, libc::SIGKILL) != 0 };
            if failed {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    self.close_notes.push(format!(
                        "a process of the shell's session (pid {member}) refused the signal: {error}"
                    ));
                }
            }
            if member == pid {
                ended_shell = !failed;
            }
        }
        ended_shell
    }

    /// Ends the shell's whole terminal session on macOS (R7).
    ///
    /// The membership test is the controlling terminal the spawn recorded: every
    /// process the shell started in its session keeps it, job control or not, and
    /// no other session can hold it while this process keeps the master half open.
    /// The identity evidence is the same pair Linux uses - the recorded start
    /// time, or the simple fact of being un-reaped - so a recycled pid is never
    /// signalled in the shell's name. A shell whose terminal was never read, or
    /// whose pid can no longer be vouched for, falls back to its own process
    /// group: narrower than the truth, but never wider.
    #[cfg(target_os = "macos")]
    fn end_macos_tree(&mut self, pid: u32) -> bool {
        let present = procinfo::stat(pid).map(|info| (info.start_sec, info.start_usec));
        if !self.shell_identity_confirmed(present) {
            self.close_notes.push(format!(
                "the shell's pid {pid} was recycled while the session ran; nothing was signalled in its name"
            ));
            return false;
        }
        // The freshest reading wins: the spawn-time record exists because the
        // shell may be gone before the close asks, but the child attaches its
        // controlling terminal a few instructions after the spawn returns, so a
        // shell that is still here is the better witness. A terminal that was
        // never seen - or read as none - leaves only the narrow cover of the
        // process group.
        let fresh = procinfo::stat(pid).map(|info| info.tdev);
        let tdev = match (fresh, self.shell_tdev) {
            (Some(tdev), _) if tdev != 0 => tdev,
            (_, Some(tdev)) if tdev != 0 => tdev,
            _ => return self.end_unix_group(pid),
        };
        let members = procinfo::terminal_members(tdev);
        if members.is_empty() {
            // Either the scan failed or every member is already gone: nothing is
            // left to end, and the shell's own death is the killer's work below.
            return procinfo::stat(pid).is_none();
        }
        let mut ended_shell = procinfo::stat(pid).is_none();
        for member in members {
            // SAFETY: signal numbers and pid arithmetic are the platform's own;
            // no memory is touched.
            let failed = unsafe { libc::kill(member as libc::pid_t, libc::SIGKILL) != 0 };
            if failed {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    self.close_notes.push(format!(
                        "a process of the shell's terminal session (pid {member}) refused the signal: {error}"
                    ));
                }
            }
            if member == pid {
                ended_shell = !failed;
            }
        }
        ended_shell
    }

    /// Ends the shell's process group on the Unixes without a readable process
    /// tree (R7).
    ///
    /// The shell was started as a session leader, so its process group is its own,
    /// but only the shell's own group is signalled: a job-control shell puts
    /// every background job in a group of its own, and without a process tree to
    /// enumerate those jobs are out of reach here. That narrowness is not a
    /// failure of this close - it is the best the platform offers, and it must not
    /// read as one: a close that ended everything it can see stays clean. The
    /// group is signalled only if the recorded pid still leads it: a pid that
    /// does not, either because the shell left or because it never led a group,
    /// is not signalled, because signalling it could hit a process this session
    /// never started.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn end_unix_group(&mut self, pid: u32) -> bool {
        // SAFETY: signal numbers and pid arithmetic are the platform's own;
        // no memory is touched.
        unsafe {
            let pid = pid as libc::pid_t;
            let leader = libc::getpgid(pid);
            if leader == pid {
                // Negative pid: the whole group, which the shell leads. The
                // leader check above is what keeps an unrelated process out
                // of this signal - a recycled pid would lead a group only by
                // the rarest accident, and it cannot be this process's own
                // group, because the shell was started in a new session.
                if libc::kill(-pid, libc::SIGKILL) != 0 {
                    let error = std::io::Error::last_os_error();
                    self.close_notes.push(format!(
                        "the shell's process group refused the signal: {error}"
                    ));
                    return false;
                }
                return true;
            } else if leader > 0 {
                self.close_notes.push(format!(
                    "the shell (pid {pid}) is not its process group's leader (pgid {leader}); only the shell itself was killed"
                ));
            }
            // leader < 0: the process is already gone, and so is its group. Its
            // background jobs, if it had any, cannot be told apart from the rest
            // of the system here either.
            leader < 0
        }
    }

    /// Waits for the session's own threads, bounded (R7).
    ///
    /// Everything the threads could be waiting on is already gone - the process,
    /// the writer's queue, the event channel, the master - so a thread that has
    /// not returned when the timeout ends is stuck inside the system. It is left
    /// detached rather than joined forever, and the close keeps the note that
    /// says the session did not come apart cleanly.
    fn join_threads(&mut self) {
        for (name, handle) in std::mem::take(&mut self.threads) {
            // The reader is the one thread whose end is not its own: it leaves its
            // pipe when the console host dies, which a healthy Windows teardown
            // takes about three seconds over. Everything else ends on its own.
            let budget = if name == "reader" {
                SHUTDOWN_JOIN_TIMEOUT
            } else {
                THREAD_JOIN_TIMEOUT
            };
            self.join_one(name, handle, Instant::now() + budget);
        }
    }

    /// Joins one thread, bounded by `deadline`.
    ///
    /// A thread that has not returned when the deadline passes is stuck inside the
    /// system; it is detached rather than joined forever, and the note says the
    /// session did not come apart cleanly instead of passing as a clean shutdown.
    fn join_one(&mut self, name: &'static str, handle: JoinHandle<()>, deadline: Instant) {
        loop {
            if handle.is_finished() {
                if handle.join().is_err() {
                    self.close_notes.push(format!(
                        "the {name} thread panicked while the session closed"
                    ));
                }
                return;
            }
            if Instant::now() >= deadline {
                self.close_notes.push(format!(
                    "the {name} thread did not stop within the close timeout and was left detached"
                ));
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// What the close could not do, in the order it happened (R7).
    ///
    /// Empty means the tree, the PTY and the threads all ended: anything else -
    /// a shell outside its kill-on-close job, a process group that was not the
    /// shell's own, a thread that outlived its timeout - is written here rather
    /// than hidden behind a close that looks clean.
    #[must_use]
    pub fn close_notes(&self) -> &[String] {
        &self.close_notes
    }

    /// Whether [`LocalSession::close`] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The size the shell was last told about.
    #[must_use]
    pub fn grid(&self) -> GridSize {
        self.grid
    }

    /// What was added to the shell's environment when it started.
    ///
    /// The notes say what the user was not given — no login environment, a locale
    /// that had to be replaced — in wording that carries no value, so a caller can
    /// show them without leaking the environment (R14, R15).
    #[must_use]
    pub fn environment(&self) -> &ShellEnvironment {
        &self.environment
    }

    /// The shell the integration was loaded into, or `None` when the shell was
    /// started without it - switched off, a shell it does not cover, or scripts
    /// that could not be written (R1).
    #[must_use]
    pub fn integrated_shell(&self) -> Option<IntegratedShell> {
        self.integrated
    }
}

impl Drop for LocalSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// The command and environment a local shell is started with (R14, R15).
///
/// `macos` is a parameter rather than a `cfg!` read inside, so that the command line
/// this platform produces and the one the other platforms keep can both be asserted
/// from a single test host. Only macOS starts an application outside a login session,
/// which is the situation the login flag and the captured environment exist for.
///
/// With `integration`, a shell the integration covers is given its arguments and
/// variables (R1) - after the terminal's own and before the entry's, so a value the
/// user set on purpose still wins - and the shell it was loaded into is returned.
fn shell_command(
    shell: &LocalShell,
    cwd: Option<&Path>,
    macos: bool,
    integration: Option<&ShellIntegration>,
) -> (CommandBuilder, ShellEnvironment, Option<IntegratedShell>) {
    let mut command = CommandBuilder::new(shell.program());
    command.env("TERM", TERM_VALUE);
    command.env("COLORTERM", "truecolor");
    // macOS starts an application from the Dock or Finder with a minimal environment:
    // the login PATH that puts Homebrew on it, and the locale that makes text UTF-8,
    // are both missing there. The shell is asked for its own environment instead of
    // inheriting what the window manager happened to pass down (R14, R15); on every
    // other platform this is empty and nothing changes.
    let environment = shell::shell_environment(shell.program());
    for (key, value) in environment.variables() {
        command.env(key, value);
    }
    let os = if macos {
        HostOs::MacOs
    } else if cfg!(windows) {
        HostOs::Windows
    } else {
        HostOs::Other
    };
    let injection = integration.and_then(|integration| {
        let inherited = |key: &str| {
            environment
                .variables()
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
                .or_else(|| std::env::var_os(key).map(|value| value.to_string_lossy().into_owned()))
        };
        shell_integration::injection(shell, integration.scripts(), os, &inherited)
    });
    if let Some(injection) = &injection {
        for (key, value) in &injection.env {
            command.env(key, value);
        }
        for argument in &injection.leading_args {
            command.arg(argument);
        }
    }
    // A login shell reads the user's own profile, which is what makes tools the user
    // installed visible. A shell that is not known to accept the flag is started
    // exactly as configured instead, and no platform other than macOS is given it.
    // An integrated bash reads its login files from the integration's rc file.
    if let Some(flag) = shell::login_flag_on(shell.program(), macos)
        && injection
            .as_ref()
            .is_none_or(|injection| injection.login_flag)
        && !shell
            .args()
            .iter()
            .any(|arg| arg == flag || arg == "--login")
    {
        command.arg(flag);
    }
    // The arguments, directory and variables a shell entry carries (R6): a WSL
    // distribution is `wsl.exe -d <name>`, Git Bash is `bash.exe --login -i`, and a
    // shell the user configured has whatever they typed. The entry's variables come
    // after the terminal's own, so a user who sets one on purpose gets it.
    let dropped_args = injection
        .as_ref()
        .map_or(&[][..], |injection| injection.dropped_args);
    let dropped_env = injection
        .as_ref()
        .map_or(&[][..], |injection| injection.dropped_env);
    for argument in shell.args() {
        if !dropped_args.contains(&argument.as_str()) {
            command.arg(argument);
        }
    }
    if let Some(injection) = &injection {
        for argument in &injection.trailing_args {
            command.arg(argument);
        }
    }
    for variable in shell.env() {
        if !dropped_env.contains(&variable.name.as_str()) {
            command.env(&variable.name, &variable.value);
        }
    }
    if let Some(directory) = cwd.or_else(|| shell.cwd()) {
        command.cwd(directory);
    }
    (
        command,
        environment,
        injection.map(|injection| injection.shell),
    )
}

fn pty_size(grid: GridSize) -> PtySize {
    PtySize {
        rows: u16::try_from(grid.rows).unwrap_or(u16::MAX),
        cols: u16::try_from(grid.cols).unwrap_or(u16::MAX),
        pixel_width: grid.pixel_width,
        pixel_height: grid.pixel_height,
    }
}

/// What the reader thread has done, as the waiter thread needs to know it.
///
/// The two threads send into the same channel, and the order of their messages is the
/// order the window applies them in. A process that prints and exits at once can be
/// reaped before its last output has been read; reported first, the exit would stop
/// the pane before that output arrived, and the output would be lost.
struct ReaderProgress {
    started: Instant,
    /// Milliseconds after `started` when bytes were last read.
    last_read: AtomicU64,
    /// Whether the reader has stopped: the output ended or failed.
    done: AtomicBool,
    sending: AtomicBool,
}

impl ReaderProgress {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_read: AtomicU64::new(0),
            done: AtomicBool::new(false),
            sending: AtomicBool::new(false),
        }
    }

    fn mark_read(&self) {
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_read.store(elapsed, Ordering::Release);
    }

    fn quiet_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_read.load(Ordering::Acquire));
        self.started.elapsed().saturating_sub(last)
    }

    /// Blocks until the output after an exit has been read, within the limits above.
    fn settle(&self) {
        let waited = Instant::now();
        while !self.done.load(Ordering::Acquire)
            && (self.sending.load(Ordering::Acquire)
                || (self.quiet_for() < EXIT_SETTLE_QUIET && waited.elapsed() < EXIT_SETTLE_LIMIT))
        {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A coalesced wakeup for the one consumer of a local shell's events.
///
/// A wakeup sent while nobody waits is remembered, so an event that lands between a
/// drain and the next wait is never slept through.
#[derive(Clone, Default)]
pub struct OutputReady(Arc<tokio::sync::Notify>);

impl OutputReady {
    /// Waits until there may be something to drain.
    pub async fn wait(&self) {
        self.0.notified().await;
    }

    fn wake(&self) {
        self.0.notify_one();
    }
}

/// The channel the PTY threads report into, waking the consumer after each event.
#[derive(Clone)]
struct EventSender {
    tx: SyncSender<PtyEvent>,
    ready: OutputReady,
}

#[cfg(test)]
impl From<SyncSender<PtyEvent>> for EventSender {
    fn from(tx: SyncSender<PtyEvent>) -> Self {
        Self {
            tx,
            ready: OutputReady::default(),
        }
    }
}

impl EventSender {
    fn send(&self, event: PtyEvent) -> Result<(), std::sync::mpsc::SendError<PtyEvent>> {
        let sent = self.tx.send(event);
        self.ready.wake();
        sent
    }
}

fn spawn_writer(
    mut writer: Box<dyn Write + Send>,
    events: EventSender,
    stopped: Arc<AtomicBool>,
) -> (Sender<InputChunk>, JoinHandle<()>) {
    let (sender, receiver) = channel::<InputChunk>();
    let handle = thread::Builder::new()
        .name("shellune-pty-writer".to_owned())
        .spawn(move || {
            while let Ok(chunk) = receiver.recv() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = writer.write_all(&chunk.bytes).and_then(|()| writer.flush()) {
                    let _ = events.send(PtyEvent::ReadFailed(error.to_string()));
                    break;
                }
            }
        })
        .expect("the PTY writer thread can be created");
    (sender, handle)
}

fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    sender: EventSender,
    progress: Arc<ReaderProgress>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("shellune-pty-reader".to_owned())
        .spawn(move || {
            let mut buffer = [0u8; READ_BUFFER];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        // Marked before it is sent: the waiter then sees fresh output and
                        // keeps waiting, so these bytes cannot fall behind the exit.
                        progress.sending.store(true, Ordering::Release);
                        progress.mark_read();
                        if sender
                            .send(PtyEvent::Data(buffer[..read].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                        progress.mark_read();
                        progress.sending.store(false, Ordering::Release);
                    }
                    Err(error) => {
                        // A closed PTY is how a normal exit ends; only a real
                        // error is worth reporting.
                        if error.kind() != std::io::ErrorKind::Other {
                            let _ = sender.send(PtyEvent::ReadFailed(error.to_string()));
                        }
                        break;
                    }
                }
            }
            progress.done.store(true, Ordering::Release);
        })
        .expect("the PTY reader thread can be created")
}

fn spawn_waiter(
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    sender: EventSender,
    progress: Arc<ReaderProgress>,
    shell_reaped: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("shellune-pty-waiter".to_owned())
        .spawn(move || {
            let event = match child.wait() {
                Ok(status) => PtyEvent::Exited(ExitReport::from_status(&status)),
                Err(error) => {
                    PtyEvent::ReadFailed(format!("the shell exit status is unknown: {error}"))
                }
            };
            // The wait reaped the shell: from here on its pid can be recycled, so
            // the close may no longer trust it without the start-time evidence.
            shell_reaped.store(true, Ordering::Release);
            // The exit is the last thing the window hears from this session, so the
            // output the process wrote before it ended has to be in the channel first.
            progress.settle();
            let _ = sender.send(event);
        })
        .expect("the PTY waiter thread can be created")
}

/// Whether a kill failure only means the process had already exited.
///
/// There is no typed error for this on either platform: Unix reports ESRCH and
/// Windows a system message, so the check reads what the system wrote. Anything
/// that does not match is a real failure and stays one.
fn is_already_gone(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("no such process") || lower.contains("esrch")
}

/// The Linux view of who belongs to a shell, read out of `/proc` (R7).
///
/// A shell the PTY starts leads its own session, and job control is exactly the
/// trouble: an interactive shell puts every background job in a process group of
/// its own, so signalling the shell's group leaves those jobs alive. What job
/// control never leaves is the session - `setpgid` cannot cross session borders -
/// so every process the shell started, in whatever group, still carries the shell's
/// pid as its session id. The teardown therefore enumerates the session instead of
/// signalling one group.
#[cfg(target_os = "linux")]
mod procfs {
    /// The session id and start time of one process, parsed out of `/proc/<pid>/stat`.
    ///
    /// The start time is the evidence against pid reuse: a pid that exists but was
    /// born at a different time than the shell that was spawned is not the shell,
    /// and nothing may be signalled on its behalf. Both numbers sit after the
    /// parenthesised command name, which is the only field that may itself contain
    /// spaces or parentheses - everything after the last closing parenthesis is
    /// plain whitespace-separated fields, so the parse starts there.
    pub fn stat(pid: u32) -> Option<(i64, u64)> {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = raw.rsplit_once(')')?.1;
        let fields: Vec<&str> = after.split_whitespace().collect();
        // After the parenthesis the fields are state(3), ppid(4), pgrp(5),
        // session(6) and so on; the start time is field 22, index 19 here.
        let session = fields.get(3)?.parse().ok()?;
        let starttime = fields.get(19)?.parse().ok()?;
        Some((session, starttime))
    }

    /// Every pid whose session id is `sid`, the shell's own pid included.
    ///
    /// Unreadable entries are skipped: a process that exits during the scan, or one
    /// the scan may not look at, cannot be a member this session started - the
    /// shell's descendants run as the same user, so they are always readable.
    pub fn session_members(sid: u32) -> Option<Vec<u32>> {
        let mut members = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(text) = name.to_str() else { continue };
            let Ok(pid) = text.parse::<u32>() else {
                continue;
            };
            if let Some((session, _)) = stat(pid)
                && session == sid as i64
            {
                members.push(pid);
            }
        }
        Some(members)
    }
}

/// The macOS view of who belongs to a shell, read through libproc (R7).
///
/// There is no session id in `proc_bsdinfo`, but there is the controlling
/// terminal - and for a PTY shell that is the tighter evidence anyway: every
/// process the shell starts in its session keeps the terminal, job control moves
/// children across process groups but never across terminals, and adopting a
/// controlling terminal is something a process can only do by becoming a session
/// leader of its own, which is opting out of the shell's lifetime by the same
/// door as `setsid`. While this process holds the master half open the slave
/// device cannot be handed to another session, so at close time the device number
/// names exactly the shell's own.
#[cfg(target_os = "macos")]
mod procinfo {
    /// What the teardown needs to know about one process.
    pub struct Info {
        /// The controlling terminal's device number - 0 means the process has none,
        /// and must never be treated as a membership match.
        pub tdev: u32,
        /// When the process started, seconds and microseconds: the evidence
        /// against pid reuse, the same role `/proc`'s start time plays on Linux.
        pub start_sec: u64,
        pub start_usec: u64,
    }

    /// Reads the kernel's account of one process.
    ///
    /// A short read is no read: the answer is only trusted when the kernel filled
    /// the whole structure, because a partial one would leave the terminal and the
    /// start time guessing.
    pub fn stat(pid: u32) -> Option<Info> {
        // SAFETY: the buffer is exactly the structure the flavor writes, sized as
        // the kernel expects; nothing escapes the call.
        unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            let wrote = libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut _ as *mut libc::c_void,
                size,
            );
            if wrote < size {
                return None;
            }
            Some(Info {
                tdev: info.e_tdev,
                start_sec: info.pbi_start_tvsec,
                start_usec: info.pbi_start_tvusec,
            })
        }
    }

    /// Every pid whose controlling terminal is `tdev`.
    ///
    /// The buffer is sized generously and the answer only grows backwards: a
    /// system with more processes than fit would truncate the list, never invent
    /// entries, so a missing member means a survivor the close notes - never an
    /// innocent killed.
    pub fn terminal_members(tdev: u32) -> Vec<u32> {
        const MAX_PIDS: usize = 16384;
        let mut buffer = vec![0i32; MAX_PIDS];
        // SAFETY: the buffer is large enough for the byte count passed, and the
        // kernel only writes process ids into it.
        let written = unsafe {
            libc::proc_listallpids(
                buffer.as_mut_ptr() as *mut libc::c_void,
                (MAX_PIDS * std::mem::size_of::<i32>()) as i32,
            )
        };
        if written <= 0 {
            return Vec::new();
        }
        let count = written as usize / std::mem::size_of::<i32>();
        buffer
            .iter()
            .take(count)
            .filter(|pid| **pid > 0)
            .filter_map(|pid| {
                let info = stat(*pid as u32)?;
                (info.tdev == tdev).then_some(*pid as u32)
            })
            .collect()
    }
}

/// Turns a spawn error into the reason the user needs.
fn classify(error: &(dyn std::error::Error + 'static), program: &str) -> ShellLaunchError {
    let mut current = Some(error);
    while let Some(source) = current {
        if let Some(io) = source.downcast_ref::<std::io::Error>() {
            return match io.kind() {
                std::io::ErrorKind::NotFound => ShellLaunchError::NotFound {
                    program: program.to_owned(),
                },
                std::io::ErrorKind::PermissionDenied => ShellLaunchError::PermissionDenied {
                    program: program.to_owned(),
                },
                _ => ShellLaunchError::Failed {
                    program: program.to_owned(),
                    reason: io.to_string(),
                },
            };
        }
        current = source.source();
    }
    // Windows reports a failed CreateProcess as text, not as an io::Error, so the
    // last resort is to read the exit reason the system put there.
    let message = error.to_string();
    let lower = message.to_lowercase();
    if lower.contains("os error 2")
        || lower.contains("was not found")
        || lower.contains("cannot find the file")
    {
        return ShellLaunchError::NotFound {
            program: program.to_owned(),
        };
    }
    if lower.contains("os error 5") || lower.contains("access is denied") {
        return ShellLaunchError::PermissionDenied {
            program: program.to_owned(),
        };
    }
    ShellLaunchError::Failed {
        program: program.to_owned(),
        reason: message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn every_event_wakes_the_consumer_even_when_it_was_not_waiting_yet() {
        let (tx, rx) = sync_channel(4);
        let ready = OutputReady::default();
        let sender = EventSender {
            tx,
            ready: ready.clone(),
        };
        sender.send(PtyEvent::Data(b"hi".to_vec())).expect("sent");
        // The wakeup was sent before anyone waited, and is still there to be taken.
        let woke = std::sync::Arc::new(AtomicBool::new(false));
        let flag = woke.clone();
        let waiter = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("a runtime")
                .block_on(async { ready.wait().await });
            flag.store(true, Ordering::Release);
        });
        waiter.join().expect("the waiter returns");
        assert!(woke.load(Ordering::Acquire));
        assert!(matches!(rx.try_recv(), Ok(PtyEvent::Data(_))));
    }

    #[test]
    fn reader_backpressure_preserves_bytes_and_drop_unblocks_it() {
        let data = vec![b'x'; 2 * 1024 * 1024];
        let (tx, rx) = sync_channel(128);
        let progress = Arc::new(ReaderProgress::new());
        spawn_reader(
            Box::new(std::io::Cursor::new(data.clone())),
            tx.into(),
            progress.clone(),
        );
        thread::sleep(Duration::from_millis(30));
        assert!(!progress.done.load(Ordering::Acquire));
        let mut received = Vec::new();
        while let Ok(PtyEvent::Data(bytes)) = rx.recv_timeout(Duration::from_secs(2)) {
            received.extend(bytes);
        }
        assert_eq!(received, data);

        let (tx, rx) = sync_channel(1);
        let progress = Arc::new(ReaderProgress::new());
        spawn_reader(
            Box::new(std::io::Cursor::new(data)),
            tx.into(),
            progress.clone(),
        );
        drop(rx);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !progress.done.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(progress.done.load(Ordering::Acquire));
    }

    #[test]
    fn exit_settle_does_not_overtake_a_reader_waiting_for_queue_space() {
        let progress = Arc::new(ReaderProgress::new());
        progress.sending.store(true, Ordering::Release);
        let (tx, rx) = channel();
        let waiting = progress.clone();
        let worker = thread::spawn(move || {
            waiting.settle();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(EXIT_SETTLE_QUIET * 2).is_err());
        progress.done.store(true, Ordering::Release);
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn a_blocked_local_write_keeps_its_budget_without_blocking_the_caller() {
        struct BlockedWriter {
            entered: Sender<()>,
            release: Receiver<()>,
        }
        impl Write for BlockedWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.entered.send(()).unwrap();
                self.release.recv().unwrap();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (entered, waiting) = channel();
        let (release, gate) = channel();
        let (events, _receiver) = sync_channel(1);
        let (writer, _thread) = spawn_writer(
            Box::new(BlockedWriter {
                entered,
                release: gate,
            }),
            events.into(),
            Arc::new(AtomicBool::new(false)),
        );
        let budget = InputBudget::default();
        writer
            .send(
                budget
                    .reserve(&vec![0; shellune_core::io_budget::INPUT_LIMIT])
                    .unwrap(),
            )
            .unwrap();
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            budget.reserve(b"more").is_none(),
            "in-flight input still counts"
        );
        release.send(()).unwrap();
        drop(writer);
    }

    fn shell(program: &str) -> LocalShell {
        LocalShell::new(program, program)
    }

    /// The whole command line, so a later addition cannot slip past a test.
    fn argv(command: &CommandBuilder) -> Vec<String> {
        command
            .get_argv()
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn only_macos_starts_a_login_shell_and_only_for_a_known_shell() {
        let zsh = shell("/bin/zsh");
        assert_eq!(
            argv(&shell_command(&zsh, None, true, None).0),
            vec!["/bin/zsh".to_owned(), "-l".to_owned()],
            "macOS must read the login files"
        );
        assert_eq!(
            argv(&shell_command(&zsh, None, false, None).0),
            vec!["/bin/zsh".to_owned()],
            "Linux and Windows must start the shell exactly as before"
        );

        // A program that does not know the flag would exit instead of opening a
        // terminal, so it is never given one, on any platform.
        let nu = shell("/opt/tools/nu");
        assert_eq!(
            argv(&shell_command(&nu, None, true, None).0),
            vec!["/opt/tools/nu".to_owned()]
        );
        assert_eq!(
            argv(&shell_command(&nu, None, false, None).0),
            vec!["/opt/tools/nu".to_owned()]
        );
    }

    #[test]
    fn this_platform_starts_the_shell_with_the_command_line_it_always_used() {
        let zsh = shell("/bin/zsh");
        let expected: Vec<String> = if cfg!(target_os = "macos") {
            vec!["/bin/zsh".to_owned(), "-l".to_owned()]
        } else {
            vec!["/bin/zsh".to_owned()]
        };
        assert_eq!(
            argv(&shell_command(&zsh, None, cfg!(target_os = "macos"), None).0),
            expected
        );
    }

    #[test]
    fn the_terminal_still_describes_itself_to_the_shell() {
        let zsh = shell("/bin/zsh");
        let (command, _, _) = shell_command(&zsh, None, true, None);
        let environment: Vec<(&str, &str)> = command.iter_extra_env_as_str().collect();
        assert!(
            environment.contains(&("TERM", TERM_VALUE)),
            "{environment:?}"
        );
    }

    #[test]
    fn a_shell_entry_starts_with_its_arguments_directory_and_variables() {
        let directory = std::env::temp_dir();
        let entry = LocalShell::new("Ubuntu", "wsl.exe")
            .with_args(["-d", "Ubuntu"])
            .with_cwd(Some(directory.clone()))
            .with_env([
                shellune_core::ShellEnvVar::new("EDITOR", "vim"),
                shellune_core::ShellEnvVar::new("TERM", "xterm"),
            ]);
        let (command, _, _) = shell_command(&entry, None, false, None);
        assert_eq!(
            argv(&command),
            vec!["wsl.exe".to_owned(), "-d".to_owned(), "Ubuntu".to_owned()]
        );
        assert_eq!(
            command.get_cwd().map(std::path::PathBuf::from),
            Some(directory),
            "the configured directory is where the shell starts"
        );
        let environment: Vec<(&str, &str)> = command.iter_extra_env_as_str().collect();
        assert!(environment.contains(&("EDITOR", "vim")), "{environment:?}");
        assert!(
            environment.contains(&("TERM", "xterm")),
            "a variable the user set wins over the terminal's own: {environment:?}"
        );
    }

    #[test]
    fn a_directory_the_caller_passes_wins_over_the_configured_one() {
        let configured = std::env::temp_dir().join("configured");
        let asked = std::env::temp_dir().join("asked");
        let entry = shell("/bin/bash").with_cwd(Some(configured));
        let (command, _, _) = shell_command(&entry, Some(&asked), false, None);
        assert_eq!(command.get_cwd().map(std::path::PathBuf::from), Some(asked));
    }

    #[test]
    fn a_login_flag_the_entry_already_has_is_not_added_twice() {
        let entry = shell("/bin/bash").with_args(["--login", "-i"]);
        assert_eq!(
            argv(&shell_command(&entry, None, true, None).0),
            vec![
                "/bin/bash".to_owned(),
                "--login".to_owned(),
                "-i".to_owned()
            ]
        );
    }

    fn integration() -> (ShellIntegration, String) {
        let scripts = std::path::PathBuf::from("/data/shell-integration/v");
        let text = |name: &str| scripts.join(name).to_string_lossy().into_owned();
        let root = text("");
        (ShellIntegration::with_scripts(scripts), root)
    }

    fn extra_env(command: &CommandBuilder) -> Vec<(String, String)> {
        command
            .iter_extra_env_as_str()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }

    #[test]
    fn an_integrated_zsh_keeps_its_command_line_and_gets_our_zdotdir() {
        let (integration, _) = integration();
        let zsh =
            shell("/bin/zsh").with_env([shellune_core::ShellEnvVar::new("ZDOTDIR", "/u/zsh")]);
        let (command, _, integrated) = shell_command(&zsh, None, true, Some(&integration));
        assert_eq!(integrated, Some(IntegratedShell::Zsh));
        assert_eq!(argv(&command), vec!["/bin/zsh".to_owned(), "-l".to_owned()]);
        let environment = extra_env(&command);
        let zdotdir: Vec<_> = environment
            .iter()
            .filter(|(key, _)| key == "ZDOTDIR")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(
            zdotdir,
            vec![
                integration
                    .scripts()
                    .unwrap()
                    .join("zsh")
                    .to_string_lossy()
                    .as_ref()
            ],
            "the entry's ZDOTDIR does not undo the integration: {environment:?}"
        );
        assert!(
            environment.contains(&("SHELLUNE_USER_ZDOTDIR".to_owned(), "/u/zsh".to_owned())),
            "{environment:?}"
        );
    }

    #[test]
    fn an_integrated_bash_reads_our_rc_file_instead_of_being_a_login_shell() {
        let (integration, root) = integration();
        let rc = std::path::Path::new(&root)
            .join("bash/shellune.bash")
            .to_string_lossy()
            .into_owned();
        let bash = shell("/bin/bash");
        let (command, _, integrated) = shell_command(&bash, None, true, Some(&integration));
        assert_eq!(integrated, Some(IntegratedShell::Bash));
        assert_eq!(
            argv(&command),
            vec!["/bin/bash".to_owned(), "--rcfile".to_owned(), rc.clone()],
            "-l would make bash ignore --rcfile"
        );
        assert!(extra_env(&command).contains(&("SHELLUNE_BASH_LOGIN".to_owned(), "1".to_owned())));

        let entry = shell("/bin/bash").with_args(["--login", "-i"]);
        let (command, _, _) = shell_command(&entry, None, true, Some(&integration));
        assert_eq!(
            argv(&command),
            vec![
                "/bin/bash".to_owned(),
                "--rcfile".to_owned(),
                rc.clone(),
                "-i".to_owned()
            ]
        );

        if !cfg!(windows) {
            let (command, _, _) = shell_command(&bash, None, false, Some(&integration));
            assert_eq!(
                argv(&command),
                vec!["/bin/bash".to_owned(), "--rcfile".to_owned(), rc]
            );
            assert!(
                !extra_env(&command)
                    .iter()
                    .any(|(key, _)| key == "SHELLUNE_BASH_LOGIN"),
                "a non-login bash stays one"
            );
        }
    }

    #[test]
    fn an_integrated_fish_sources_the_hooks_after_its_config() {
        let (integration, root) = integration();
        let fish = shell("/usr/bin/fish");
        let (command, _, integrated) = shell_command(&fish, None, true, Some(&integration));
        assert_eq!(integrated, Some(IntegratedShell::Fish));
        // fish's single quotes need a backslash escaped, and the joined path has
        // one on Windows.
        let file = std::path::Path::new(&root)
            .join("fish/shellune.fish")
            .to_string_lossy()
            .replace('\\', "\\\\");
        assert_eq!(
            argv(&command),
            vec![
                "/usr/bin/fish".to_owned(),
                "--init-command".to_owned(),
                format!("source '{file}'"),
                "-l".to_owned()
            ]
        );
    }

    #[test]
    fn an_integrated_powershell_keeps_its_own_arguments_first() {
        let (integration, _) = integration();
        let encoded = crate::shell_integration::powershell_encoded_command();
        for macos in [true, false] {
            let pwsh = shell("pwsh").with_args(["-NoLogo"]);
            let (command, _, integrated) = shell_command(&pwsh, None, macos, Some(&integration));
            assert_eq!(integrated, Some(IntegratedShell::PowerShell));
            assert_eq!(
                argv(&command),
                vec![
                    "pwsh".to_owned(),
                    "-NoLogo".to_owned(),
                    "-NoExit".to_owned(),
                    "-EncodedCommand".to_owned(),
                    encoded.clone()
                ]
            );
        }
        // Without the script directory PowerShell still has everything it needs.
        let powershell = shell(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let (_, _, integrated) =
            shell_command(&powershell, None, false, Some(&ShellIntegration::default()));
        assert_eq!(integrated, Some(IntegratedShell::PowerShell));
        // A command entry is started as configured.
        let command_entry = shell("pwsh").with_args(["-Command", "Get-Date"]);
        let (command, _, integrated) =
            shell_command(&command_entry, None, false, Some(&integration));
        assert_eq!(integrated, None);
        assert_eq!(
            argv(&command),
            vec![
                "pwsh".to_owned(),
                "-Command".to_owned(),
                "Get-Date".to_owned()
            ]
        );
    }

    #[test]
    fn without_the_integration_every_shell_starts_as_it_always_did() {
        let (integration, _) = integration();
        let missing_scripts = ShellIntegration::default();
        for program in [
            "/bin/zsh",
            "/bin/bash",
            "/usr/bin/fish",
            "pwsh",
            "/bin/sh",
            "cmd.exe",
        ] {
            let entry = shell(program);
            for macos in [true, false] {
                let (before, _, none) = shell_command(&entry, None, macos, None);
                assert_eq!(none, None, "switched off: {program}");
                let env_before = extra_env(&before);
                assert!(
                    !env_before
                        .iter()
                        .any(|(key, _)| key.starts_with("SHELLUNE_") || key == "ZDOTDIR"),
                    "{program}: {env_before:?}"
                );
                if !program.contains("pwsh") {
                    let (after, _, integrated) =
                        shell_command(&entry, None, macos, Some(&missing_scripts));
                    assert_eq!(integrated, None, "no scripts: {program}");
                    assert_eq!(argv(&after), argv(&before), "{program}");
                    assert_eq!(extra_env(&after), env_before, "{program}");
                }
                if matches!(program, "/bin/sh" | "cmd.exe") {
                    let (after, _, integrated) =
                        shell_command(&entry, None, macos, Some(&integration));
                    assert_eq!(integrated, None, "not covered: {program}");
                    assert_eq!(argv(&after), argv(&before), "{program}");
                }
            }
        }
    }

    #[test]
    fn a_configured_directory_that_does_not_exist_fails_with_the_path() {
        let missing = std::env::temp_dir().join("shellune-no-such-directory-7f3");
        let entry = LocalShell::new("Custom", if cfg!(windows) { "cmd.exe" } else { "sh" })
            .with_cwd(Some(missing.clone()));
        let Err(error) = LocalSession::spawn(&entry, GridSize::new(40, 10), None) else {
            panic!("a missing working directory must not start the shell elsewhere");
        };
        let ShellLaunchError::Failed { reason, .. } = &error else {
            panic!("not reported as a missing program: {error:?}");
        };
        assert!(
            reason.contains(&missing.display().to_string()),
            "the reason names the directory: {reason}"
        );
    }

    /// Collects events until the shell exits or the deadline passes.
    /// Collects the output until the process exits, answering cursor position queries
    /// the way a terminal does.
    ///
    /// Windows ConPTY asks for the cursor position (`ESC[6n`) when it starts and holds
    /// the child's output until it gets an answer. The application's terminal core
    /// answers it; a test that reads the PTY directly has to answer it too, or the
    /// process never gets to run and the wait ends with no output and no exit.
    fn collect_until_exit(session: &mut LocalSession) -> (Vec<u8>, Option<ExitReport>) {
        const CURSOR_QUERY: &[u8] = b"\x1b[6n";
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut output = Vec::new();
        let mut answered = 0;
        loop {
            for event in session.drain() {
                match event {
                    PtyEvent::Data(bytes) => output.extend_from_slice(&bytes),
                    PtyEvent::Exited(report) => return (output, Some(report)),
                    PtyEvent::ReadFailed(reason) => panic!("the PTY died: {reason}"),
                }
            }
            // Counted over everything read so far, so a query split across two reads is
            // still answered exactly once.
            let asked = output
                .windows(CURSOR_QUERY.len())
                .filter(|window| *window == CURSOR_QUERY)
                .count();
            while answered < asked {
                session
                    .write(b"\x1b[1;1R")
                    .expect("the PTY accepts the cursor position answer");
                answered += 1;
            }
            if Instant::now() > deadline {
                return (output, None);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_missing_program_is_reported_as_missing() {
        let error = LocalSession::spawn(
            &shell("shellune-no-such-shell-2f4a"),
            GridSize::initial(),
            None,
        )
        .err()
        .expect("a missing program must not start a session");
        assert_eq!(
            error,
            ShellLaunchError::NotFound {
                program: "shellune-no-such-shell-2f4a".to_owned()
            }
        );
        assert_eq!(
            error.session_failure(),
            SessionFailure::LocalShellUnavailable {
                shell: "shellune-no-such-shell-2f4a".to_owned()
            }
        );
    }

    #[test]
    fn a_permission_error_is_kept_apart_from_a_missing_program() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = classify(&denied, "/opt/locked/shell");
        assert_eq!(
            error,
            ShellLaunchError::PermissionDenied {
                program: "/opt/locked/shell".to_owned()
            }
        );
        assert!(matches!(
            error.session_failure(),
            SessionFailure::LocalShellPermissionDenied { .. }
        ));
        assert!(
            error.to_string().contains("access was denied"),
            "the message must name the real problem: {error}"
        );
    }

    #[test]
    fn an_unclassified_error_keeps_the_system_message() {
        let error = std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy);
        let error = classify(&error, "bash");
        assert!(matches!(error, ShellLaunchError::Failed { .. }));
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn a_status_with_a_signal_is_an_abnormal_exit() {
        let report = ExitReport::from_status(&portable_pty::ExitStatus::with_signal("SIGKILL"));
        assert_eq!(
            report,
            ExitReport::Signal {
                signal: "SIGKILL".to_owned()
            }
        );
        assert!(report.is_abnormal());
        assert_eq!(
            report.session_failure(),
            Some(SessionFailure::ProcessSignalled {
                signal: "SIGKILL".to_owned()
            })
        );
    }

    #[test]
    fn a_zero_status_is_a_clean_exit() {
        let report = ExitReport::from_status(&portable_pty::ExitStatus::with_exit_code(0));
        assert_eq!(report, ExitReport::Clean);
        assert!(!report.is_abnormal());
        assert_eq!(report.session_failure(), None);
    }

    #[test]
    fn a_non_zero_status_is_reported_with_its_code() {
        let report = ExitReport::from_status(&portable_pty::ExitStatus::with_exit_code(3));
        assert_eq!(report, ExitReport::Code { code: 3 });
        assert_eq!(
            report.session_failure(),
            Some(SessionFailure::ProcessExited { code: Some(3) })
        );
    }

    #[cfg(windows)]
    fn echo_program() -> (&'static str, CommandBuilder) {
        let mut command = CommandBuilder::new("cmd.exe");
        command.args(["/c", "echo hello-from-pty"]);
        ("cmd.exe", command)
    }

    #[cfg(unix)]
    fn echo_program() -> (&'static str, CommandBuilder) {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", "echo hello-from-pty"]);
        ("sh", command)
    }

    #[test]
    fn a_real_process_writes_to_the_pty_and_exits_cleanly() {
        let (program, command) = echo_program();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");

        let (output, exit) = collect_until_exit(&mut session);
        let text = String::from_utf8_lossy(&output);
        assert!(
            text.contains("hello-from-pty"),
            "the shell output did not reach the PTY: {text:?}"
        );
        assert_eq!(exit, Some(ExitReport::Clean));
        session.close();
    }

    #[cfg(windows)]
    fn exit_program(code: &str) -> (&'static str, CommandBuilder) {
        let mut command = CommandBuilder::new("cmd.exe");
        command.args(["/c", &format!("exit {code}")]);
        ("cmd.exe", command)
    }

    #[cfg(unix)]
    fn exit_program(code: &str) -> (&'static str, CommandBuilder) {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", &format!("exit {code}")]);
        ("sh", command)
    }

    #[test]
    fn an_abnormal_exit_reports_its_real_status() {
        let (program, command) = exit_program("7");
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");

        let (_, exit) = collect_until_exit(&mut session);
        assert_eq!(exit, Some(ExitReport::Code { code: 7 }));
        session.close();
    }

    #[test]
    fn input_reaches_the_process_and_the_size_reaches_the_pty() {
        let (program, command) = if cfg!(windows) {
            let mut command = CommandBuilder::new("cmd.exe");
            command.args(["/v:on", "/c", "set /p answer=& call echo got:%answer%"]);
            ("cmd.exe", command)
        } else {
            let mut command = CommandBuilder::new("sh");
            command.args(["-c", "read answer; echo \"got:$answer\""]);
            ("sh", command)
        };
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");
        session
            .resize(GridSize::new(100, 30))
            .expect("the PTY accepts a resize");
        assert_eq!(session.grid(), GridSize::new(100, 30));
        session
            .write(b"typed-answer\r")
            .expect("writing to a live PTY succeeds");

        let (output, exit) = collect_until_exit(&mut session);
        let text = String::from_utf8_lossy(&output);
        assert!(
            text.contains("got:typed-answer"),
            "the typed line did not reach the process: {text:?}"
        );
        assert_eq!(exit, Some(ExitReport::Clean));
        session.close();
    }

    /// A shell that stays open until it is killed: `cmd.exe` alone on Windows,
    /// an interactive `sh` elsewhere. Both wait on input forever.
    fn idle_shell() -> (&'static str, CommandBuilder) {
        if cfg!(windows) {
            let command = CommandBuilder::new("cmd.exe");
            ("cmd.exe", command)
        } else {
            let command = CommandBuilder::new("sh");
            ("sh", command)
        }
    }

    #[test]
    fn close_is_idempotent_and_rejoins_nothing_twice() {
        let (program, command) = idle_shell();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");
        session.close();
        assert!(session.is_closed());
        let notes = session.close_notes().to_vec();
        // A second close changes nothing: no notes are added, no threads rejoined.
        session.close();
        assert_eq!(session.close_notes(), notes.as_slice());
        assert!(session.threads.is_empty(), "the threads were taken once");
    }

    #[test]
    fn close_ends_a_shell_that_would_otherwise_wait_forever() {
        let (program, command) = idle_shell();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");
        let closed = Instant::now();
        session.close();
        // Every thread waits inside a budget of its own, so the worst case is the
        // sum, not one shared bound: waiter, writer and master close inside the
        // short one each, the reader inside the long one.
        let worst = SHUTDOWN_JOIN_TIMEOUT + THREAD_JOIN_TIMEOUT * 3 + Duration::from_secs(2);
        assert!(
            closed.elapsed() < worst,
            "the close itself is bounded, it took {:?}",
            closed.elapsed()
        );
        // The threads were joined, not abandoned: nothing the session owned is
        // still running behind the closed terminal.
        assert!(
            !session
                .close_notes()
                .iter()
                .any(|note| note.contains("did not stop") || note.contains("detached")),
            "an idle shell's threads end inside the close: {:?}",
            session.close_notes()
        );
        assert!(session.waiter.is_none() && session.threads.is_empty());
    }

    #[test]
    fn an_immediate_close_joins_every_thread() {
        // A session closed the moment it starts is the sharpest timing the close
        // must survive: the shell and its console host are mid-startup while the
        // teardown already runs. Repeated so a rare race cannot hide.
        for round in 0..10 {
            let (program, command) = idle_shell();
            let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
                .expect("a system shell is available");
            session.close();
            assert!(
                !session
                    .close_notes()
                    .iter()
                    .any(|note| note.contains("did not stop") || note.contains("detached")),
                "round {round}: an immediate close still joins every thread: {:?}",
                session.close_notes()
            );
        }
    }

    #[test]
    fn a_settled_shells_close_joins_every_thread() {
        // The shell is given time to start and print its prompt before the close,
        // the way a user closing a running tab finds it: the console host is fully
        // up when the teardown begins.
        for round in 0..3 {
            let (program, command) = idle_shell();
            let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
                .expect("a system shell is available");
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(2) {
                if !session.drain().is_empty() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            session.close();
            assert!(
                !session
                    .close_notes()
                    .iter()
                    .any(|note| note.contains("did not stop") || note.contains("detached")),
                "round {round}: a settled shell's close joins every thread: {:?}",
                session.close_notes()
            );
        }
    }

    #[test]
    fn close_after_the_shell_exited_on_its_own_is_clean() {
        let (program, command) = echo_program();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");
        let (_, exit) = collect_until_exit(&mut session);
        assert_eq!(exit, Some(ExitReport::Clean));
        session.close();
        assert!(
            !session
                .close_notes()
                .iter()
                .any(|note| note.contains("could not be killed")),
            "a shell that already left is not a kill failure: {:?}",
            session.close_notes()
        );
    }

    /// Reads output until the shell prints `marker` followed by digits, answering
    /// cursor position queries the way a terminal does so a ConPTY shell's output
    /// is not held back. Returns the digits as a pid.
    fn scan_for_pid(session: &mut LocalSession, marker: &str, timeout: Duration) -> Option<u32> {
        const CURSOR_QUERY: &[u8] = b"\x1b[6n";
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        let mut answered = 0;
        while Instant::now() < deadline {
            for event in session.drain() {
                if let PtyEvent::Data(bytes) = event {
                    output.extend_from_slice(&bytes);
                }
            }
            let text = String::from_utf8_lossy(&output);
            // The terminal echoes the typed command first ("MARKER:$!"), so every
            // occurrence is tried: the pid is behind the one the program printed.
            for (at, _) in text.match_indices(marker) {
                let digits: String = text[at + marker.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if !digits.is_empty() {
                    return digits.parse::<u32>().ok();
                }
            }
            let asked = output
                .windows(CURSOR_QUERY.len())
                .filter(|window| *window == CURSOR_QUERY)
                .count();
            while answered < asked {
                session
                    .write(b"\x1b[1;1R")
                    .expect("the PTY accepts the cursor position answer");
                answered += 1;
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// Windows: the whole tree ends with the close, not only the shell (R7).
    ///
    /// The fixture is a `cmd.exe` shell that is told to start a persistent child -
    /// a `ping` that never ends on its own - and to echo that child's pid. The close
    /// is the only thing that ends the child, which the test proves by asking the
    /// system for the process afterwards: a handle that cannot be opened is a
    /// process that is gone.
    #[cfg(windows)]
    #[test]
    fn close_ends_the_shells_persistent_children_on_windows() {
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // PowerShell is the shell, started with the fixture as its command line so
        // nothing has to be typed into it: it starts a persistent child - a `ping`
        // that never ends on its own - prints the child's pid and then waits
        // forever. Only the close ends either of them.
        let mut command = CommandBuilder::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-Command",
            "$p = Start-Process ping.exe -ArgumentList '-t','127.0.0.1' -WindowStyle Hidden -PassThru; echo \"CHILDPID:$($p.Id)\"; Start-Sleep -Seconds 300",
        ]);
        let mut session =
            LocalSession::spawn_command(command, GridSize::initial(), "powershell.exe")
                .expect("powershell.exe is part of the system image");
        let child_pid = scan_for_pid(&mut session, "CHILDPID:", Duration::from_secs(20))
            .expect("the shell reported its persistent child");
        let alive = |pid: u32| -> bool {
            // SAFETY: the handle is checked, used for one query and closed.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if process.is_null() {
                    return false;
                }
                let mut code = 0u32;
                let ok = GetExitCodeProcess(process, &mut code);
                windows_sys::Win32::Foundation::CloseHandle(process);
                ok != 0 && code == 259 // STILL_ACTIVE
            }
        };
        assert!(
            alive(child_pid),
            "the ping child is running before the close"
        );

        session.close();

        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(child_pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(child_pid),
            "the shell's child outlived the close of the session that owned it"
        );
    }

    /// Unix: the shell leads its own process group, and the close signals the
    /// group, so a child the shell started dies with it (R7). The controlled child
    /// is a `sleep` the shell itself reports the pid of; nothing outside the group
    /// is ever signalled, which the leader check in `end_process_tree` is for.
    #[cfg(unix)]
    #[test]
    fn close_ends_the_shells_process_group_on_unix() {
        let command = CommandBuilder::new("sh");
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), "sh")
            .expect("sh is available on Unix");
        session
            .write(b"sleep 300 & echo CHILDPID:$!\n")
            .expect("the shell accepts the command");
        let child_pid = scan_for_pid(&mut session, "CHILDPID:", Duration::from_secs(10))
            .expect("the shell reported its persistent child") as i32;
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
        assert!(
            alive(child_pid),
            "the sleep child is running before the close"
        );

        session.close();

        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(child_pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(child_pid),
            "the shell's child outlived the close of the session that owned it"
        );
    }

    /// Unix: a close that ended everything it can see says nothing. The notes are
    /// the failure path - a shell whose tree, threads and device all ended has no
    /// business reading as anything but the clean exit it is, on any platform (R7).
    #[cfg(unix)]
    #[test]
    fn a_failure_free_close_produces_no_notes_on_unix() {
        let (program, command) = idle_shell();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");
        session.close();
        assert!(
            session.close_notes().is_empty(),
            "a close without failures keeps no notes: {:?}",
            session.close_notes()
        );
    }

    /// Linux: an interactive shell's background job sits in a process group of its
    /// own - that is what job control is - so a group signal can never reach it.
    /// The close enumerates the shell's session instead, which job control cannot
    /// leave, and the job dies with the session that owned it (R7).
    ///
    /// The fixture is a bash with monitor mode explicitly enabled, which is the
    /// job control an interactive shell runs with: the background `sleep` becomes
    /// a process-group leader of its own, proven before the close, so a regression
    /// to group signalling cannot pass this test.
    #[cfg(target_os = "linux")]
    #[test]
    fn close_ends_a_job_control_background_child_on_linux() {
        let mut command = CommandBuilder::new("bash");
        command.arg("-c");
        command.arg("set -m; sleep 300 & echo CHILDPID:$!; wait");
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), "bash")
            .expect("bash is available on Linux");
        let child_pid = scan_for_pid(&mut session, "CHILDPID:", Duration::from_secs(10))
            .expect("the shell reported its persistent child") as i32;
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
        assert!(
            alive(child_pid),
            "the sleep job is running before the close"
        );
        // SAFETY: a bare pid query; no memory is touched.
        let group = unsafe { libc::getpgid(child_pid) };
        assert_eq!(
            group, child_pid,
            "monitor mode must put the job in a process group of its own, or this test proves nothing"
        );

        session.close();

        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(child_pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(child_pid),
            "a job-control background job outlived the close of the session that owned it"
        );
    }

    /// Linux: the session scan kills by membership, so a process that is not in
    /// the shell's session must still be there after the close - however similar
    /// its lifetime looks (R7).
    #[cfg(target_os = "linux")]
    #[test]
    fn close_leaves_an_unrelated_process_untouched_on_linux() {
        let stranger = std::process::Command::new("sleep")
            .arg("300")
            .spawn()
            .expect("sleep is available on Linux");
        let stranger_pid = stranger.id() as i32;
        let (program, command) = idle_shell();
        let mut session = LocalSession::spawn_command(command, GridSize::initial(), program)
            .expect("a system shell is available");

        session.close();

        // SAFETY: a bare pid query; no memory is touched.
        let alive = unsafe { libc::kill(stranger_pid, 0) == 0 };
        assert!(
            alive,
            "a process the session never started died with its close"
        );
        // The child outlives the test either way: it is reaped or killed here so
        // no sleep is left running.
        // SAFETY: the pid is the one spawn returned a moment ago.
        unsafe {
            libc::kill(stranger_pid, libc::SIGKILL);
        }
        drop(stranger);
    }

    #[test]
    fn pty_size_preserves_pixel_dimensions() {
        let grid = GridSize::new(100, 30).with_pixels(900, 540);
        let size = pty_size(grid);
        assert_eq!(size.cols, 100);
        assert_eq!(size.rows, 30);
        assert_eq!(size.pixel_width, 900);
        assert_eq!(size.pixel_height, 540);
    }

    #[cfg(unix)]
    #[test]
    fn local_session_propagates_pixel_dimensions_on_spawn_and_resize() {
        let (program, command) = idle_shell();
        let initial = GridSize::new(80, 24).with_pixels(640, 384);
        let mut session = LocalSession::spawn_command(command, initial, program)
            .expect("a system shell is available");
        assert_eq!(session.grid(), initial);
        let master_size = session
            .master
            .as_ref()
            .expect("master PTY open")
            .get_size()
            .expect("master size readable");
        assert_eq!(master_size.cols, 80);
        assert_eq!(master_size.rows, 24);
        assert_eq!(master_size.pixel_width, 640);
        assert_eq!(master_size.pixel_height, 384);

        // Pixel-only resize (same cols/rows, e.g. font/DPI change) must still be sent.
        let pixel_only = GridSize::new(80, 24).with_pixels(720, 432);
        session
            .resize(pixel_only)
            .expect("pixel-only resize succeeds");
        assert_eq!(session.grid(), pixel_only);
        let master_size = session
            .master
            .as_ref()
            .expect("master PTY open")
            .get_size()
            .expect("master size readable");
        assert_eq!(master_size.pixel_width, 720);
        assert_eq!(master_size.pixel_height, 432);

        session.close();
    }
}
