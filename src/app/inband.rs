//! ZMODEM and trzsz transfers inside one terminal pane (R8).
//!
//! `shellune-inband` holds the protocols as pure state machines. This module is the
//! pane's half of the wiring: an [`InbandDriver`] sits in front of the terminal parser
//! of every terminal pane (local, SSH, Telnet and serial alike), hands output to the
//! handshake detector, runs the session a handshake starts, and does what the session
//! asks - the local files it reads and writes, the questions it puts to the user, the
//! tasks it reports to the window's transfer list. What it returns to the pane is one
//! [`Step`]: the bytes the terminal shows, the bytes to write back to the remote end
//! (raw, ahead of any user input), and the news for the window.
//!
//! The transfer list is reached through an [`InbandChannel`], the same
//! [`TransferChannel`] seam an SFTP connection uses, so a ZMODEM or trzsz file is a row
//! of the same list with the same progress, speed and cancel button. A list action
//! (cancel, an overwrite answer) comes back as a [`TransferCommand`] the pane reads
//! with [`InbandDriver::commands`].
//!
//! Nothing here holds a window or a session, which is what lets the tests at the end
//! run a whole transfer against the protocol crate's own state machines.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use shellune_core::{
    OverwriteChoice, SessionId, Transfer, TransferDirection, TransferEvent, TransferFailure,
    TransferId, TransferProtocol, TransferUpdate, partial_path, renamed_target,
};
use shellune_inband::{
    Detector, Direction, InbandError, InbandEvent, InbandSession, IncomingDecision, IncomingFile,
    Outcome, OutgoingFile, Protocol,
};
use shellune_ssh::TransferCommand;

use crate::app::copy;
use crate::app::transfers::TransferChannel;

/// How long a trzsz upload started from a drop or the menu waits for `trz` to answer
/// before the pane says the remote end has no trzsz.
pub const TRZ_HANDSHAKE_WAIT: Duration = Duration::from_secs(10);

/// How often a running transfer is ticked: its timeouts, the quiet line a stopping
/// ZMODEM session waits for, and the answers from the transfer list.
pub const TICK: Duration = Duration::from_millis(250);

/// How long output that only looked like the start of a handshake is held back before
/// it is shown anyway.
pub const HOLD: Duration = Duration::from_millis(150);

/// What the pane and the window's transfer list share.
///
/// The pane creates the tasks (it alone knows when a file begins) and reports their
/// updates; the list sends back what the user did with them.
#[derive(Default)]
struct Shared {
    tasks: Vec<Transfer>,
    events: Vec<TransferEvent>,
    commands: VecDeque<TransferCommand>,
}

/// The transfer list's end of one pane's in-band transfers.
#[derive(Clone, Default)]
pub struct InbandChannel(Rc<RefCell<Shared>>);

impl std::fmt::Debug for InbandChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("InbandChannel")
    }
}

impl TransferChannel for InbandChannel {
    fn send(&mut self, command: TransferCommand) -> bool {
        self.0.borrow_mut().commands.push_back(command);
        true
    }

    fn drain(&mut self) -> Vec<TransferEvent> {
        std::mem::take(&mut self.0.borrow_mut().events)
    }

    fn adopt(&mut self) -> Vec<Transfer> {
        std::mem::take(&mut self.0.borrow_mut().tasks)
    }
}

/// A question a transfer puts to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// The remote end (`rz`, `trz`) waits for files; `directory` when it takes a whole
    /// directory (`trz -d`).
    Upload { directory: bool },
    /// The remote end (`sz`, `tsz`) is about to send: where do the files go.
    SaveLocation,
}

/// What the pane asks of the window about in-band transfers.
#[derive(Clone, Debug)]
pub enum InbandRequest {
    /// Open the file chooser for an upload the remote end waits for.
    ChooseUpload {
        /// The remote end takes a directory (`trz -d`).
        directory: bool,
    },
    /// The remote end is about to send: offer the remembered save location.
    ChooseSaveLocation,
    /// The user wants another folder than the one offered.
    ChooseSaveFolder,
    /// The right-click entry: choose files, then the pane starts `trz` with them.
    PickForTrzsz,
    /// This pane's tasks in the transfer list changed.
    Transfers,
    /// Something the user is told.
    Notice(InbandNotice),
}

/// What a pane tells the user about a transfer that did not happen as asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InbandNotice {
    /// A handshake arrived in a pane that broadcasts its input; it was refused.
    RefusedWhileBroadcasting,
    /// `trz` was typed for an upload but no trzsz handshake followed.
    NoTrzsz,
    /// Files were dropped while a transfer already runs in the terminal.
    Busy,
    /// Files were dropped while a full-screen program (the alternate screen) runs:
    /// `trz` would be typed into that program, so it was not.
    FullScreen,
    /// The transfer failed.
    Failed {
        protocol: Protocol,
        error: InbandError,
    },
}

/// How a transfer ended, for the pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub protocol: Protocol,
    pub outcome: Outcome,
}

/// What one call into the driver produced, in the order the pane applies it.
#[derive(Debug, Default)]
pub struct Step {
    /// Bytes for the terminal: ordinary output, never a protocol byte.
    pub terminal: Vec<u8>,
    /// Bytes to write to the remote end, unmodified and in order, ahead of user input.
    pub writes: Vec<Vec<u8>>,
    /// A new question for the user.
    pub question: Option<Question>,
    /// A transfer started.
    pub started: Option<Protocol>,
    /// The transfer ended.
    pub ended: Option<Ended>,
    /// A handshake was refused because the pane broadcasts its input.
    pub refused: bool,
    /// A trzsz upload waited for `trz` in vain.
    pub no_trzsz: bool,
    /// The transfer list has news.
    pub tasks: bool,
}

/// A trzsz upload the user started by dropping files or from the menu: `trz` was typed
/// and the files answer its handshake.
#[derive(Debug)]
struct PendingTrz {
    paths: Vec<PathBuf>,
    deadline: Instant,
}

/// One local file or directory an upload offered.
#[derive(Debug)]
struct Upload {
    path: PathBuf,
    size: u64,
    task: Option<TransferId>,
    file: Option<File>,
    started: bool,
    finished: bool,
}

/// One file the remote end offered.
#[derive(Debug)]
struct Download {
    target: PathBuf,
    partial: PathBuf,
    file: Option<File>,
    task: TransferId,
    total: Option<u64>,
    written: u64,
    /// The file is not saved (the user kept the existing one).
    skip: bool,
    /// The file exists and the list asks whether it is replaced.
    awaiting: bool,
    started: bool,
    finished: bool,
}

/// The transfer a pane runs now.
#[derive(Debug)]
struct Active {
    session: InbandSession,
    protocol: Protocol,
    /// The question still open, if any.
    question: Option<Question>,
    /// The save location the window offered, shown until the user answers.
    offered: Option<PathBuf>,
    save_dir: Option<PathBuf>,
    uploads: Vec<Upload>,
    downloads: HashMap<usize, Download>,
}

/// The in-band transfers of one pane.
#[derive(Default)]
pub struct InbandDriver {
    detector: Detector,
    active: Option<Active>,
    shared: InbandChannel,
    session: Option<SessionId>,
    pending_trz: Option<PendingTrz>,
    /// What a finished session left over, still to be scanned as output.
    leftover: Option<Vec<u8>>,
    /// When output was last held back as a possible handshake start.
    held_since: Option<Instant>,
}

impl std::fmt::Debug for InbandDriver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InbandDriver")
            .field("active", &self.active.is_some())
            .finish_non_exhaustive()
    }
}

impl InbandDriver {
    /// The transfer list's end of this pane's transfers.
    #[must_use]
    pub fn channel(&self) -> InbandChannel {
        self.shared.clone()
    }

    /// The session the pane shows, which every task it creates belongs to.
    pub fn set_session(&mut self, session: SessionId) {
        self.session = Some(session);
    }

    /// Whether a transfer runs: the terminal takes no input but a cancel.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Whether a transfer runs or a trzsz upload waits for its handshake.
    #[must_use]
    pub fn is_engaged(&self) -> bool {
        self.active.is_some() || self.pending_trz.is_some()
    }

    /// Whether the pane still has something to tick: a transfer, a trzsz upload
    /// waiting for its handshake, or output held back.
    #[must_use]
    pub fn needs_ticks(&self) -> bool {
        self.is_engaged() || self.detector.pending() > 0
    }

    /// The protocol of the running transfer.
    #[must_use]
    pub fn protocol(&self) -> Option<Protocol> {
        self.active.as_ref().map(|active| active.protocol)
    }

    /// Which way the running transfer goes.
    #[must_use]
    pub fn direction(&self) -> Option<Direction> {
        self.active
            .as_ref()
            .map(|active| active.session.direction())
    }

    /// Whether the running transfer is stopping (ZMODEM waits for the remote end to let
    /// go of the terminal).
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.session.is_stopping())
    }

    /// The question the running transfer waits on.
    #[must_use]
    pub fn question(&self) -> Option<&Question> {
        self.active
            .as_ref()
            .and_then(|active| active.question.as_ref())
    }

    /// The save location offered for the open [`Question::SaveLocation`].
    #[must_use]
    pub fn offered_location(&self) -> Option<&Path> {
        self.active
            .as_ref()
            .filter(|active| active.question == Some(Question::SaveLocation))
            .and_then(|active| active.offered.as_deref())
    }

    /// Whether a trzsz upload waits for `trz` to answer.
    #[cfg(test)]
    #[must_use]
    pub fn awaiting_trz(&self) -> bool {
        self.pending_trz.is_some()
    }

    /// How many files the running transfer has seen so far.
    #[must_use]
    pub fn file_count(&self) -> usize {
        self.active.as_ref().map_or(0, |active| {
            active
                .uploads
                .iter()
                .filter(|upload| upload.task.is_some())
                .count()
                + active.downloads.len()
        })
    }

    /// Output the remote end sent. With `refuse` (the pane broadcasts its input) a
    /// handshake is answered with a cancel instead of a transfer.
    pub fn output(&mut self, bytes: &[u8], refuse: bool, now: Instant) -> Step {
        let mut step = Step::default();
        if let Some(active) = self.active.as_mut() {
            let events = active.session.feed(bytes);
            self.handle(events, &mut step);
        } else {
            self.scan(bytes, refuse, &mut step);
        }
        self.rescan(refuse, &mut step);
        if self.active.is_none() && self.detector.pending() > 0 {
            self.held_since.get_or_insert(now);
        } else {
            self.held_since = None;
        }
        step
    }

    /// Output held back because it looked like the start of a handshake, released
    /// because nothing completed it.
    pub fn flush(&mut self) -> Vec<u8> {
        self.held_since = None;
        if self.active.is_some() {
            return Vec::new();
        }
        self.detector.flush()
    }

    /// The files the user chose for [`Question::Upload`]; `None` declines, which
    /// cancels the remote end.
    pub fn choose_upload(&mut self, paths: Option<Vec<PathBuf>>) -> Step {
        let mut step = Step::default();
        let Some(active) = self.active.as_mut() else {
            return step;
        };
        let Some(Question::Upload { directory }) = active.question.clone() else {
            return step;
        };
        active.question = None;
        let events = self.answer_upload(paths.unwrap_or_default(), directory, &mut step);
        self.handle(events, &mut step);
        self.rescan(false, &mut step);
        step
    }

    /// The window offers where the files of [`Question::SaveLocation`] go; the pane
    /// shows it until the user answers.
    pub fn offer_save_location(&mut self, directory: PathBuf) {
        if let Some(active) = self.active.as_mut()
            && active.question == Some(Question::SaveLocation)
        {
            active.offered = Some(directory);
        }
    }

    /// Where the files go; `None` declines, which cancels the remote end.
    pub fn confirm_save_location(&mut self, directory: Option<PathBuf>) -> Step {
        let mut step = Step::default();
        let Some(active) = self.active.as_mut() else {
            return step;
        };
        if active.question != Some(Question::SaveLocation) {
            return step;
        }
        active.question = None;
        let events = match directory {
            Some(directory) if std::fs::create_dir_all(&directory).is_ok() => {
                active.save_dir = Some(directory);
                active.session.confirm_save_location()
            }
            Some(directory) => active
                .session
                .fail_locally(format!("{} cannot be created", directory.to_string_lossy())),
            None => active.session.cancel(),
        };
        self.handle(events, &mut step);
        self.rescan(false, &mut step);
        step
    }

    /// Starts a trzsz upload of `paths`: the pane types `trz` (or `trz -d` when one of
    /// them is a directory), and the handshake that follows is answered with them.
    /// Returns the command to type, or `None` when a transfer already runs or waits.
    pub fn start_trz(&mut self, paths: Vec<PathBuf>, now: Instant) -> Option<&'static str> {
        if self.is_engaged() || paths.is_empty() {
            return None;
        }
        let directory = paths.iter().any(|path| path.is_dir());
        self.pending_trz = Some(PendingTrz {
            paths,
            deadline: now + TRZ_HANDSHAKE_WAIT,
        });
        Some(if directory { "trz -d\r" } else { "trz\r" })
    }

    /// The user stopped the transfer (or the trzsz upload waiting for its handshake).
    pub fn cancel(&mut self) -> Step {
        let mut step = Step::default();
        self.pending_trz = None;
        if let Some(active) = self.active.as_mut() {
            active.question = None;
            let events = active.session.cancel();
            self.handle(events, &mut step);
            self.rescan(false, &mut step);
        }
        step
    }

    /// The clock: timeouts of the running transfer, and of a trzsz upload waiting for
    /// its handshake.
    pub fn tick(&mut self, now: Instant) -> Step {
        let mut step = Step::default();
        if self
            .pending_trz
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && self.active.is_none()
        {
            self.pending_trz = None;
            step.no_trzsz = true;
        }
        if let Some(active) = self.active.as_mut() {
            let events = active.session.tick(now);
            self.handle(events, &mut step);
            self.rescan(false, &mut step);
        } else if self
            .held_since
            .is_some_and(|since| now.saturating_duration_since(since) >= HOLD)
        {
            step.terminal = self.flush();
        }
        step
    }

    /// What the user did in the transfer list: a cancel, an overwrite answer.
    pub fn commands(&mut self) -> Step {
        let mut step = Step::default();
        loop {
            let command = self.shared.0.borrow_mut().commands.pop_front();
            let Some(command) = command else {
                break;
            };
            match command {
                TransferCommand::Cancel { transfer } => {
                    if self.owns(transfer) {
                        let more = self.cancel();
                        merge(&mut step, more);
                    }
                }
                TransferCommand::Decide { transfer, choice } => {
                    self.decide(transfer, choice, &mut step);
                }
                // Nothing else is offered for an in-band task: it cannot pause, and a
                // retry would need the remote program to start again.
                TransferCommand::Start(_)
                | TransferCommand::Pause { .. }
                | TransferCommand::Resume { .. } => {}
            }
        }
        step
    }

    /// The session ended under the transfer: every file not done fails, and the pane
    /// goes back to plain output.
    pub fn session_ended(&mut self, failure: TransferFailure) -> Step {
        let mut step = Step::default();
        self.pending_trz = None;
        self.leftover = None;
        self.held_since = None;
        self.detector = Detector::new();
        if let Some(mut active) = self.active.take() {
            let update = TransferUpdate::Failed {
                failure,
                residue: None,
                resume: None,
            };
            self.settle(&mut active, &update, &mut step);
            step.ended = Some(Ended {
                protocol: active.protocol,
                outcome: Outcome::Failed(InbandError::RemoteAborted),
            });
        }
        step
    }

    fn owns(&self, transfer: TransferId) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active
                .uploads
                .iter()
                .any(|upload| upload.task == Some(transfer))
                || active
                    .downloads
                    .values()
                    .any(|download| download.task == transfer)
        })
    }

    fn decide(&mut self, transfer: TransferId, choice: OverwriteChoice, step: &mut Step) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let Some(download) = active
            .downloads
            .values_mut()
            .find(|download| download.task == transfer && download.awaiting)
        else {
            return;
        };
        download.awaiting = false;
        let mut updates = Vec::new();
        let decision = match choice {
            OverwriteChoice::KeepExisting => {
                download.skip = true;
                download.finished = true;
                updates.push(TransferUpdate::Cancelled {
                    residue: None,
                    resume: None,
                });
                IncomingDecision::Skip
            }
            OverwriteChoice::Replace => {
                download.started = true;
                updates.push(TransferUpdate::OverwriteConfirmed);
                IncomingDecision::ACCEPT
            }
            OverwriteChoice::Rename => {
                let parent = download
                    .target
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let name = download
                    .target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let renamed = renamed_target(&name, |candidate| parent.join(candidate).exists());
                download.target = parent.join(&renamed);
                download.partial = PathBuf::from(partial_path(
                    TransferDirection::Download,
                    &download.target.to_string_lossy(),
                    download.task,
                ));
                download.started = true;
                updates.push(TransferUpdate::OverwriteConfirmed);
                IncomingDecision::Accept {
                    reported_name: Some(renamed),
                }
            }
        };
        let task = download.task;
        for update in updates {
            self.report(task, update, step);
        }
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let events = active.session.decide_incoming(decision);
        self.handle(events, step);
        self.rescan(false, step);
    }

    /// Scans output while no transfer runs.
    fn scan(&mut self, bytes: &[u8], refuse: bool, step: &mut Step) {
        let scan = self.detector.feed(bytes);
        step.terminal.extend(scan.output);
        let Some(handshake) = scan.handshake else {
            return;
        };
        let upload = handshake.direction == Direction::Upload;
        let (session, events) = InbandSession::start(handshake);
        let protocol = session.protocol();
        // A trzsz upload started here answers its handshake; any other handshake ends
        // the wait for it.
        if !(upload && protocol == Protocol::Trzsz) {
            self.pending_trz = None;
        }
        self.active = Some(Active {
            session,
            protocol,
            question: None,
            offered: None,
            save_dir: None,
            uploads: Vec::new(),
            downloads: HashMap::new(),
        });
        step.started = Some(protocol);
        if refuse {
            // A broadcasting pane takes no transfer: one handshake would otherwise be
            // answered with the same files in every member (R1).
            self.pending_trz = None;
            step.refused = true;
            let Some(active) = self.active.as_mut() else {
                return;
            };
            let cancel = active.session.cancel_dropping(events);
            self.handle(cancel, step);
            return;
        }
        self.handle(events, step);
    }

    /// Scans what a finished session left over, which can hold the next handshake.
    fn rescan(&mut self, refuse: bool, step: &mut Step) {
        while self.active.is_none() {
            let Some(leftover) = self.leftover.take() else {
                return;
            };
            self.scan(&leftover, refuse, step);
        }
    }

    fn report(&self, task: TransferId, update: TransferUpdate, step: &mut Step) {
        self.shared.0.borrow_mut().events.push(TransferEvent {
            transfer: task,
            update,
        });
        step.tasks = true;
    }

    fn add_task(&self, task: Transfer, step: &mut Step) -> TransferId {
        let id = task.id();
        self.shared.0.borrow_mut().tasks.push(task);
        step.tasks = true;
        id
    }

    fn transfer_protocol(protocol: Protocol) -> TransferProtocol {
        match protocol {
            Protocol::Zmodem => TransferProtocol::Zmodem,
            Protocol::Trzsz => TransferProtocol::Trzsz,
        }
    }

    /// Answers the upload question with `paths`, registering a task per file.
    fn answer_upload(
        &mut self,
        paths: Vec<PathBuf>,
        directory: bool,
        step: &mut Step,
    ) -> Vec<InbandEvent> {
        let entries = outgoing(&paths, directory);
        let session = self.session.unwrap_or_default();
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        let protocol = Self::transfer_protocol(active.protocol);
        let mut uploads = Vec::with_capacity(entries.len());
        let mut tasks = Vec::new();
        for (file, path) in &entries {
            let task = (!file.is_dir).then(|| {
                let transfer = Transfer::queued_over(
                    session,
                    protocol,
                    TransferDirection::Upload,
                    path.to_string_lossy().into_owned(),
                    file.path.join("/"),
                );
                let id = transfer.id();
                tasks.push(transfer);
                id
            });
            uploads.push(Upload {
                path: path.clone(),
                size: file.size,
                task,
                file: None,
                started: false,
                finished: false,
            });
        }
        active.uploads = uploads;
        let files: Vec<OutgoingFile> = entries.into_iter().map(|(file, _)| file).collect();
        let events = active.session.choose_upload(files);
        for task in tasks {
            self.add_task(task, step);
        }
        events
    }

    /// Handles what one call into the session returned, in order.
    fn handle(&mut self, events: Vec<InbandEvent>, step: &mut Step) {
        let mut queue: VecDeque<InbandEvent> = events.into();
        while let Some(event) = queue.pop_front() {
            if self.active.is_none() {
                // Only a cancel's remaining writes can follow the end.
                if let InbandEvent::Write(bytes) = event {
                    step.writes.push(bytes);
                }
                continue;
            }
            let more = match event {
                InbandEvent::Write(bytes) => {
                    step.writes.push(bytes);
                    Vec::new()
                }
                InbandEvent::ChooseUpload { directory } => {
                    if let Some(pending) = self.pending_trz.take() {
                        self.answer_upload(pending.paths, directory, step)
                    } else {
                        let question = Question::Upload { directory };
                        if let Some(active) = self.active.as_mut() {
                            active.question = Some(question.clone());
                        }
                        step.question = Some(question);
                        Vec::new()
                    }
                }
                InbandEvent::ChooseSaveLocation => {
                    self.pending_trz = None;
                    if let Some(active) = self.active.as_mut() {
                        active.question = Some(Question::SaveLocation);
                    }
                    step.question = Some(Question::SaveLocation);
                    Vec::new()
                }
                InbandEvent::IncomingFile(file) => self.incoming(file, step),
                InbandEvent::FileData {
                    index,
                    offset,
                    data,
                } => match self.write_data(index, offset, &data) {
                    Ok(()) => Vec::new(),
                    Err(reason) => {
                        let unhandled = std::mem::take(&mut queue);
                        self.active.as_mut().map_or_else(Vec::new, |active| {
                            active.session.fail_locally_dropping(reason, unhandled)
                        })
                    }
                },
                InbandEvent::ReadFile { index, offset, len } => {
                    match self.read_data(index, offset, len, step) {
                        Ok(data) => self.active.as_mut().map_or_else(Vec::new, |active| {
                            active.session.supply(index, offset, &data)
                        }),
                        Err(reason) => {
                            let unhandled = std::mem::take(&mut queue);
                            self.active.as_mut().map_or_else(Vec::new, |active| {
                                active.session.fail_locally_dropping(reason, unhandled)
                            })
                        }
                    }
                }
                InbandEvent::Progress {
                    index,
                    transferred,
                    total,
                } => {
                    self.progress(index, transferred, total, step);
                    Vec::new()
                }
                InbandEvent::FileCompleted { index } => {
                    self.completed(index, step);
                    Vec::new()
                }
                InbandEvent::FileSkipped { index } => {
                    self.skipped(index, step);
                    Vec::new()
                }
                InbandEvent::Finished { outcome, leftover } => {
                    self.finished(outcome, leftover, step);
                    Vec::new()
                }
            };
            queue.extend(more);
        }
    }

    /// A file or directory the remote end offers: decided at once unless the file
    /// exists, in which case the transfer list asks.
    fn incoming(&mut self, file: IncomingFile, step: &mut Step) -> Vec<InbandEvent> {
        let session = self.session.unwrap_or_default();
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        let Some(save_dir) = active.save_dir.clone() else {
            return active.session.decide_incoming(IncomingDecision::Skip);
        };
        // The protocol crate cleans the remote end's path, but what is joined below the
        // save location is checked again here: a name it let through that still climbs
        // out, or that Windows reads as a device, is refused before anything is created.
        let Some(target) = safe_target(&save_dir, &file.path) else {
            return self.refuse_unsafe(&file, &save_dir, step);
        };
        if file.is_dir {
            return match std::fs::create_dir_all(&target) {
                Ok(()) => active.session.decide_incoming(IncomingDecision::ACCEPT),
                Err(error) => active
                    .session
                    .fail_locally(format!("{}: {error}", target.to_string_lossy())),
            };
        }
        if let Some(parent) = target.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            return active
                .session
                .fail_locally(format!("{}: {error}", parent.to_string_lossy()));
        }
        let transfer = Transfer::queued_over(
            session,
            Self::transfer_protocol(active.protocol),
            TransferDirection::Download,
            file.path.join("/"),
            target.to_string_lossy().into_owned(),
        );
        let task = transfer.id();
        let exists = target.exists();
        active.downloads.insert(
            file.index,
            Download {
                partial: PathBuf::from(partial_path(
                    TransferDirection::Download,
                    &target.to_string_lossy(),
                    task,
                )),
                target,
                file: None,
                task,
                total: file.size,
                written: 0,
                skip: false,
                awaiting: exists,
                started: !exists,
                finished: false,
            },
        );
        self.add_task(transfer, step);
        if exists {
            // Nothing is written until the user answers in the transfer list.
            self.report(
                task,
                TransferUpdate::TargetExists { total: file.size },
                step,
            );
            return Vec::new();
        }
        self.report(task, TransferUpdate::Started, step);
        self.active.as_mut().map_or_else(Vec::new, |active| {
            active.session.decide_incoming(IncomingDecision::ACCEPT)
        })
    }

    /// A file or directory whose path is not safe to save: its row in the transfer
    /// list fails with the reason, and the remote end is told to skip it (trzsz, which
    /// cannot skip, sends it into nothing).
    fn refuse_unsafe(
        &mut self,
        file: &IncomingFile,
        save_dir: &Path,
        step: &mut Step,
    ) -> Vec<InbandEvent> {
        let session = self.session.unwrap_or_default();
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        let transfer = Transfer::queued_over(
            session,
            Self::transfer_protocol(active.protocol),
            TransferDirection::Download,
            file.path.join("/"),
            save_dir.to_string_lossy().into_owned(),
        );
        let task = transfer.id();
        // Kept as a finished, skipped download so the file counts as seen and nothing
        // the remote end still sends for it is written anywhere.
        active.downloads.insert(
            file.index,
            Download {
                target: save_dir.to_path_buf(),
                partial: PathBuf::new(),
                file: None,
                task,
                total: file.size,
                written: 0,
                skip: true,
                awaiting: false,
                started: false,
                finished: true,
            },
        );
        self.add_task(transfer, step);
        self.report(
            task,
            TransferUpdate::Failed {
                failure: TransferFailure::Refused {
                    reason: copy::UNSAFE_REMOTE_PATH.to_owned(),
                },
                residue: None,
                resume: None,
            },
            step,
        );
        self.active.as_mut().map_or_else(Vec::new, |active| {
            active.session.decide_incoming(IncomingDecision::Skip)
        })
    }

    fn write_data(&mut self, index: usize, offset: u64, data: &[u8]) -> Result<(), String> {
        let Some(download) = self
            .active
            .as_mut()
            .and_then(|active| active.downloads.get_mut(&index))
        else {
            return Ok(());
        };
        if download.skip || download.finished {
            return Ok(());
        }
        let describe =
            |error: std::io::Error, path: &Path| format!("{}: {error}", path.to_string_lossy());
        if download.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&download.partial)
                .map_err(|error| describe(error, &download.partial))?;
            download.file = Some(file);
        }
        let Some(file) = download.file.as_mut() else {
            return Ok(());
        };
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.write_all(data))
            .map_err(|error| describe(error, &download.partial))?;
        download.written = download.written.max(offset + data.len() as u64);
        Ok(())
    }

    fn read_data(
        &mut self,
        index: usize,
        offset: u64,
        len: usize,
        step: &mut Step,
    ) -> Result<Vec<u8>, String> {
        let Some(upload) = self
            .active
            .as_mut()
            .and_then(|active| active.uploads.get_mut(index))
        else {
            return Ok(Vec::new());
        };
        let describe =
            |error: std::io::Error, path: &Path| format!("{}: {error}", path.to_string_lossy());
        if upload.file.is_none() {
            upload.file =
                Some(File::open(&upload.path).map_err(|error| describe(error, &upload.path))?);
        }
        let start = !upload.started;
        upload.started = true;
        let task = upload.task;
        let path = upload.path.clone();
        let Some(file) = upload.file.as_mut() else {
            return Ok(Vec::new());
        };
        let mut data = vec![0; len];
        let mut filled = 0;
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| describe(error, &path))?;
        while filled < len {
            match file.read(&mut data[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(describe(error, &path)),
            }
        }
        data.truncate(filled);
        if start && let Some(task) = task {
            self.report(task, TransferUpdate::Started, step);
        }
        Ok(data)
    }

    fn progress(&mut self, index: usize, transferred: u64, total: Option<u64>, step: &mut Step) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let (task, start) = match active.session.direction() {
            Direction::Upload => match active.uploads.get_mut(index) {
                Some(upload) if !upload.finished => {
                    let start = !upload.started;
                    upload.started = true;
                    (upload.task, start)
                }
                _ => (None, false),
            },
            Direction::Download => match active.downloads.get_mut(&index) {
                Some(download) if !download.finished && !download.skip && !download.awaiting => {
                    let start = !download.started;
                    download.started = true;
                    download.total = total.or(download.total);
                    (Some(download.task), start)
                }
                _ => (None, false),
            },
        };
        let Some(task) = task else {
            return;
        };
        if start {
            self.report(task, TransferUpdate::Started, step);
        }
        self.report(task, TransferUpdate::Progress { transferred, total }, step);
    }

    fn completed(&mut self, index: usize, step: &mut Step) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let mut updates = Vec::new();
        match active.session.direction() {
            Direction::Upload => {
                if let Some(upload) = active.uploads.get_mut(index)
                    && !upload.finished
                    && let Some(task) = upload.task
                {
                    upload.finished = true;
                    upload.file = None;
                    if !upload.started {
                        upload.started = true;
                        updates.push((task, TransferUpdate::Started));
                    }
                    updates.push((task, TransferUpdate::Completed { bytes: upload.size }));
                }
            }
            Direction::Download => {
                if let Some(download) = active.downloads.get_mut(&index)
                    && !download.finished
                    && !download.skip
                {
                    download.finished = true;
                    if !download.started {
                        download.started = true;
                        updates.push((download.task, TransferUpdate::Started));
                    }
                    updates.push((download.task, finalize(download)));
                }
            }
        }
        for (task, update) in updates {
            self.report(task, update, step);
        }
    }

    fn skipped(&mut self, index: usize, step: &mut Step) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let task = match active.session.direction() {
            Direction::Upload => active.uploads.get_mut(index).and_then(|upload| {
                let open = !upload.finished;
                upload.finished = true;
                upload.file = None;
                upload.task.filter(|_| open)
            }),
            Direction::Download => active.downloads.get_mut(&index).and_then(|download| {
                let open = !download.finished;
                download.finished = true;
                discard(download);
                open.then_some(download.task)
            }),
        };
        if let Some(task) = task {
            self.report(
                task,
                TransferUpdate::Cancelled {
                    residue: None,
                    resume: None,
                },
                step,
            );
        }
    }

    fn finished(&mut self, outcome: Outcome, leftover: Vec<u8>, step: &mut Step) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        let upload = active.session.direction() == Direction::Upload;
        let update = match &outcome {
            Outcome::Completed { .. } | Outcome::Cancelled => TransferUpdate::Cancelled {
                residue: None,
                resume: None,
            },
            Outcome::Failed(error) => TransferUpdate::Failed {
                failure: failure_of(error, upload),
                residue: None,
                resume: None,
            },
        };
        self.settle(&mut active, &update, step);
        step.ended = Some(Ended {
            protocol: active.protocol,
            outcome,
        });
        self.leftover = Some(leftover);
    }

    /// Ends every task of `active` that is not done with `update`, removing what a
    /// download left half written.
    fn settle(&self, active: &mut Active, update: &TransferUpdate, step: &mut Step) {
        let mut tasks = Vec::new();
        for upload in &mut active.uploads {
            if !upload.finished
                && let Some(task) = upload.task
            {
                upload.finished = true;
                upload.file = None;
                tasks.push(task);
            }
        }
        for download in active.downloads.values_mut() {
            if !download.finished {
                download.finished = true;
                discard(download);
                tasks.push(download.task);
            }
        }
        for task in tasks {
            self.report(task, update.clone(), step);
        }
    }
}

/// Where a file the remote end offers under `parts` is saved below `save_dir`, or
/// `None` when that path is not safe to write.
///
/// Every component must name one ordinary entry ([`safe_component`]), and the joined
/// path must still lie below `save_dir` with exactly one normal component per part, so
/// nothing a platform reads differently can climb out of the save location.
#[must_use]
pub fn safe_target<S: AsRef<str>>(save_dir: &Path, parts: &[S]) -> Option<PathBuf> {
    if parts.is_empty() || !parts.iter().all(|part| safe_component(part.as_ref())) {
        return None;
    }
    let mut target = save_dir.to_path_buf();
    for part in parts {
        target.push(part.as_ref());
    }
    let below = target.strip_prefix(save_dir).ok()?;
    let normal = below.components().count() == parts.len()
        && below
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    normal.then_some(target)
}

/// Whether one component of a remote path names a single ordinary entry on any
/// platform: not empty, not `.` or `..` (nor only dots and spaces, which Windows trims
/// to them), no separator, drive colon or control character, not rooted, and not a
/// Windows device name.
#[must_use]
pub fn safe_component(part: &str) -> bool {
    if part.is_empty()
        || part
            .chars()
            .any(|c| c == '/' || c == '\\' || c == ':' || c.is_control())
        || part.chars().all(|c| c == '.' || c == ' ')
    {
        return false;
    }
    let path = Path::new(part);
    if path.is_absolute() || path.has_root() {
        return false;
    }
    !windows_reserved(part)
}

/// Whether Windows reads `part` as a device (`CON`, `NUL`, `COM1`, `LPT9`, …), with any
/// extension and in any case.
fn windows_reserved(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let digit = chars.next();
    (prefix == "COM" || prefix == "LPT")
        && chars.next().is_none()
        && digit.is_some_and(|digit| matches!(digit, '0'..='9' | '¹' | '²' | '³'))
}

/// Moves a complete download from its partial file onto its target.
fn finalize(download: &mut Download) -> TransferUpdate {
    let file = download.file.take();
    let flushed = match file {
        Some(mut file) => file.flush().and_then(|()| file.sync_all()),
        // An empty file never received a byte: it is created now.
        None => File::create(&download.partial).map(drop),
    };
    let moved = flushed.and_then(|()| std::fs::rename(&download.partial, &download.target));
    match moved {
        Ok(()) => TransferUpdate::Completed {
            bytes: download.written,
        },
        Err(_) => {
            let _ = std::fs::remove_file(&download.partial);
            TransferUpdate::Failed {
                failure: TransferFailure::DestinationUnwritable,
                residue: None,
                resume: None,
            }
        }
    }
}

/// Removes the partial file of a download that will not complete.
fn discard(download: &mut Download) {
    if download.file.take().is_some() || download.partial.exists() {
        let _ = std::fs::remove_file(&download.partial);
    }
}

/// What a transfer list says about a session that failed.
fn failure_of(error: &InbandError, upload: bool) -> TransferFailure {
    match error {
        InbandError::RemoteAborted => TransferFailure::RemoteAborted,
        // The remote end went quiet: from here that is a lost line.
        InbandError::Timeout => TransferFailure::ConnectionLost,
        InbandError::Local(_) if upload => TransferFailure::SourceUnreadable,
        InbandError::Local(_) => TransferFailure::DestinationUnwritable,
        InbandError::Remote(reason) => TransferFailure::Refused {
            reason: reason.clone(),
        },
        InbandError::Protocol(_) | InbandError::Checksum { .. } => TransferFailure::Refused {
            reason: error.to_string(),
        },
    }
}

/// Adds a later step's results to an earlier one.
fn merge(step: &mut Step, more: Step) {
    step.terminal.extend(more.terminal);
    step.writes.extend(more.writes);
    step.question = more.question.or(step.question.take());
    step.started = more.started.or(step.started);
    step.ended = more.ended.or(step.ended.take());
    step.refused |= more.refused;
    step.no_trzsz |= more.no_trzsz;
    step.tasks |= more.tasks;
}

/// The entries an upload of `paths` offers, each with the local path it is read from.
///
/// A file is offered under its own name. With `directory` a chosen directory is
/// offered whole, itself first and then its contents in name order, each under its
/// path below the chosen directory's parent; without it a directory is offered as one
/// entry the protocol then skips. A path that cannot be read is left out.
#[must_use]
pub fn outgoing(paths: &[PathBuf], directory: bool) -> Vec<(OutgoingFile, PathBuf)> {
    let mut entries = Vec::new();
    for (id, path) in paths.iter().enumerate() {
        let path_id = u32::try_from(id).unwrap_or(u32::MAX);
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        walk(path, vec![name], path_id, directory, &mut entries);
    }
    entries
}

fn walk(
    path: &Path,
    remote: Vec<String>,
    path_id: u32,
    directory: bool,
    entries: &mut Vec<(OutgoingFile, PathBuf)>,
) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs());
    let is_dir = metadata.is_dir();
    entries.push((
        OutgoingFile {
            path: remote.clone(),
            is_dir,
            size: if is_dir { 0 } else { metadata.len() },
            modified,
            path_id,
        },
        path.to_path_buf(),
    ));
    if !is_dir || !directory {
        return;
    }
    let Ok(read) = std::fs::read_dir(path) else {
        return;
    };
    let mut children: Vec<PathBuf> = read.flatten().map(|entry| entry.path()).collect();
    children.sort();
    for child in children {
        let Some(name) = child
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let mut below = remote.clone();
        below.push(name);
        walk(&child, below, path_id, directory, entries);
    }
}

/// The remote program, played by the protocol crate's own state machines: `sz` or `tsz`
/// sending files from memory, `rz` or `trz` receiving them into memory.
#[cfg(test)]
pub(crate) mod peer {
    use std::collections::{BTreeMap, VecDeque};
    use std::time::Instant;

    use shellune_inband::zmodem::frame::{Header, hex_header, kind};
    use shellune_inband::{
        Detector, InbandEvent, InbandSession, IncomingDecision, Outcome, OutgoingFile,
    };

    /// The remote end of a terminal.
    #[derive(Default)]
    pub(crate) struct Peer {
        detector: Detector,
        session: Option<InbandSession>,
        /// The files it sends.
        pub uploads: Vec<(OutgoingFile, Vec<u8>)>,
        /// The files it received, by index: the path and the content.
        pub received: BTreeMap<usize, (Vec<String>, Vec<u8>)>,
        /// How its transfer ended.
        pub outcome: Option<Outcome>,
        /// Every byte the pane wrote to it, as it arrived.
        pub heard: Vec<u8>,
        /// The line drops everything it writes past this many bytes.
        pub cut_after: Option<usize>,
        written: usize,
    }

    impl Peer {
        /// A remote `sz` with these files.
        pub(crate) fn sending(files: &[(&str, Vec<u8>)]) -> Self {
            Self {
                uploads: files
                    .iter()
                    .map(|(name, content)| {
                        (
                            OutgoingFile::file(*name, content.len() as u64),
                            content.clone(),
                        )
                    })
                    .collect(),
                ..Self::default()
            }
        }

        /// What the remote `sz` prints when it starts: the command's echo and its
        /// `ZRQINIT`.
        pub(crate) fn sz_start() -> Vec<u8> {
            let mut start = b"sz *\r\n".to_vec();
            start.extend(hex_header(Header::new(kind::ZRQINIT)));
            start
        }

        /// A remote `rz`: it starts as the protocol crate's receiver does, and what it
        /// writes first (its `ZRINIT`) is returned for the pane.
        pub(crate) fn rz() -> (Self, Vec<u8>) {
            let mut peer = Self::default();
            let first = peer.receive_own(&hex_header(Header::new(kind::ZRQINIT)));
            peer.heard.clear();
            (peer, first)
        }

        /// Whether its transfer still runs.
        pub(crate) fn running(&self) -> bool {
            self.session.is_some()
        }

        /// Whether its transfer stopped early and waits for the line to go quiet.
        pub(crate) fn stopping(&self) -> bool {
            self.session
                .as_ref()
                .is_some_and(InbandSession::is_stopping)
        }

        /// Bytes the pane wrote; returns what the remote program writes back.
        pub(crate) fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
            self.heard.extend_from_slice(bytes);
            let mut out = self.receive_own(bytes);
            if let Some(cut) = self.cut_after {
                let room = cut.saturating_sub(self.written);
                out.truncate(room);
            }
            self.written += out.len();
            out
        }

        fn receive_own(&mut self, bytes: &[u8]) -> Vec<u8> {
            let events = match &mut self.session {
                Some(session) => session.feed(bytes),
                None => {
                    let scan = self.detector.feed(bytes);
                    let Some(handshake) = scan.handshake else {
                        return Vec::new();
                    };
                    let (session, events) = InbandSession::start(handshake);
                    self.session = Some(session);
                    events
                }
            };
            self.handle(events)
        }

        /// The remote program's clock; returns what it writes.
        pub(crate) fn tick(&mut self, now: Instant) -> Vec<u8> {
            let events = match &mut self.session {
                Some(session) => session.tick(now),
                None => return Vec::new(),
            };
            self.handle(events)
        }

        fn handle(&mut self, events: Vec<InbandEvent>) -> Vec<u8> {
            let mut out = Vec::new();
            let mut queue: VecDeque<InbandEvent> = events.into();
            while let Some(event) = queue.pop_front() {
                if let InbandEvent::Finished { outcome, .. } = event {
                    self.outcome = Some(outcome);
                    self.session = None;
                    continue;
                }
                let Some(session) = self.session.as_mut() else {
                    if let InbandEvent::Write(bytes) = event {
                        out.extend(bytes);
                    }
                    continue;
                };
                let more = match event {
                    InbandEvent::Write(bytes) => {
                        out.extend(bytes);
                        Vec::new()
                    }
                    InbandEvent::ChooseUpload { .. } => session
                        .choose_upload(self.uploads.iter().map(|(file, _)| file.clone()).collect()),
                    InbandEvent::ChooseSaveLocation => session.confirm_save_location(),
                    InbandEvent::IncomingFile(file) => {
                        self.received
                            .insert(file.index, (file.path.clone(), Vec::new()));
                        session.decide_incoming(IncomingDecision::ACCEPT)
                    }
                    InbandEvent::FileData { index, data, .. } => {
                        if let Some((_, content)) = self.received.get_mut(&index) {
                            content.extend(data);
                        }
                        Vec::new()
                    }
                    InbandEvent::ReadFile { index, offset, len } => {
                        let content = &self.uploads[index].1;
                        let start = (offset as usize).min(content.len());
                        let end = (start + len).min(content.len());
                        session.supply(index, offset, &content[start..end])
                    }
                    _ => Vec::new(),
                };
                queue.extend(more);
            }
            out
        }
    }

    /// Every byte value in an order that depends on `seed`.
    pub(crate) fn content(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::peer::{Peer, content};
    use super::*;
    use shellune_core::{TransferQueue, TransferState};
    use shellune_inband::ZMODEM_CANCEL;

    const PROMPT: &[u8] = b"\r\nuser@host:~$ ";

    /// What lrzsz writes when it aborts.
    const LRZSZ_CANIT: &[u8] =
        b"\x18\x18\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08\x08\x08";

    fn scratch(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = crate::app::view::scratch_run_root().join(format!(
            "inband-{}-{tag}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch folder can be made");
        crate::app::view::remove_with_this_test(dir.clone());
        dir
    }

    /// A pane's driver, its terminal and its transfer list, against a remote program.
    struct Link {
        driver: InbandDriver,
        channel: InbandChannel,
        list: TransferQueue,
        terminal: Vec<u8>,
        peer: Peer,
        now: Instant,
        /// How the pane answers a question; `None` leaves it open.
        answer: AnswerFn,
        prompted: bool,
        questions: Vec<Question>,
    }

    /// How a test answers a transfer's question; `None` leaves it open.
    type AnswerFn = Box<dyn FnMut(&Question) -> Option<Answer>>;

    enum Answer {
        Upload(Option<Vec<PathBuf>>),
        Save(Option<PathBuf>),
    }

    impl Link {
        fn new(peer: Peer, answer: impl FnMut(&Question) -> Option<Answer> + 'static) -> Self {
            let mut driver = InbandDriver::default();
            driver.set_session(SessionId::new());
            let channel = driver.channel();
            Self {
                driver,
                channel,
                list: TransferQueue::new(),
                terminal: Vec::new(),
                peer,
                now: Instant::now(),
                answer: Box::new(answer),
                prompted: false,
                questions: Vec::new(),
            }
        }

        /// Output of the remote end reaches the pane; everything that follows runs
        /// until nothing is left to deliver.
        fn output(&mut self, bytes: &[u8]) {
            let step = self.driver.output(bytes, false, self.now);
            self.apply(step);
        }

        fn apply(&mut self, step: Step) {
            let mut steps = VecDeque::from([step]);
            while let Some(step) = steps.pop_front() {
                self.terminal.extend(&step.terminal);
                self.read_list();
                if let Some(question) = &step.question {
                    self.questions.push(question.clone());
                    match (self.answer)(question) {
                        Some(Answer::Upload(paths)) => {
                            steps.push_back(self.driver.choose_upload(paths));
                        }
                        Some(Answer::Save(directory)) => {
                            steps.push_back(self.driver.confirm_save_location(directory));
                        }
                        None => {}
                    }
                }
                for bytes in step.writes {
                    let mut back = self.peer.receive(&bytes);
                    if self.peer.stopping() {
                        // The remote program lets go once its line is quiet.
                        back.extend(self.peer.tick(self.now));
                        back.extend(self.peer.tick(self.now + Duration::from_secs(1)));
                    }
                    if !self.prompted && !self.peer.running() && self.peer.outcome.is_some() {
                        // The remote program exited: its shell prints a prompt, after
                        // lrzsz's own cancel sequence when it did not complete.
                        self.prompted = true;
                        if !matches!(self.peer.outcome, Some(Outcome::Completed { .. })) {
                            back.extend_from_slice(LRZSZ_CANIT);
                        }
                        back.extend_from_slice(PROMPT);
                    }
                    if !back.is_empty() {
                        steps.push_back(self.driver.output(&back, false, self.now));
                    }
                }
            }
            self.read_list();
        }

        /// Lets the line go quiet, as a stopped transfer waits for.
        fn quiet(&mut self) {
            for _ in 0..12 {
                self.now += Duration::from_millis(500);
                let step = self.driver.tick(self.now);
                self.apply(step);
            }
        }

        fn read_list(&mut self) {
            for task in self.channel.adopt() {
                self.list.add(task);
            }
            for event in self.channel.drain() {
                let _ = self.list.apply(&event);
            }
        }

        fn states(&self) -> Vec<TransferState> {
            self.list
                .transfers()
                .iter()
                .map(|task| task.state().clone())
                .collect()
        }

        fn decide(&mut self, index: usize, choice: OverwriteChoice) {
            let id = self.list.transfers()[index].id();
            let _ = self.channel.send(TransferCommand::Decide {
                transfer: id,
                choice,
            });
            let step = self.driver.commands();
            self.apply(step);
        }
    }

    fn files() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("notes.txt", b"alpha\r\nbeta\n".to_vec()),
            ("empty.txt", Vec::new()),
            ("large.bin", content(150_003, 7)),
        ]
    }

    fn save_into(directory: PathBuf) -> impl FnMut(&Question) -> Option<Answer> {
        move |question| match question {
            Question::SaveLocation => Some(Answer::Save(Some(directory.clone()))),
            Question::Upload { .. } => Some(Answer::Upload(None)),
        }
    }

    #[test]
    fn a_zmodem_download_saves_every_file_and_shows_only_the_shell() {
        let directory = scratch("download");
        let mut link = Link::new(Peer::sending(&files()), save_into(directory.clone()));
        link.output(&Peer::sz_start());
        assert_eq!(link.questions, [Question::SaveLocation]);
        for (name, expected) in files() {
            let saved = std::fs::read(directory.join(name)).expect("the file was saved");
            assert_eq!(saved, expected, "{name}");
        }
        assert_eq!(link.terminal, b"sz *\r\n\r\nuser@host:~$ ");
        assert!(!link.driver.is_active());
        assert_eq!(
            link.states(),
            [
                TransferState::Completed { bytes: 12 },
                TransferState::Completed { bytes: 0 },
                TransferState::Completed { bytes: 150_003 },
            ]
        );
        assert!(link.list.transfers().iter().all(|task| {
            task.protocol() == TransferProtocol::Zmodem
                && task.direction() == TransferDirection::Download
        }));
        // No partial file is left beside them.
        let leftovers: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".shellune-part-")
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn a_zmodem_upload_sends_the_chosen_files() {
        let directory = scratch("upload");
        let mut paths = Vec::new();
        for (name, data) in files() {
            let path = directory.join(name);
            std::fs::write(&path, &data).unwrap();
            paths.push(path);
        }
        let (peer, first) = Peer::rz();
        let chosen = paths.clone();
        let mut link = Link::new(peer, move |question| match question {
            Question::Upload { directory: false } => Some(Answer::Upload(Some(chosen.clone()))),
            _ => None,
        });
        link.output(&first);
        assert_eq!(link.questions, [Question::Upload { directory: false }]);
        assert_eq!(link.peer.outcome, Some(Outcome::Completed { files: 3 }));
        let received: Vec<(Vec<String>, Vec<u8>)> = link.peer.received.values().cloned().collect();
        let expected: Vec<(Vec<String>, Vec<u8>)> = files()
            .into_iter()
            .map(|(name, data)| (vec![name.to_owned()], data))
            .collect();
        assert_eq!(received, expected);
        assert_eq!(link.terminal, PROMPT);
        assert!(link.states().iter().all(TransferState::is_success));
        assert_eq!(link.list.transfers().len(), 3);
    }

    #[test]
    fn an_existing_file_is_renamed_kept_or_replaced_as_the_list_says() {
        for choice in [
            OverwriteChoice::Rename,
            OverwriteChoice::KeepExisting,
            OverwriteChoice::Replace,
        ] {
            let directory = scratch("overwrite");
            std::fs::write(directory.join("notes.txt"), b"mine").unwrap();
            let offered = vec![("notes.txt", b"theirs".to_vec())];
            let mut link = Link::new(Peer::sending(&offered), save_into(directory.clone()));
            link.output(&Peer::sz_start());
            // Nothing is written while the list asks.
            assert_eq!(
                link.states(),
                [TransferState::AwaitingOverwrite { total: Some(6) }]
            );
            assert!(link.driver.is_active());
            link.decide(0, choice);
            let original = std::fs::read(directory.join("notes.txt")).unwrap();
            let renamed = std::fs::read(directory.join("notes (1).txt")).ok();
            match choice {
                OverwriteChoice::Rename => {
                    assert_eq!(original, b"mine");
                    assert_eq!(renamed.as_deref(), Some(&b"theirs"[..]));
                    assert_eq!(link.states(), [TransferState::Completed { bytes: 6 }]);
                }
                OverwriteChoice::KeepExisting => {
                    assert_eq!(original, b"mine");
                    assert!(renamed.is_none());
                    assert!(matches!(link.states()[0], TransferState::Cancelled { .. }));
                }
                OverwriteChoice::Replace => {
                    assert_eq!(original, b"theirs");
                    assert!(renamed.is_none());
                    assert_eq!(link.states(), [TransferState::Completed { bytes: 6 }]);
                }
            }
            assert!(!link.driver.is_active(), "{choice:?}");
            assert_eq!(link.terminal, b"sz *\r\n\r\nuser@host:~$ ", "{choice:?}");
        }
    }

    #[test]
    fn declining_the_save_location_cancels_the_remote_end_and_frees_the_terminal() {
        let mut link = Link::new(Peer::sending(&files()), |_| Some(Answer::Save(None)));
        link.output(&Peer::sz_start());
        assert!(
            link.peer
                .heard
                .windows(ZMODEM_CANCEL.len())
                .any(|window| window == ZMODEM_CANCEL),
            "the remote end heard the cancel"
        );
        // `sz` gives up with its own cancel sequence, which the pane swallows, and its
        // shell prints a prompt.
        link.quiet();
        assert!(!link.driver.is_active());
        assert!(link.list.transfers().is_empty());
        // No protocol byte reached the terminal.
        assert_eq!(link.terminal, b"sz *\r\n\r\nuser@host:~$ ");
    }

    #[test]
    fn declining_the_upload_dialog_cancels_the_remote_end() {
        let (peer, first) = Peer::rz();
        let mut link = Link::new(peer, |_| Some(Answer::Upload(None)));
        link.output(&first);
        link.quiet();
        assert!(!link.driver.is_active());
        assert!(matches!(
            link.peer.outcome,
            Some(Outcome::Failed(_) | Outcome::Cancelled)
        ));
        assert!(
            link.peer
                .heard
                .windows(ZMODEM_CANCEL.len())
                .any(|window| window == ZMODEM_CANCEL)
        );
    }

    #[test]
    fn a_session_that_ends_mid_transfer_fails_its_files_and_removes_the_partial_one() {
        let directory = scratch("lost");
        let offered = vec![("big.bin", content(80_000, 3))];
        let mut peer = Peer::sending(&offered);
        // The line goes dead half way through the file.
        peer.cut_after = Some(40_000);
        let mut link = Link::new(peer, save_into(directory.clone()));
        link.output(&Peer::sz_start());
        assert!(link.driver.is_active());
        assert!(matches!(
            link.states().as_slice(),
            [TransferState::Running { .. }]
        ));
        let ended = link.driver.session_ended(TransferFailure::ConnectionLost);
        assert!(ended.ended.is_some());
        link.read_list();
        assert!(!link.driver.is_active());
        assert!(matches!(
            link.states().as_slice(),
            [TransferState::Failed {
                failure: TransferFailure::ConnectionLost,
                ..
            }]
        ));
        let left: Vec<_> = std::fs::read_dir(&directory).unwrap().flatten().collect();
        assert!(left.is_empty(), "nothing is left behind: {left:?}");
    }

    #[test]
    fn a_broadcasting_pane_refuses_the_handshake() {
        let mut driver = InbandDriver::default();
        let step = driver.output(&Peer::sz_start(), true, Instant::now());
        assert!(step.refused);
        assert_eq!(step.question, None);
        assert_eq!(step.terminal, b"sz *\r\n");
        assert_eq!(step.writes.concat(), ZMODEM_CANCEL);
        // The remote `sz` lets go; the pane is a terminal again.
        let mut back = LRZSZ_CANIT.to_vec();
        back.extend_from_slice(PROMPT);
        let step = driver.output(&back, true, Instant::now());
        assert!(!driver.is_active());
        assert_eq!(step.terminal, PROMPT);
    }

    #[test]
    fn a_dropped_upload_types_trz_and_answers_its_handshake() {
        let directory = scratch("trz");
        let file = directory.join("a.txt");
        std::fs::write(&file, b"alpha").unwrap();
        let now = Instant::now();
        let mut driver = InbandDriver::default();
        assert_eq!(driver.start_trz(vec![file.clone()], now), Some("trz\r"));
        assert!(driver.is_engaged() && !driver.is_active());
        let step = driver.output(
            b"trz\r\n\x1b7\x07::TRZSZ:TRANSFER:R:1.1.6:0013253960000\r\n",
            false,
            now,
        );
        // No dialog: the dropped file answers, and the action line confirms it.
        assert_eq!(step.question, None);
        let written = String::from_utf8(step.writes.concat()).unwrap();
        assert!(written.starts_with("#ACT:"), "{written}");
        assert!(driver.is_active());
        assert_eq!(driver.file_count(), 1);
        // A folder makes it `trz -d`.
        let mut driver = InbandDriver::default();
        assert_eq!(driver.start_trz(vec![directory], now), Some("trz -d\r"));
    }

    #[test]
    fn trz_that_never_answers_is_reported_after_ten_seconds() {
        let now = Instant::now();
        let mut driver = InbandDriver::default();
        let _ = driver.start_trz(vec![PathBuf::from("a.txt")], now);
        assert!(!driver.tick(now + Duration::from_secs(9)).no_trzsz);
        assert!(driver.awaiting_trz());
        assert!(driver.tick(now + TRZ_HANDSHAKE_WAIT).no_trzsz);
        assert!(!driver.is_engaged());
    }

    #[test]
    fn output_that_only_looked_like_a_handshake_is_shown_after_a_moment() {
        let now = Instant::now();
        let mut driver = InbandDriver::default();
        let step = driver.output(b"look: **\x18", false, now);
        assert_eq!(step.terminal, b"look: ");
        assert!(driver.needs_ticks());
        assert!(
            driver
                .tick(now + Duration::from_millis(10))
                .terminal
                .is_empty()
        );
        assert_eq!(driver.tick(now + HOLD).terminal, b"**\x18");
        assert!(!driver.needs_ticks());
    }

    #[test]
    fn a_remote_path_that_could_leave_the_save_folder_is_refused() {
        let root = scratch("unsafe-paths");
        let save = root.join("save");
        // What the protocol crate's cleaning makes of them, and the raw names.
        assert_eq!(safe_target(&save, &["..:", ".\u{1}.", "evil.txt"]), None);
        assert_eq!(safe_target(&save, &["..", "..", "evil.txt"]), None);
        assert_eq!(safe_target(&save, &[".."]), None);
        assert_eq!(safe_target(&save, &[".", "a.txt"]), None);
        assert_eq!(safe_target(&save, &["", "a.txt"]), None);
        assert_eq!(safe_target(&save, &["..."]), None);
        assert_eq!(safe_target(&save, &[". ."]), None);
        assert_eq!(safe_target::<&str>(&save, &[]), None);
        // Absolute paths and separators inside one component.
        assert_eq!(safe_target(&save, &["/etc/passwd"]), None);
        assert_eq!(safe_target(&save, &["/"]), None);
        assert_eq!(safe_target(&save, &["dir\\..\\x"]), None);
        assert_eq!(safe_target(&save, &["\\\\server\\share"]), None);
        // Drive letters and alternate data streams.
        assert_eq!(safe_target(&save, &["C:"]), None);
        assert_eq!(safe_target(&save, &["C:\\Windows"]), None);
        assert_eq!(safe_target(&save, &["c:evil.txt"]), None);
        assert_eq!(safe_target(&save, &["a.txt:stream"]), None);
        // Control characters.
        assert_eq!(safe_target(&save, &["a\u{0}b"]), None);
        assert_eq!(safe_target(&save, &["line\nbreak"]), None);
        // Windows device names, in any case and with any extension.
        for name in [
            "CON",
            "con",
            "Prn",
            "aux.txt",
            "NUL.tar.gz",
            "nul ",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.txt",
            "CONIN$",
            "conout$.x",
        ] {
            assert_eq!(safe_target(&save, &["ok", name]), None, "{name}");
        }
        // Names that only look like them are ordinary.
        for name in ["CONSOLE", "com10", "lpt", "auxiliary.txt", "nul-device"] {
            assert_eq!(safe_target(&save, &[name]), Some(save.join(name)), "{name}");
        }
        // Ordinary nested directories are kept as they are.
        assert_eq!(
            safe_target(&save, &["project", "src", "main.rs"]),
            Some(save.join("project").join("src").join("main.rs"))
        );
        assert_eq!(
            safe_target(&save, &["..hidden", "a..b", ".config"]),
            Some(save.join("..hidden").join("a..b").join(".config"))
        );
    }

    #[test]
    fn a_received_file_named_to_climb_out_fails_and_the_rest_still_arrive() {
        let root = scratch("climb");
        let save = root.join("save");
        std::fs::create_dir_all(&save).unwrap();
        // The protocol crate cleans the first two down to `..` and so skips them
        // itself, as it skips a bare `..`: they never reach the window as a file.
        // The device name passes the crate and is refused here.
        let offered = vec![
            ("..:", b"one".to_vec()),
            (".\u{1}.", b"two".to_vec()),
            ("evil.txt", b"fine".to_vec()),
            ("NUL.txt", b"device".to_vec()),
        ];
        let mut link = Link::new(Peer::sending(&offered), save_into(save.clone()));
        link.output(&Peer::sz_start());
        assert!(!link.driver.is_active());
        // Only the ordinary file was saved, and nothing landed beside the save folder.
        assert_eq!(std::fs::read(save.join("evil.txt")).unwrap(), b"fine");
        let saved: Vec<_> = std::fs::read_dir(&save)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(saved, ["evil.txt"]);
        let beside: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(beside, ["save"]);
        // The refused file is a failed row that says why; the remote end skipped it
        // and the two the crate skipped.
        let refused = TransferFailure::Refused {
            reason: copy::UNSAFE_REMOTE_PATH.to_owned(),
        };
        let states = link.states();
        assert_eq!(states.len(), 2);
        assert_eq!(states[0], TransferState::Completed { bytes: 4 });
        assert_eq!(states[1].failure(), Some(&refused));
        assert_eq!(link.peer.outcome, Some(Outcome::Completed { files: 1 }));
        assert_eq!(link.terminal, b"sz *\r\n\r\nuser@host:~$ ");
        for locale in copy::Locale::ALL {
            let reason = copy::transfer_failure_reason(&refused, locale);
            assert_eq!(reason, copy::inband_for(locale).unsafe_path);
        }
    }

    #[test]
    fn a_chosen_directory_is_offered_whole_and_in_order() {
        let root = scratch("walk");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("b.txt"), b"bb").unwrap();
        std::fs::write(project.join("src").join("main.rs"), b"fn main() {}").unwrap();
        let entries = outgoing(std::slice::from_ref(&project), true);
        let paths: Vec<(Vec<String>, bool)> = entries
            .iter()
            .map(|(file, _)| (file.path.clone(), file.is_dir))
            .collect();
        let path = |parts: &[&str]| parts.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                (path(&["project"]), true),
                (path(&["project", "b.txt"]), false),
                (path(&["project", "src"]), true),
                (path(&["project", "src", "main.rs"]), false),
            ]
        );
        // Without `-d` the folder is one entry the protocol skips.
        assert_eq!(outgoing(&[project], false).len(), 1);
    }
}
