//! Transfers of one window: what was asked for, how far it is and what it became (R10, R17).
//!
//! The rules that decide what a transfer may claim live in shellune-core
//! ([`shellune_core::TransferQueue`]); the worker that moves bytes lives in
//! shellune-ssh. This module is the wiring between them and the window: it owns the
//! queue, the link to each session's connection and the questions the user still has to
//! answer.
//!
//! Three things follow from that split:
//!
//! * an event is applied only when its [`shellune_core::TransferId`] is in the queue, so
//!   a message from a closed session or from an attempt that already ended cannot change
//!   what the list says;
//! * a session that closes cancels exactly its own tasks and nothing else, because the
//!   queue answers which tasks a session owns;
//! * a retry starts a new task from the same two paths. It carries a checkpoint only
//!   when the failed task recorded one; the worker still has to re-check the bytes,
//!   and a restart never carries the checkpoint. The failed task stays readable.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use shellune_core::{
    OverwriteChoice, SessionId, Transfer, TransferDirection, TransferEvent, TransferFailure,
    TransferId, TransferProtocol, TransferQueue, TransferUpdate, join_path,
};
use shellune_ssh::{TransferCommand, TransferLink, TransferRequest};

/// Where a transfer view sends its commands and reads the events.
///
/// The real implementation is the session's connection ([TransferLink]); a test supplies
/// its own, which is what makes the view's behaviour observable without a server.
pub trait TransferChannel {
    /// Sends a command, returning whether it left this process.
    fn send(&mut self, command: TransferCommand) -> bool;
    /// Every event that arrived since the last call.
    fn drain(&mut self) -> Vec<TransferEvent>;
    /// Whether a later settlement can still arrive.
    ///
    /// A scripted channel stays open: the test decides when the worker's report is
    /// pushed. A live connection reports false once the worker's sender is gone.
    fn events_open(&self) -> bool {
        true
    }
    /// Tasks the other end created and the list should show from now on.
    ///
    /// A connection's worker only runs tasks the window started, so it has none. A
    /// pane's in-band transfer (R8) is started by the remote program instead: the
    /// pane creates a task per file it sees and hands it over here.
    fn adopt(&mut self) -> Vec<Transfer> {
        Vec::new()
    }
}

impl TransferChannel for TransferLink {
    fn send(&mut self, command: TransferCommand) -> bool {
        TransferLink::send(self, command)
    }

    fn drain(&mut self) -> Vec<TransferEvent> {
        TransferLink::drain(self)
    }

    fn events_open(&self) -> bool {
        TransferLink::events_open(self)
    }
}

/// Why a transfer was not started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferProblem {
    /// The local path names no file: it is empty or ends at a directory separator.
    SourceNamesNoFile,
    /// No directory is open, so there is nowhere for the file to go.
    DirectoryUnknown,
    /// The connection cannot take the command, so no task was created.
    CommandRefused,
    /// The source is a directory and copying it as a whole was not chosen.
    ///
    /// A directory is never expanded into a tree behind the user's back: the choice is
    /// explicit, and a task without it would copy nothing meaningful.
    DirectoryNeedsRecursion,
}

/// Why a download or upload could not be offered at all.
///
/// It is separate from [`TransferProblem`] because a path this window can refuse on its
/// own never becomes a task: a transfer that was never started has no failure to show in
/// the list, only a reason beside the field the user typed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathProblem {
    /// The path is empty.
    Empty,
    /// The path names no file, only a directory or nothing at all.
    NoName,
    /// The path names a directory and copying it whole was not chosen.
    NeedsRecursion,
}

/// How fast one task moved, measured from the bytes it reported.
///
/// The queue knows the bytes; only the window knows when it read them. Keeping the two
/// apart is what lets the list say "1.2 MB/s" and "0:12 left" without the core inventing
/// a clock: a speed exists only after two real samples of a running task, and every
/// sample is a number the worker sent.
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// When the last sample was taken.
    at: Instant,
    /// The bytes reported at that sample.
    bytes: u64,
    /// Bytes per second, smoothed across samples. Zero until two samples exist.
    rate: f64,
}

/// How long two samples have to be apart before they are a measurement.
///
/// A shorter gap turns the rounding of two neighbouring progress reports into a wild
/// speed; a longer one makes the number lag behind the bytes on screen.
const PACE_SAMPLE: Duration = Duration::from_millis(400);

/// The speed a task has to be moving at before an estimate is worth printing.
///
/// A rate of a few bytes per second is a stall, not a speed: dividing the remaining
/// bytes by it would promise hours, which is a number no one can act on.
const PACE_FLOOR: f64 = 1024.0;

/// Aggregate transfer status across all sessions for the topbar status pill (R9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferSummary {
    /// Currently running or queued transfers.
    pub running: usize,
    /// Paused resumable transfers.
    pub paused: usize,
    /// Transfers awaiting an overwrite decision.
    pub awaiting_overwrite: usize,
    /// Failed transfers currently in the queue.
    pub failed: usize,
    /// Sum of transferred bytes across running/paused tasks with known totals.
    pub transferred_bytes: u64,
    /// Sum of total bytes across running/paused tasks with known totals.
    pub total_bytes: u64,
    /// Whether at least one active task has a known total byte size.
    pub has_total: bool,
}

impl TransferSummary {
    /// Whether the topbar transfer pill should be shown.
    #[must_use]
    pub const fn visible(self) -> bool {
        self.running > 0 || self.paused > 0 || self.awaiting_overwrite > 0 || self.failed > 0
    }

    /// Merges another window's transfer summary into this process-wide summary (R5).
    pub fn merge(&mut self, other: Self) {
        self.running = self.running.saturating_add(other.running);
        self.paused = self.paused.saturating_add(other.paused);
        self.awaiting_overwrite = self
            .awaiting_overwrite
            .saturating_add(other.awaiting_overwrite);
        self.failed = self.failed.saturating_add(other.failed);
        if other.has_total {
            self.transferred_bytes = self
                .transferred_bytes
                .saturating_add(other.transferred_bytes);
            self.total_bytes = self.total_bytes.saturating_add(other.total_bytes);
            self.has_total = true;
        }
    }

    /// Aggregate completion percentage (`0..=100`) when totals are known.
    #[must_use]
    pub fn percent(self) -> Option<u64> {
        if !self.has_total || self.total_bytes == 0 {
            return None;
        }
        Some(
            self.transferred_bytes
                .saturating_mul(100)
                .checked_div(self.total_bytes)
                .unwrap_or(0)
                .min(100),
        )
    }
}

/// Live transfer channel and tasks detached from one window for cross-window tab transfer (R5).
pub(crate) struct DetachedSessionTransfers {
    channel: Option<Box<dyn TransferChannel>>,
    inband: Option<Box<dyn TransferChannel>>,
    settling: Option<Box<dyn TransferChannel>>,
    pending_settlement: Option<Vec<TransferId>>,
    decisions: Option<HashMap<TransferId, ConflictDecision>>,
    tasks: Vec<(Transfer, Option<Pace>)>,
}

#[derive(Clone, Copy)]
enum ConflictDecision {
    OnConflict(OverwriteChoice),
    Sent(OverwriteChoice),
}

/// The transfers of every session this window can move files on.
#[derive(Default)]
pub struct TransferViews {
    channels: HashMap<SessionId, Box<dyn TransferChannel>>,
    /// The in-band (ZMODEM, trzsz) transfers of each terminal pane (R8). They are kept
    /// apart from `channels`: a pane's terminal stream is not a file connection, so it
    /// does not make a session able to start transfers of its own.
    inband: HashMap<SessionId, Box<dyn TransferChannel>>,
    /// Connections that have ended but whose workers may still report a settlement.
    settling: HashMap<SessionId, Box<dyn TransferChannel>>,
    /// Tasks whose worker has not yet reported the flush it was in the middle of.
    pending_settlement: HashMap<SessionId, Vec<TransferId>>,
    /// The speed each running task was last seen moving at.
    paces: HashMap<TransferId, Pace>,
    /// A batch choice only covers tasks already queued when it was made. Remembering
    /// dispatched choices prevents a second click while the worker is replying.
    decisions: HashMap<SessionId, HashMap<TransferId, ConflictDecision>>,
    /// Whether the capture fixture fixed the pace and no frame may resample it.
    frozen: bool,
    queue: TransferQueue,
}

impl TransferViews {
    /// No transfers and no connection that could run one.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that a session's connection can move files.
    pub fn attach(&mut self, session: SessionId, channel: Box<dyn TransferChannel>) {
        self.channels.insert(session, channel);
    }

    /// Records the in-band transfers of a session's terminal pane (R8).
    pub fn attach_inband(&mut self, session: SessionId, channel: Box<dyn TransferChannel>) {
        self.inband.insert(session, channel);
    }

    /// Whether a task moves its bytes inside a terminal stream (R8).
    #[must_use]
    pub fn is_inband(&self, id: TransferId) -> bool {
        self.queue
            .get(id)
            .is_some_and(|task| task.protocol().is_inband())
    }

    /// Whether a failed task can be started again from here: only a task of a
    /// connection that can still transfer, and never an in-band one, which only the
    /// remote program can start (R8).
    #[must_use]
    pub fn can_retry(&self, task: &Transfer) -> bool {
        !task.protocol().is_inband() && self.can_transfer(task.session())
    }

    /// Detaches one session's live transfer channel and tasks without cancelling them,
    /// for cross-window tab transfer (R5).
    pub(crate) fn take_session(&mut self, session: SessionId) -> Option<DetachedSessionTransfers> {
        let channel = self.channels.remove(&session);
        let inband = self.inband.remove(&session);
        let settling = self.settling.remove(&session);
        let pending_settlement = self.pending_settlement.remove(&session);
        let decisions = self.decisions.remove(&session);
        let tasks_raw: Vec<Transfer> = self.queue.for_session(session).cloned().collect();
        let mut tasks = Vec::with_capacity(tasks_raw.len());
        for task in tasks_raw {
            let id = task.id();
            self.queue.remove(id);
            let pace = self.paces.remove(&id);
            tasks.push((task, pace));
        }
        if channel.is_none()
            && inband.is_none()
            && settling.is_none()
            && pending_settlement.is_none()
            && decisions.is_none()
            && tasks.is_empty()
        {
            return None;
        }
        Some(DetachedSessionTransfers {
            channel,
            inband,
            settling,
            pending_settlement,
            decisions,
            tasks,
        })
    }

    /// Re-attaches a session's live transfer channel and tasks transferred from another window (R5).
    pub(crate) fn insert_session(
        &mut self,
        session: SessionId,
        detached: DetachedSessionTransfers,
    ) {
        if let Some(channel) = detached.channel {
            self.channels.insert(session, channel);
        }
        if let Some(channel) = detached.inband {
            self.inband.insert(session, channel);
        }
        if let Some(settling) = detached.settling {
            self.settling.insert(session, settling);
        }
        if let Some(pending) = detached.pending_settlement {
            self.pending_settlement.insert(session, pending);
        }
        if let Some(choice) = detached.decisions {
            self.decisions.insert(session, choice);
        }
        for (task, pace) in detached.tasks {
            let id = self.queue.add(task);
            if let Some(pace) = pace {
                self.paces.insert(id, pace);
            }
        }
    }

    /// Whether this session can move files at all.
    #[must_use]
    pub fn can_transfer(&self, session: SessionId) -> bool {
        self.channels
            .get(&session)
            .is_some_and(|link| link.events_open())
    }

    /// Every task, oldest first, for the transfers page.
    #[must_use]
    pub fn transfers(&self) -> &[Transfer] {
        self.queue.transfers()
    }

    /// Tasks of one session, oldest first, for that session's own list.
    pub fn for_session(&self, session: SessionId) -> impl Iterator<Item = &Transfer> {
        self.queue.for_session(session)
    }

    /// One task, by identifier.
    #[must_use]
    pub fn get(&self, id: TransferId) -> Option<&Transfer> {
        self.queue.get(id)
    }

    /// How many tasks of one session are still running or waiting for an answer.
    #[must_use]
    pub fn active_count(&self, session: SessionId) -> usize {
        self.queue.active_count(session)
    }

    /// The speed one running task was last measured at, in bytes per second.
    ///
    /// None before there are two samples, and for a task that is not moving bytes: a
    /// queued task has not been measured at all, and a finished one has no speed left.
    #[must_use]
    pub fn rate(&self, id: TransferId) -> Option<f64> {
        let pace = self.paces.get(&id)?;
        (pace.rate >= PACE_FLOOR).then_some(pace.rate)
    }

    /// How long the bytes still missing take at the measured speed.
    ///
    /// None when either half of the estimate is unknown: a task whose size the worker
    /// has not reported has no remainder, and one with no measured speed has no forecast.
    /// Nothing here is a guess from a partial file or from the size of one file in a tree.
    #[must_use]
    pub fn remaining(&self, id: TransferId) -> Option<Duration> {
        let rate = self.rate(id)?;
        let task = self.queue.get(id)?;
        let total = task.state().total()?;
        let done = task.state().transferred()?;
        let left = total.saturating_sub(done) as f64;
        Some(Duration::from_secs_f64((left / rate).max(0.0)))
    }

    /// Tasks whose target exists and that wait for the user's decision.
    #[cfg(test)]
    #[must_use]
    pub fn awaiting_overwrite(&self) -> Vec<&Transfer> {
        self.queue.awaiting_overwrite()
    }

    /// Whether any task is still able to change, which is when polling is worth a timer.
    #[must_use]
    pub fn any_active(&self) -> bool {
        !self.queue.active().is_empty()
    }

    /// Whether a closed session can still report the prefix it flushed.
    ///
    /// The list already shows the task as stopped. Polling continues only so the
    /// worker's settlement can replace a stale checkpoint with the offset it actually
    /// wrote.
    #[must_use]
    pub fn awaiting_settlement(&self) -> bool {
        !self.settling.is_empty()
    }

    /// Whether anything at all is in the list, which is when the page has content.
    #[cfg(test)]
    #[must_use]
    pub fn any(&self) -> bool {
        !self.queue.transfers().is_empty()
    }

    /// Whether any task in the queue has reached a finished state.
    #[must_use]
    pub fn has_finished(&self) -> bool {
        self.queue
            .transfers()
            .iter()
            .any(|task| task.state().is_finished())
    }

    /// Whether any task of one session has reached a finished state.
    #[must_use]
    pub fn has_finished_for_session(&self, session: SessionId) -> bool {
        self.queue
            .for_session(session)
            .any(|task| task.state().is_finished())
    }

    /// Removes every finished task across all sessions and drops their stale pace samples.
    pub fn clear_finished(&mut self) -> usize {
        let removed = self.queue.clear_finished();
        if removed > 0 {
            self.paces.retain(|id, _| self.queue.contains(*id));
        }
        removed
    }

    /// Removes one finished task and its pace samples; a live task is kept.
    pub fn remove_finished(&mut self, id: TransferId) -> bool {
        let removed = self.queue.remove_finished(id);
        if removed {
            self.paces.remove(&id);
        }
        removed
    }

    /// Removes every finished task of one session and drops their stale pace samples.
    pub fn clear_finished_for_session(&mut self, session: SessionId) -> usize {
        let removed = self.queue.clear_finished_for_session(session);
        if removed > 0 {
            self.paces.retain(|id, _| self.queue.contains(*id));
        }
        removed
    }

    /// Starts an upload of one local file into a remote directory over SFTP.
    ///
    /// The remote name is the local file's own name, exactly as it is: a file called
    /// `报告 终稿.txt` arrives under that name, and the directory string is used as the
    /// user typed it. The window always picks a protocol explicitly
    /// ([`Self::upload_over`]); this is the shorthand the module's own tests use.
    ///
    /// # Errors
    ///
    /// Returns [`TransferProblem`] when there is no file name, no directory or no
    /// connection; in each case no task exists afterwards.
    #[cfg(test)]
    pub fn upload(
        &mut self,
        session: SessionId,
        local: &str,
        directory: Option<&str>,
    ) -> Result<TransferId, TransferProblem> {
        self.upload_over(session, local, directory, TransferProtocol::Sftp, false)
    }

    /// Starts an upload over one chosen protocol, and as a tree when that was chosen.
    ///
    /// The protocol is the task's own: it never falls back to the other one, and a
    /// directory is copied only when `recursive` says the user asked for it.
    ///
    /// # Errors
    ///
    /// Returns [`TransferProblem`] when there is no file name, no directory, no
    /// connection, or when the source is a directory that would not be copied whole.
    pub fn upload_over(
        &mut self,
        session: SessionId,
        local: &str,
        directory: Option<&str>,
        protocol: TransferProtocol,
        recursive: bool,
    ) -> Result<TransferId, TransferProblem> {
        let name = file_name(local).ok_or(TransferProblem::SourceNamesNoFile)?;
        let directory = directory
            .filter(|path| !path.trim().is_empty())
            .ok_or(TransferProblem::DirectoryUnknown)?;
        if !recursive && is_directory(Path::new(local.trim())) {
            return Err(TransferProblem::DirectoryNeedsRecursion);
        }
        let target = join_path(directory, name);
        let task = Transfer::queued_over(
            session,
            protocol,
            TransferDirection::Upload,
            local.to_owned(),
            target,
        )
        .with_recursive(recursive);
        self.start(session, task)
    }

    /// Starts a download of one remote file into a local directory over SFTP.
    ///
    /// [`Self::download_over`] is the same task with a protocol the caller chose.
    ///
    /// # Errors
    ///
    /// Returns [`TransferProblem`] when either path names no file, when no local
    /// directory was given, or when the connection cannot take the command.
    #[cfg(test)]
    pub fn download(
        &mut self,
        session: SessionId,
        remote: &str,
        local_directory: &str,
    ) -> Result<TransferId, TransferProblem> {
        self.download_over(
            session,
            remote,
            local_directory,
            TransferProtocol::Sftp,
            false,
        )
    }

    /// Starts a download over one chosen protocol, and of a whole tree when chosen.
    ///
    /// Unlike an upload, whether the remote path is a directory is not known here: the
    /// worker asks the server, and refuses a directory when recursion was not chosen.
    ///
    /// # Errors
    ///
    /// Returns [`TransferProblem`] for the same reasons [`Self::download`] does.
    pub fn download_over(
        &mut self,
        session: SessionId,
        remote: &str,
        local_directory: &str,
        protocol: TransferProtocol,
        recursive: bool,
    ) -> Result<TransferId, TransferProblem> {
        let name = file_name(remote).ok_or(TransferProblem::SourceNamesNoFile)?;
        if local_directory.trim().is_empty() {
            return Err(TransferProblem::DirectoryUnknown);
        }
        let target = local_path(Path::new(local_directory.trim()), name)
            .to_string_lossy()
            .into_owned();
        let task = Transfer::queued_over(
            session,
            protocol,
            TransferDirection::Download,
            remote.to_owned(),
            target,
        )
        .with_recursive(recursive);
        self.start(session, task)
    }

    /// Creates the task and hands it to the session's connection.
    fn start(
        &mut self,
        session: SessionId,
        transfer: Transfer,
    ) -> Result<TransferId, TransferProblem> {
        if !self.can_transfer(session) {
            return Err(TransferProblem::CommandRefused);
        }
        let id = self.queue.add(transfer.clone());
        if self.dispatch(
            session,
            TransferCommand::Start(TransferRequest::for_transfer(&transfer)),
        ) {
            Ok(id)
        } else {
            // A task whose command never left this process must not sit in the list as
            // if a server had been asked: it is reported as what it is.
            let _ = self.queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Failed {
                    failure: TransferFailure::ConnectionLost,
                    residue: None,
                    resume: None,
                },
            });
            Err(TransferProblem::CommandRefused)
        }
    }

    pub fn pending_decision(&self, task: &Transfer) -> Option<OverwriteChoice> {
        match self.decisions.get(&task.session())?.get(&task.id())? {
            ConflictDecision::Sent(choice) => Some(*choice),
            ConflictDecision::OnConflict(_) => None,
        }
    }

    /// A decision remains pending until the worker confirms a transition.
    pub fn decide(&mut self, id: TransferId, choice: OverwriteChoice) -> bool {
        let Some(task) = self.queue.get(id) else {
            return false;
        };
        if !task.state().is_awaiting_overwrite() || self.pending_decision(task).is_some() {
            return false;
        }
        let session = task.session();
        if !self.dispatch(
            session,
            TransferCommand::Decide {
                transfer: id,
                choice,
            },
        ) {
            return false;
        }
        self.decisions
            .entry(session)
            .or_default()
            .insert(id, ConflictDecision::Sent(choice));
        true
    }

    /// Limit the choice to the tasks that are waiting or could still report a conflict.
    pub fn decide_all(&mut self, session: SessionId, choice: OverwriteChoice) -> usize {
        let waiting: Vec<_> = self
            .queue
            .for_session(session)
            .filter(|task| task.state().is_awaiting_overwrite())
            .map(Transfer::id)
            .collect();
        let decided = waiting
            .into_iter()
            .filter(|id| self.decide(*id, choice))
            .count();
        if decided > 0 {
            let decisions = self.decisions.entry(session).or_default();
            for task in self.queue.for_session(session) {
                if matches!(task.state(), shellune_core::TransferState::Queued) {
                    decisions.insert(task.id(), ConflictDecision::OnConflict(choice));
                }
            }
        }
        decided
    }

    /// Stops one task, leaving its target untouched.
    ///
    /// The state is cancelled here so the list cannot keep showing a running transfer
    /// whose worker was told to stop. The worker's own cancellation event then reports a
    /// partial file, when it found one it could not remove.
    pub fn cancel(&mut self, id: TransferId) -> bool {
        let Some(task) = self.queue.get(id) else {
            return false;
        };
        let session = task.session();
        if !self.queue.cancel(id) {
            return false;
        }
        if let Some(decisions) = self.decisions.get_mut(&session) {
            decisions.remove(&id);
        }
        self.dispatch(session, TransferCommand::Cancel { transfer: id });
        true
    }

    /// Stops every active task of one session and forgets any remembered overwrite policy.
    pub fn cancel_all_for_session(&mut self, session: SessionId) -> usize {
        self.decisions.remove(&session);
        let active: Vec<TransferId> = self
            .queue
            .for_session(session)
            .filter(|task| task.is_active())
            .map(Transfer::id)
            .collect();
        let mut cancelled = 0;
        for id in active {
            if self.cancel(id) {
                cancelled += 1;
            }
        }
        cancelled
    }

    /// How many tasks of one session ended in a failed state.
    #[must_use]
    pub fn failed_count_for_session(&self, session: SessionId) -> usize {
        self.queue
            .for_session(session)
            .filter(|task| !task.protocol().is_inband())
            .filter(|task| matches!(task.state(), shellune_core::TransferState::Failed { .. }))
            .count()
    }

    /// Aggregate status summary across all sessions for the topbar pill (R9).
    #[must_use]
    pub fn summary(&self) -> TransferSummary {
        let mut out = TransferSummary::default();
        for task in self.queue.transfers() {
            match task.state() {
                shellune_core::TransferState::Queued => out.running += 1,
                shellune_core::TransferState::Running { transferred, total } => {
                    out.running += 1;
                    if let Some(total) = total {
                        out.has_total = true;
                        out.transferred_bytes = out.transferred_bytes.saturating_add(*transferred);
                        out.total_bytes = out.total_bytes.saturating_add(*total);
                    }
                }
                shellune_core::TransferState::Paused {
                    transferred, total, ..
                } => {
                    out.paused += 1;
                    if let Some(total) = total {
                        out.has_total = true;
                        out.transferred_bytes = out.transferred_bytes.saturating_add(*transferred);
                        out.total_bytes = out.total_bytes.saturating_add(*total);
                    }
                }
                shellune_core::TransferState::AwaitingOverwrite { .. } => {
                    out.awaiting_overwrite += 1;
                }
                shellune_core::TransferState::Failed { .. } => {
                    out.failed += 1;
                }
                shellune_core::TransferState::Completed { .. }
                | shellune_core::TransferState::Cancelled { .. } => {}
            }
        }
        out
    }

    /// Pauses an active resumable SFTP transfer, sending [`TransferCommand::Pause`] (R9).
    pub fn pause(&mut self, id: TransferId) -> bool {
        let Some(task) = self.queue.get(id) else {
            return false;
        };
        if !task.protocol().resumes()
            || !matches!(
                task.state(),
                shellune_core::TransferState::Running { .. } | shellune_core::TransferState::Queued
            )
            || !self.dispatch(task.session(), TransferCommand::Pause { transfer: id })
        {
            return false;
        }
        self.paces.remove(&id);
        self.queue.pause(id)
    }

    /// Resume only after the connection accepts the command.
    pub fn resume_paused(&mut self, id: TransferId) -> bool {
        let Some(task) = self.queue.get(id) else {
            return false;
        };
        if !matches!(task.state(), shellune_core::TransferState::Paused { .. })
            || !self.can_transfer(task.session())
            || !self.dispatch(task.session(), TransferCommand::Resume { transfer: id })
        {
            return false;
        }
        self.queue.resume(id)
    }

    /// Starts a new attempt for every failed task of one session.
    ///
    /// Tasks whose previous failure was a resume refusal are restarted from byte zero so
    /// a batch retry does not immediately hit the same refusal again.
    pub fn retry_failed_for_session(&mut self, session: SessionId) -> usize {
        let failed: Vec<(TransferId, bool)> = self
            .queue
            .for_session(session)
            .filter(|task| !task.protocol().is_inband())
            .filter_map(|task| match task.state() {
                shellune_core::TransferState::Failed { failure, .. } => Some((
                    task.id(),
                    matches!(failure, TransferFailure::ResumeRefused { .. }),
                )),
                _ => None,
            })
            .collect();
        let mut launched = 0;
        for (id, restart) in failed {
            let started = if restart {
                self.restart(id)
            } else {
                self.retry(id)
            };
            if started.is_some() {
                launched += 1;
            }
        }
        launched
    }

    /// Starts a new task for the same two paths.
    ///
    /// When the failed task has a checkpoint, the new task carries it and stays queued:
    /// the worker re-checks the partial file before any byte is written, and the old
    /// offset is not progress. Without a checkpoint this is a transfer from the first
    /// byte. The task that failed keeps its own report.
    pub fn retry(&mut self, id: TransferId) -> Option<TransferId> {
        if self.is_inband(id) {
            return None;
        }
        self.launch(self.queue.retry(id)?)
    }

    /// Starts a new task from the first byte, dropping any checkpoint.
    ///
    /// This is the confirmed re-transfer. The failed task stays in the list.
    pub fn restart(&mut self, id: TransferId) -> Option<TransferId> {
        if self.is_inband(id) {
            return None;
        }
        self.launch(self.queue.restart(id)?)
    }

    fn launch(&mut self, transfer: Transfer) -> Option<TransferId> {
        self.start(transfer.session(), transfer).ok()
    }

    /// Applies every event that arrived, returning whether anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        let mut live = Vec::new();
        for channel in self.channels.values_mut() {
            live.extend(channel.drain());
        }
        // A pane hands over the tasks of the files it saw before their updates, so
        // the first update of a file finds its row (R8).
        for channel in self.inband.values_mut() {
            for task in channel.adopt() {
                if !self.queue.contains(task.id()) {
                    self.queue.add(task);
                    changed = true;
                }
            }
            live.extend(channel.drain());
        }
        let sessions: Vec<SessionId> = self.settling.keys().copied().collect();
        let mut settled = Vec::new();
        let mut disconnected = Vec::new();
        for session in sessions {
            let Some(channel) = self.settling.get_mut(&session) else {
                continue;
            };
            let events = channel.drain();
            let open = channel.events_open();
            settled.push((session, events));
            if !open {
                disconnected.push(session);
            }
        }
        for event in live {
            let awaiting = matches!(event.update, TransferUpdate::TargetExists { .. });
            if self.queue.apply(&event).is_some() {
                changed = true;
                if !self.decisions.is_empty()
                    && let Some(task) = self.queue.get(event.transfer)
                    && let Some(decisions) = self.decisions.get_mut(&task.session())
                {
                    if !task.is_active()
                        || matches!(task.state(), shellune_core::TransferState::Running { .. })
                    {
                        decisions.remove(&event.transfer);
                    } else if awaiting
                        && let Some(ConflictDecision::OnConflict(choice)) =
                            decisions.get(&event.transfer).copied()
                    {
                        decisions.remove(&event.transfer);
                        self.decide(event.transfer, choice);
                    }
                }
            }
        }
        for (session, events) in settled {
            for event in events {
                // The worker is done with this task even when the settlement only
                // confirms the checkpoint the window already had.
                self.observe_settlement(session, &event);
                if self.queue.apply(&event).is_some() {
                    changed = true;
                }
            }
        }
        for session in disconnected {
            self.settling.remove(&session);
            self.pending_settlement.remove(&session);
        }
        let finished: Vec<SessionId> = self
            .pending_settlement
            .iter()
            .filter(|(_, ids)| ids.is_empty())
            .map(|(session, _)| *session)
            .collect();
        for session in finished {
            self.pending_settlement.remove(&session);
            self.settling.remove(&session);
        }
        self.decisions.retain(|_, decisions| !decisions.is_empty());
        self.sample(Instant::now());
        changed
    }

    /// Measures the speed of every running task from the bytes it has reported.
    ///
    /// Reading the clock here, on the frame that applied the bytes, is what makes the
    /// number a measurement: two samples of the same task are divided by the time between
    /// them. A task that reported no new bytes in the gap measures zero, so a stalled
    /// transfer loses its speed instead of keeping the last one it had - and with it the
    /// estimate built on it.
    fn sample(&mut self, now: Instant) {
        if self.frozen {
            return;
        }
        let running: Vec<(TransferId, u64)> = self
            .queue
            .transfers()
            .iter()
            .filter_map(|task| match task.state() {
                shellune_core::TransferState::Running { transferred, .. } => {
                    Some((task.id(), *transferred))
                }
                _ => None,
            })
            .collect();
        self.paces
            .retain(|id, _| running.iter().any(|(other, _)| other == id));
        for (id, bytes) in running {
            match self.paces.get_mut(&id) {
                Some(pace) => {
                    let elapsed = now.saturating_duration_since(pace.at);
                    if elapsed < PACE_SAMPLE {
                        continue;
                    }
                    let seconds = elapsed.as_secs_f64();
                    let moved = bytes.saturating_sub(pace.bytes) as f64;
                    // No byte in the whole gap is a stall, not a slow transfer: keeping
                    // the last speed would keep an estimate that is no longer true.
                    pace.rate = if moved == 0.0 {
                        0.0
                    } else if pace.rate > 0.0 {
                        // The first measured rate is taken as it is; later ones are
                        // averaged, so one fast or slow report does not become the speed.
                        pace.rate * 0.5 + (moved / seconds) * 0.5
                    } else {
                        moved / seconds
                    };
                    pace.at = now;
                    pace.bytes = bytes;
                }
                None => {
                    self.paces.insert(
                        id,
                        Pace {
                            at: now,
                            bytes,
                            rate: 0.0,
                        },
                    );
                }
            }
        }
    }

    /// Puts one task in the list in a state a capture can photograph.
    ///
    /// No connection is asked and no byte is written: the task, its progress and its
    /// failure are applied to the queue exactly as a worker's events would be, so the row
    /// a shot shows is the row this build draws from real state (R2).
    #[cfg(feature = "ui-capture")]
    pub fn seed_for_capture(
        &mut self,
        task: Transfer,
        moved: u64,
        total: Option<u64>,
        failed: Option<TransferFailure>,
        residue: Option<String>,
        resume: Option<shellune_core::ResumeHint>,
    ) -> TransferId {
        let id = self.queue.add(task);
        let _ = self.queue.apply(&TransferEvent::started(id));
        let _ = self.queue.apply(&TransferEvent::progress(id, moved, total));
        if let Some(failure) = failed {
            let _ = self.queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Failed {
                    failure,
                    residue,
                    resume,
                },
            });
        }
        id
    }

    /// Puts one task in the list with two real progress reports, so a capture shows the
    /// speed and the time left the window measures rather than a made-up number.
    ///
    /// The two reports are divided by the same sampler the window uses, at the interval
    /// the measurement needs; the row a shot draws is therefore the row this build would
    /// draw from a worker that kept reporting (R2, R6).
    #[cfg(feature = "ui-capture")]
    pub fn seed_history_for_capture(&mut self, session: SessionId, conflict: bool) {
        for i in 0..24 {
            let task = Transfer::queued(
                session,
                TransferDirection::Download,
                format!("/var/log/nginx/access-2026-11-{:02}.log.gz", i + 1),
                format!("/Users/demo/Downloads/access-2026-11-{:02}.log.gz", i + 1),
            );
            let id = self.queue.add(task);
            self.queue
                .apply(&TransferEvent::started(id))
                .expect("start fixture");
            self.queue
                .apply(&TransferEvent {
                    transfer: id,
                    update: TransferUpdate::Completed { bytes: 4_218_227 },
                })
                .expect("finish fixture");
        }
        if conflict {
            let id = self.queue.add(Transfer::queued(
                session,
                TransferDirection::Upload,
                "/Users/demo/Downloads/deployment.production.toml",
                "/home/deploy/项目 发布/2026-11 版本/config/deployment.production.toml",
            ));
            self.queue
                .apply(&TransferEvent::target_exists(id, Some(4972)))
                .expect("conflict fixture");
        }
    }

    #[cfg(feature = "ui-capture")]
    pub fn seed_measured_for_capture(
        &mut self,
        task: Transfer,
        first: u64,
        second: u64,
        total: Option<u64>,
    ) -> TransferId {
        let id = self.queue.add(task);
        let _ = self.queue.apply(&TransferEvent::started(id));
        let _ = self.queue.apply(&TransferEvent::progress(id, first, total));
        // The pace is fixed rather than sampled: a wall clock would make the speed and
        // the time left differ between two runs of the same revision, and a baseline
        // that drifts cannot be compared (R2).
        let at = Instant::now();
        self.paces.insert(
            id,
            Pace {
                at,
                bytes: first,
                rate: 0.0,
            },
        );
        self.paces.insert(
            id,
            Pace {
                at: at + Duration::from_millis(500),
                bytes: second,
                rate: (second.saturating_sub(first) as f64 / 0.5).max(1.0),
            },
        );
        let _ = self
            .queue
            .apply(&TransferEvent::progress(id, second, total));
        self.frozen = true;
        id
    }

    /// Measures every running task at a stated moment, for a test.
    ///
    /// The window samples on its own frame timer; a test cannot wait for one, so it
    /// states the moments instead. Nothing else about the measurement changes.
    #[cfg(test)]
    pub fn sample_at_for_test(&mut self, now: Instant) {
        self.sample(now);
    }

    /// Forgets a task whose worker has reported that it stopped.
    fn observe_settlement(&mut self, session: SessionId, event: &TransferEvent) {
        let done = matches!(
            event.update,
            TransferUpdate::Failed { .. }
                | TransferUpdate::Cancelled { .. }
                | TransferUpdate::Completed { .. }
        );
        if !done {
            return;
        }
        if let Some(waiting) = self.pending_settlement.get_mut(&session) {
            waiting.retain(|id| *id != event.transfer);
        }
    }

    /// Keeps the connection until each of `ids` has reported its settlement.
    ///
    /// Dropping the link first discards that report. The window would keep the last
    /// checkpoint it drew, while the worker writes a later offset into the same record.
    fn note_settlement(&mut self, session: SessionId, ids: Vec<TransferId>) {
        if ids.is_empty() {
            if self
                .pending_settlement
                .get(&session)
                .is_none_or(|waiting| waiting.is_empty())
            {
                self.channels.remove(&session);
                self.settling.remove(&session);
                self.pending_settlement.remove(&session);
            }
            return;
        }
        self.pending_settlement
            .entry(session)
            .or_default()
            .extend(ids);
        if let Some(channel) = self.channels.remove(&session) {
            self.settling.insert(session, channel);
        }
    }

    /// Reports every active task of a session as failed, which is what a connection that
    /// ended leaves behind.
    ///
    /// The reason is the transport's, so the list says a session was lost instead of
    /// showing a transfer that appears to be still running. The partial file named at
    /// that moment is the one the task was writing. The worker may still settle a later
    /// flushed prefix; that report replaces the checkpoint, and it is not dropped with
    /// the link.
    pub fn session_lost(&mut self, session: SessionId, failure: TransferFailure) -> bool {
        self.decisions.remove(&session);
        let failed = self.queue.fail_session(session, failure);
        // The worker can still be settling the prefix it flushed after the last
        // checkpoint. The link stays until that report arrives.
        self.note_settlement(session, failed.clone());
        self.pump();
        !failed.is_empty()
    }

    /// Ends the transfers of a session that is closing.
    ///
    /// Every active task of that session is cancelled; the tasks of every other session
    /// keep their state, because closing one session says nothing about another. What
    /// already happened stays in the list - a failure the user has not read yet is not
    /// improved by the session that produced it disappearing.
    ///
    /// Returns how many tasks were stopped.
    pub fn detach(&mut self, session: SessionId) -> usize {
        self.end_session(session, true)
    }

    /// Ends the transfers of a session whose connection ended while its terminal pane
    /// stays open, as [`Self::detach`] does, but keeps the pane's in-band channel (R8).
    ///
    /// The channel belongs to the pane, not to the connection: a serial line
    /// disconnected and reconnected in place is the same pane with the same in-band
    /// driver, and it is attached only when the pane is mounted, so removing it here
    /// would leave every later ZMODEM or trzsz file of that pane out of the list.
    pub fn detach_connection(&mut self, session: SessionId) -> usize {
        self.end_session(session, false)
    }

    fn end_session(&mut self, session: SessionId, pane_closed: bool) -> usize {
        self.decisions.remove(&session);
        let cancelled = self.queue.cancel_session(session);
        for id in &cancelled {
            self.dispatch(session, TransferCommand::Cancel { transfer: *id });
        }
        if pane_closed {
            // The pane goes with the session; its terminal stream carries nothing more.
            self.inband.remove(&session);
        }
        self.note_settlement(session, cancelled.clone());
        self.pump();
        cancelled.len()
    }

    /// Sends one command to a session's connection.
    fn dispatch(&mut self, session: SessionId, command: TransferCommand) -> bool {
        let task = match &command {
            TransferCommand::Start(request) => request.transfer,
            TransferCommand::Decide { transfer, .. }
            | TransferCommand::Pause { transfer }
            | TransferCommand::Resume { transfer }
            | TransferCommand::Cancel { transfer } => *transfer,
        };
        // An in-band task is answered by the pane that runs it, not by the session's
        // file connection (R8).
        let channels = if self.is_inband(task) {
            &mut self.inband
        } else {
            &mut self.channels
        };
        channels
            .get_mut(&session)
            .is_some_and(|channel| channel.send(command))
    }
}

/// The last name of a path that names a file, written the way the two platforms do.
///
/// Both separators are accepted on any platform: a path copied from a Windows window
/// keeps its meaning when it is used here, and a POSIX path is not mistaken for a single
/// odd name.
#[must_use]
pub fn file_name(path: &str) -> Option<&str> {
    // A trailing separator names a directory, not a file inside it: "C:/work/" is the
    // folder, and copying "work" out of it would write a file the user did not choose.
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.ends_with(['/', '\\']) {
        return None;
    }
    let trimmed = trimmed.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(name)
}

/// Whether a local path is a directory.
///
/// It is a question about this computer, so it is answered here and not by the worker:
/// a directory that would not be copied as a whole is refused before a task exists.
fn is_directory(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// One name inside a local directory, as a path of this platform.
#[must_use]
pub fn local_path(directory: &Path, name: &str) -> PathBuf {
    directory.join(name)
}

/// Where a download starts when the user has not said otherwise: this account's home.
///
/// It is a starting point, not a decision: the field is editable, and a folder that does
/// not exist is reported by the task as a destination that could not be written.
#[must_use]
pub fn default_download_directory() -> String {
    let home = if cfg!(windows) {
        std::env::var("USERPROFILE").ok()
    } else {
        std::env::var("HOME").ok()
    };
    home.filter(|home| !home.trim().is_empty())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|dir| dir.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// Vertical scroll tolerance (in pixels) considered "at the top" for auto-following
/// newly prepended transfer items (R4).
pub(crate) const TRANSFER_TOP_FOLLOW_EPSILON_PX: f32 = 4.0;

/// Returns `true` when a vertical scroll handle's `y` offset is at the top of the list.
#[must_use]
pub(crate) fn is_scroll_at_top(offset_y: f32) -> bool {
    offset_y >= -TRANSFER_TOP_FOLLOW_EPSILON_PX
}

/// Computes the vertical `ScrollHandle` offset after prepending one or more new transfer
/// rows at index 0 (R4):
/// - If the user was at the top (`offset_y >= -4.0`), stays at `0.0` so the new task is visible.
/// - If the user had scrolled down to browse history, preserves their reading position by
///   shifting downward by the height growth `(new_max_y - old_max_y)` rather than jumping to top.
#[must_use]
pub(crate) fn next_scroll_offset_after_prepend(
    current_offset_y: f32,
    old_max_y: f32,
    new_max_y: f32,
) -> f32 {
    if is_scroll_at_top(current_offset_y) {
        return 0.0;
    }
    let clamped_new_max = new_max_y.max(0.0);
    let delta = (clamped_new_max - old_max_y.max(0.0)).max(0.0);
    (current_offset_y - delta).clamp(-clamped_new_max, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::ResumeHint;
    use std::sync::{Arc, Mutex};

    /// What a scripted connection holds.
    #[derive(Default)]
    struct Script {
        sent: Vec<TransferCommand>,
        events: Vec<TransferEvent>,
        accepting: bool,
    }

    /// A channel that records commands and answers the ones a test chooses.
    #[derive(Clone, Default)]
    struct FakeChannel(Arc<Mutex<Script>>);

    impl FakeChannel {
        fn accepting() -> Self {
            let channel = Self::default();
            channel.0.lock().expect("a free lock").accepting = true;
            channel
        }

        fn closed() -> Self {
            Self::default()
        }

        fn commands(&self) -> Vec<TransferCommand> {
            self.0.lock().expect("a free lock").sent.clone()
        }

        fn push(&self, event: TransferEvent) {
            self.0.lock().expect("a free lock").events.push(event);
        }

        fn starts(&self) -> Vec<TransferRequest> {
            self.commands()
                .into_iter()
                .filter_map(|command| match command {
                    TransferCommand::Start(request) => Some(request),
                    _ => None,
                })
                .collect()
        }
    }

    impl TransferChannel for FakeChannel {
        fn send(&mut self, command: TransferCommand) -> bool {
            let mut script = self.0.lock().expect("a free lock");
            if !script.accepting {
                return false;
            }
            script.sent.push(command);
            true
        }

        fn drain(&mut self) -> Vec<TransferEvent> {
            std::mem::take(&mut self.0.lock().expect("a free lock").events)
        }
    }

    fn views(session: SessionId, channel: FakeChannel) -> TransferViews {
        let mut views = TransferViews::new();
        views.attach(session, Box::new(channel));
        views
    }

    #[test]
    fn an_upload_names_the_local_file_and_the_directory_that_is_open() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());

        let id = views
            .upload(
                session,
                "C:/work/报告 终稿.txt",
                Some("/home/deploy/文档 与 空格"),
            )
            .expect("the upload starts");
        let starts = channel.starts();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].transfer, id);
        assert_eq!(starts[0].direction, TransferDirection::Upload);
        assert_eq!(starts[0].source, "C:/work/报告 终稿.txt");
        assert_eq!(
            starts[0].destination, "/home/deploy/文档 与 空格/报告 终稿.txt",
            "the remote name is the local name, unchanged"
        );
        assert_eq!(views.active_count(session), 1);
    }

    #[test]
    fn a_path_without_a_name_is_refused_before_a_task_exists() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());

        assert_eq!(
            views.upload(session, "C:/work/", None),
            Err(TransferProblem::SourceNamesNoFile)
        );
        assert_eq!(
            views.upload(session, "C:/work/report.txt", Some("  ")),
            Err(TransferProblem::DirectoryUnknown)
        );
        assert_eq!(
            views.upload(session, "C:/work/report.txt", None),
            Err(TransferProblem::DirectoryUnknown)
        );
        assert_eq!(
            views.download(session, "/home/deploy/a.txt", "  "),
            Err(TransferProblem::DirectoryUnknown)
        );
        assert!(
            channel.commands().is_empty(),
            "nothing is sent for a path the window refuses on its own"
        );
        assert!(!views.any());
    }

    #[test]
    fn a_connection_that_cannot_take_the_command_leaves_no_running_task() {
        let session = SessionId::new();
        let mut views = views(session, FakeChannel::closed());
        assert_eq!(
            views.upload(session, "C:/work/a.txt", Some("/home/deploy")),
            Err(TransferProblem::CommandRefused)
        );
        assert_eq!(views.active_count(session), 0, "no task is left behind");
    }

    #[test]
    fn a_target_that_exists_waits_for_the_choice_and_a_keep_ends_the_task() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/report.txt", Some("/home/deploy"))
            .expect("the upload starts");

        channel.push(TransferEvent::target_exists(id, Some(2048)));
        assert!(views.pump());
        let task = views.get(id).expect("the task is listed");
        assert!(task.state().is_awaiting_overwrite());
        assert!(!task.state().is_success());
        assert_eq!(views.awaiting_overwrite().len(), 1);

        assert!(views.decide(id, OverwriteChoice::KeepExisting));
        assert_eq!(
            channel.commands().last(),
            Some(&TransferCommand::Decide {
                transfer: id,
                choice: OverwriteChoice::KeepExisting,
            })
        );
        // The worker answers a "keep" with a cancellation: nothing was written.
        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Cancelled {
                residue: None,
                resume: None,
            },
        });
        views.pump();
        assert!(
            views.get(id).is_some_and(|task| !task.state().is_success()),
            "keeping the existing file never looks like a finished transfer"
        );
    }

    #[test]
    fn cancelling_a_task_stops_it_without_waiting_for_the_server() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the upload starts");

        assert!(views.cancel(id));
        assert_eq!(
            channel.commands().last(),
            Some(&TransferCommand::Cancel { transfer: id })
        );
        assert_eq!(views.active_count(session), 0);
        assert!(
            !views.get(id).is_some_and(|task| task.state().is_success()),
            "a cancelled task is never a success"
        );
        assert!(!views.cancel(id), "a finished task is not cancelled twice");
    }

    #[test]
    fn a_late_event_from_a_forgotten_task_changes_nothing() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the upload starts");

        // A retry is a new task; the old one is finished and its events are stale.
        views.cancel(id);
        let retried = views.retry(id).expect("a cancelled task can be retried");
        assert_ne!(retried, id, "a retry is a new task");

        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Completed { bytes: 10 },
        });
        assert!(
            !views.pump(),
            "an event belongs to the cancelled task, not to the new one"
        );
        assert!(
            views
                .get(retried)
                .is_some_and(|task| task.state() == &shellune_core::TransferState::Queued),
            "the new task is still queued"
        );
    }

    #[test]
    fn a_retry_starts_from_zero_bytes_under_a_new_identifier() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/报告.txt", Some("/home/deploy"))
            .expect("the upload starts");
        channel.push(TransferEvent::progress(id, 4096, Some(8192)));
        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Failed {
                failure: TransferFailure::ConnectionLost,
                residue: None,
                resume: None,
            },
        });
        views.pump();
        assert_eq!(views.active_count(session), 0);

        let retried = views.retry(id).expect("a failed task can be retried");
        let starts = channel.starts();
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[1].transfer, retried);
        assert_eq!(starts[1].source, "C:/work/报告.txt");
        assert_eq!(
            views.get(retried).expect("the new task").state(),
            &shellune_core::TransferState::Queued,
            "a retry starts at the beginning, never in the middle"
        );
        assert!(channel.starts()[1].resume.is_none());
    }

    #[test]
    fn a_checkpoint_is_retried_without_pretending_the_old_offset_and_a_restart_drops_it() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the upload starts");
        let hint = ResumeHint {
            partial: "/home/deploy/.shellune-part-kept".to_owned(),
            record: "C:/temp/kept.json".to_owned(),
            offset: 2048,
            generation: 1,
        };
        channel.push(TransferEvent::progress(id, 2048, Some(4096)));
        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Failed {
                failure: TransferFailure::ConnectionLost,
                residue: Some(hint.partial.clone()),
                resume: Some(hint.clone()),
            },
        });
        views.pump();

        let retried = views.retry(id).expect("the failure can be retried");
        let resumed = &channel.starts()[1];
        assert_eq!(resumed.transfer, retried);
        assert_eq!(resumed.resume.as_ref(), Some(&hint));
        assert_eq!(
            views.get(retried).expect("the new task").state(),
            &shellune_core::TransferState::Queued,
            "the confirmed offset is not shown as progress before the worker re-checks it"
        );
        assert!(
            views.get(id).is_some(),
            "the failed task stays beside the new one"
        );

        let fresh = views.restart(id).expect("the failure can start over");
        assert!(channel.starts()[2].resume.is_none());
        assert_ne!(fresh, id);
        assert_ne!(fresh, retried);
    }

    #[test]
    fn closing_one_session_cancels_only_its_own_transfers() {
        let first = SessionId::new();
        let second = SessionId::new();
        let first_channel = FakeChannel::accepting();
        let second_channel = FakeChannel::accepting();
        let mut views = TransferViews::new();
        views.attach(first, Box::new(first_channel.clone()));
        views.attach(second, Box::new(second_channel.clone()));
        let first_upload = views
            .upload(first, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the first upload starts");
        let second_upload = views
            .upload(second, "C:/work/b.txt", Some("/home/deploy"))
            .expect("the second upload starts");

        views.detach(first);
        assert!(!views.can_transfer(first));
        assert_eq!(views.active_count(first), 0);
        assert_eq!(
            views.active_count(second),
            1,
            "the other session's transfer keeps running"
        );
        assert_eq!(
            first_channel.commands().last(),
            Some(&TransferCommand::Cancel {
                transfer: first_upload
            })
        );
        assert!(
            !second_channel
                .commands()
                .iter()
                .any(|command| matches!(command, TransferCommand::Cancel { .. })),
            "no cancellation reaches the session that stays open"
        );
        assert_eq!(
            views.get(second_upload).map(Transfer::id),
            Some(second_upload)
        );
    }

    #[test]
    fn a_lost_connection_fails_the_transfers_it_was_running() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the upload starts");

        assert!(views.session_lost(session, TransferFailure::ConnectionLost));
        let task = views.get(id).expect("the task is listed");
        assert_eq!(
            task.state().failure(),
            Some(&TransferFailure::ConnectionLost)
        );
        assert!(!task.state().is_success());
        assert_eq!(
            task.state().residue(),
            None,
            "a task that never started wrote nothing, so nothing is named"
        );
        assert!(!views.any_active());
    }

    #[test]
    fn a_lost_connection_names_the_partial_file_the_task_was_writing() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut uploads = views(session, channel.clone());
        let id = uploads
            .upload(session, "C:/work/report.txt", Some("/home/deploy"))
            .expect("the upload starts");
        channel.push(TransferEvent::progress(id, 2048, Some(4096)));
        uploads.pump();
        let expected = format!("/home/deploy/{}{id}", shellune_core::PARTIAL_PREFIX);
        assert_eq!(
            uploads.get(id).expect("the task is listed").partial_path(),
            expected,
            "the residue is the temporary file the worker writes, in the target directory"
        );

        assert!(uploads.session_lost(session, TransferFailure::ConnectionLost));
        let task = uploads.get(id).expect("the task is listed");
        assert_eq!(
            task.state().failure(),
            Some(&TransferFailure::ConnectionLost),
            "the reason is still the transport's"
        );
        assert_eq!(
            task.state().residue(),
            Some(expected.as_str()),
            "the file the bytes were going into is named instead of being dropped with the session"
        );

        // A download names the same way, beside its local target.
        let second = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut downloads = views(second, channel.clone());
        let id = downloads
            .download(second, "/home/deploy/说明.txt", "C:/work")
            .expect("the download starts");
        channel.push(TransferEvent::progress(id, 128, Some(256)));
        downloads.pump();
        let expected = downloads
            .get(id)
            .expect("the task is listed")
            .partial_path()
            .to_owned();
        assert!(downloads.session_lost(second, TransferFailure::ConnectionLost));
        assert_eq!(
            downloads
                .get(id)
                .expect("the task is listed")
                .state()
                .residue(),
            Some(expected.as_str()),
            "a download names the local temporary file it was writing"
        );
    }

    #[test]
    fn a_progress_report_moves_the_number_and_never_a_finished_one() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .download(session, "/home/deploy/说明.txt", "C:/work")
            .expect("the download starts");
        channel.push(TransferEvent::progress(id, 512, Some(1024)));
        assert!(views.pump());
        let task = views.get(id).expect("the task is listed");
        assert_eq!(task.state().transferred(), Some(512));
        assert_eq!(task.state().permille(), Some(500));
        assert_eq!(
            task.destination(),
            local_path(Path::new("C:/work"), "说明.txt")
                .to_string_lossy()
                .as_ref()
        );
    }

    #[test]
    fn both_separators_are_understood_by_the_name_of_a_path() {
        assert_eq!(file_name("C:/work/report.txt"), Some("report.txt"));
        assert_eq!(file_name("C:\\work\\report.txt"), Some("report.txt"));
        assert_eq!(
            file_name("/home/deploy/文档 终稿.txt"),
            Some("文档 终稿.txt")
        );
        assert_eq!(file_name("C:/work/"), None);
        assert_eq!(file_name("/"), None);
        assert_eq!(file_name(""), None);
        assert_eq!(file_name("/home/deploy/."), None);
    }

    #[test]
    fn a_lost_connection_keeps_a_resumed_partial_and_a_later_settlement() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/report.txt", Some("/home/deploy"))
            .expect("the upload starts");
        let stale = ResumeHint {
            partial: "/home/deploy/.shellune-part-original".to_owned(),
            record: "C:/temp/original.json".to_owned(),
            offset: 1024,
            generation: 1,
        };
        channel.push(TransferEvent::progress(id, 1024, Some(8192)));
        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Checkpoint(stale.clone()),
        });
        views.pump();
        let invented = views.get(id).expect("the task is listed").partial_path();
        assert_ne!(invented, stale.partial);

        assert!(views.session_lost(session, TransferFailure::ConnectionLost));
        assert!(
            !views.can_transfer(session),
            "a lost connection cannot start another transfer"
        );
        let frozen = views.get(id).expect("the task stays listed");
        assert_eq!(
            frozen.state().failure(),
            Some(&TransferFailure::ConnectionLost)
        );
        assert_eq!(frozen.state().residue(), Some(stale.partial.as_str()));
        assert_eq!(frozen.state().resume().map(|hint| hint.offset), Some(1024));
        assert!(views.awaiting_settlement());

        let flushed = ResumeHint {
            offset: 4096,
            ..stale.clone()
        };
        channel.push(TransferEvent {
            transfer: id,
            update: shellune_core::TransferUpdate::Failed {
                failure: TransferFailure::ConnectionLost,
                residue: Some(flushed.partial.clone()),
                resume: Some(flushed.clone()),
            },
        });
        assert!(views.pump());
        let settled = views.get(id).expect("the task stays listed");
        assert_eq!(settled.state().resume(), Some(&flushed));
        assert_eq!(settled.state().residue(), Some(flushed.partial.as_str()));
        assert!(!settled.state().is_success());
        assert!(
            !views.awaiting_settlement(),
            "the worker's settlement is the last report"
        );
        let retried = views.retry(id);
        assert!(
            retried.is_none(),
            "the lost connection cannot start the resume itself"
        );
    }

    #[test]
    fn closing_a_session_accepts_the_workers_later_checkpoint_only_for_that_session() {
        let first = SessionId::new();
        let second = SessionId::new();
        let first_channel = FakeChannel::accepting();
        let second_channel = FakeChannel::accepting();
        let mut views = TransferViews::new();
        views.attach(first, Box::new(first_channel.clone()));
        views.attach(second, Box::new(second_channel.clone()));
        let first_upload = views
            .upload(first, "C:/work/a.txt", Some("/home/deploy"))
            .expect("the first upload starts");
        let second_upload = views
            .upload(second, "C:/work/b.txt", Some("/home/deploy"))
            .expect("the second upload starts");
        let stale = ResumeHint {
            partial: "/home/deploy/.shellune-part-original".to_owned(),
            record: "C:/temp/original.json".to_owned(),
            offset: 2048,
            generation: 1,
        };
        first_channel.push(TransferEvent::progress(first_upload, 2048, Some(8192)));
        first_channel.push(TransferEvent {
            transfer: first_upload,
            update: shellune_core::TransferUpdate::Checkpoint(stale.clone()),
        });
        second_channel.push(TransferEvent::progress(second_upload, 32, Some(64)));
        views.pump();

        views.detach(first);
        assert!(!views.can_transfer(first));
        assert_eq!(views.active_count(first), 0);
        assert_eq!(views.active_count(second), 1);
        assert_eq!(
            views
                .get(first_upload)
                .and_then(|task| task.state().residue().map(str::to_owned)),
            Some(stale.partial.clone())
        );

        let flushed = ResumeHint {
            offset: 6144,
            ..stale
        };
        first_channel.push(TransferEvent {
            transfer: first_upload,
            update: shellune_core::TransferUpdate::Cancelled {
                residue: Some(flushed.partial.clone()),
                resume: Some(flushed.clone()),
            },
        });
        // A late completion of the closed session must not be applied as success, and
        // the open session's channel is a different one.
        second_channel.push(TransferEvent {
            transfer: first_upload,
            update: shellune_core::TransferUpdate::Completed { bytes: 8192 },
        });
        views.pump();
        let closed = views.get(first_upload).expect("the task stays listed");
        assert_eq!(closed.state().resume(), Some(&flushed));
        assert!(!closed.state().is_success());
        assert_eq!(
            views
                .get(second_upload)
                .and_then(|task| task.state().transferred()),
            Some(32)
        );
        assert_eq!(views.active_count(second), 1);
    }

    #[test]
    fn a_queued_task_has_no_measured_speed_and_a_running_one_only_after_two_samples() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/report.txt", Some("/home/deploy"))
            .expect("the upload starts");
        assert_eq!(
            views.get(id).map(|task| task.state().clone()),
            Some(shellune_core::TransferState::Queued),
            "a task whose worker has not started is queued"
        );
        assert_eq!(
            views.rate(id),
            None,
            "nothing has moved, so nothing was measured"
        );
        assert_eq!(views.remaining(id), None);

        let first = Instant::now();
        // The worker has started and moved two megabytes in four seconds.
        channel.push(TransferEvent::started(id));
        channel.push(TransferEvent::progress(
            id,
            1024 * 1024,
            Some(8 * 1024 * 1024),
        ));
        views.pump();
        views.sample_at_for_test(first);
        assert_eq!(
            views.rate(id),
            None,
            "one sample is a position, not a speed"
        );

        channel.push(TransferEvent::progress(
            id,
            5 * 1024 * 1024,
            Some(8 * 1024 * 1024),
        ));
        views.pump();
        views.sample_at_for_test(first + Duration::from_secs(4));
        let rate = views.rate(id).expect("two samples are a speed");
        assert!(
            (rate - (4.0 * 1024.0 * 1024.0) / 4.0).abs() < 64.0 * 1024.0,
            "the speed is the bytes between the samples over the time between them: {rate}"
        );
        let left = views.remaining(id).expect("three megabytes are left");
        assert!(
            left.as_secs_f64() > 2.0 && left.as_secs_f64() < 4.0,
            "the remainder is the missing bytes at that speed: {left:?}"
        );

        // A stalled transfer stops claiming a speed: the same bytes over the next gap.
        views.sample_at_for_test(first + Duration::from_secs(12));
        assert!(
            views.rate(id).is_none(),
            "a task that reported no bytes has no measured speed"
        );
        assert_eq!(views.remaining(id), None);
    }

    #[test]
    fn a_task_whose_size_is_unknown_reports_bytes_but_no_remaining_time() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let id = views
            .upload(session, "C:/work/tree", Some("/home/deploy"))
            .expect("the upload starts");
        let start = Instant::now();
        channel.push(TransferEvent::started(id));
        channel.push(TransferEvent::progress(id, 0, None));
        views.pump();
        views.sample_at_for_test(start);
        channel.push(TransferEvent::progress(id, 2048 * 1024, None));
        views.pump();
        views.sample_at_for_test(start + Duration::from_secs(2));
        assert!(views.rate(id).is_some(), "the bytes moved are measured");
        assert_eq!(
            views.remaining(id),
            None,
            "a tree whose size the worker does not know has no remainder to estimate"
        );
    }

    #[test]
    fn decide_all_answers_waiting_and_subsequent_overwrite_prompts_until_batch_finishes() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = views(session, channel.clone());
        let first = views
            .upload(session, "/tmp/a.txt", Some("/srv"))
            .expect("first upload starts");
        let second = views
            .upload(session, "/tmp/b.txt", Some("/srv"))
            .expect("second upload starts");

        channel.push(TransferEvent::target_exists(first, Some(10)));
        views.pump();

        assert_eq!(views.decide_all(session, OverwriteChoice::Replace), 1);
        assert!(channel.commands().contains(&TransferCommand::Decide {
            transfer: first,
            choice: OverwriteChoice::Replace,
        }));

        // A second task in the same active batch hits TargetExists later and is auto-decided.
        channel.push(TransferEvent::target_exists(second, Some(20)));
        views.pump();
        assert!(channel.commands().contains(&TransferCommand::Decide {
            transfer: second,
            choice: OverwriteChoice::Replace,
        }));

        // Once the batch finishes, a new upload is no longer auto-decided.
        channel.push(TransferEvent {
            transfer: first,
            update: TransferUpdate::OverwriteConfirmed,
        });
        channel.push(TransferEvent {
            transfer: first,
            update: TransferUpdate::Completed { bytes: 10 },
        });
        channel.push(TransferEvent {
            transfer: second,
            update: TransferUpdate::OverwriteConfirmed,
        });
        channel.push(TransferEvent {
            transfer: second,
            update: TransferUpdate::Completed { bytes: 20 },
        });
        views.pump();

        let third = views
            .upload(session, "/tmp/c.txt", Some("/srv"))
            .expect("third upload starts");
        channel.push(TransferEvent::target_exists(third, Some(30)));
        views.pump();
        assert!(
            !channel.commands().contains(&TransferCommand::Decide {
                transfer: third,
                choice: OverwriteChoice::Replace,
            }),
            "remembered overwrite policy clears once no active transfers remain"
        );
    }

    #[test]
    fn refusing_a_pause_or_resume_does_not_change_the_reported_job_state() {
        let session = SessionId::new();
        let link = FakeChannel::accepting();
        let mut views = views(session, link.clone());
        let id = views.upload(session, "/tmp/a", Some("/srv")).unwrap();
        link.push(TransferEvent::progress(id, 38, Some(84)));
        views.pump();
        let running = views.get(id).unwrap().state().clone();
        link.0.lock().unwrap().accepting = false;
        assert!(!views.pause(id));
        assert_eq!(views.get(id).unwrap().state(), &running);
        link.0.lock().unwrap().accepting = true;
        assert!(views.pause(id));
        let paused = views.get(id).unwrap().state().clone();
        link.0.lock().unwrap().accepting = false;
        assert!(!views.resume_paused(id));
        assert_eq!(views.get(id).unwrap().state(), &paused);
    }

    #[test]
    fn a_batch_decision_survives_a_window_move_but_excludes_later_jobs_and_double_clicks() {
        let session = SessionId::new();
        let link = FakeChannel::accepting();
        let mut original = views(session, link.clone());
        let first = original.upload(session, "/tmp/a", Some("/srv")).unwrap();
        let second = original.upload(session, "/tmp/b", Some("/srv")).unwrap();
        link.push(TransferEvent::target_exists(first, Some(12)));
        original.pump();
        assert_eq!(original.decide_all(session, OverwriteChoice::Replace), 1);
        assert!(!original.decide(first, OverwriteChoice::KeepExisting));
        let later = original.upload(session, "/tmp/c", Some("/srv")).unwrap();
        let mut moved = TransferViews::new();
        moved.insert_session(session, original.take_session(session).unwrap());
        link.push(TransferEvent::target_exists(first, Some(12)));
        link.push(TransferEvent::target_exists(second, Some(34)));
        link.push(TransferEvent::target_exists(later, Some(56)));
        moved.pump();
        let sent: Vec<_> = link
            .commands()
            .into_iter()
            .filter_map(|cmd| match cmd {
                TransferCommand::Decide { transfer, choice } => Some((transfer, choice)),
                _ => None,
            })
            .collect();
        assert_eq!(
            sent,
            vec![
                (first, OverwriteChoice::Replace),
                (second, OverwriteChoice::Replace)
            ]
        );
        assert_eq!(moved.pending_decision(moved.get(later).unwrap()), None);
        assert!(moved.decide(later, OverwriteChoice::KeepExisting));
        link.push(TransferEvent {
            transfer: first,
            update: TransferUpdate::OverwriteConfirmed,
        });
        moved.pump();
        assert_eq!(moved.pending_decision(moved.get(first).unwrap()), None);
    }

    #[test]
    fn cancel_all_and_retry_failed_act_only_on_one_session() {
        let session_a = SessionId::new();
        let session_b = SessionId::new();
        let channel_a = FakeChannel::accepting();
        let channel_b = FakeChannel::accepting();
        let mut views = TransferViews::new();
        views.attach(session_a, Box::new(channel_a.clone()));
        views.attach(session_b, Box::new(channel_b.clone()));

        let a1 = views
            .upload(session_a, "/tmp/a1.txt", Some("/srv"))
            .expect("a1");
        let a2 = views
            .upload(session_a, "/tmp/a2.txt", Some("/srv"))
            .expect("a2");
        let b1 = views
            .upload(session_b, "/tmp/b1.txt", Some("/srv"))
            .expect("b1");

        assert_eq!(views.cancel_all_for_session(session_a), 2);
        assert_eq!(views.active_count(session_a), 0);
        assert_eq!(views.active_count(session_b), 1);
        assert!(channel_b.commands().iter().all(|cmd| !matches!(
            cmd,
            TransferCommand::Cancel { transfer } if *transfer == b1
        )));

        // Fail two new tasks in session_a and retry all failed.
        let f1 = views
            .upload(session_a, "/tmp/f1.txt", Some("/srv"))
            .expect("f1");
        let f2 = views
            .upload(session_a, "/tmp/f2.txt", Some("/srv"))
            .expect("f2");
        channel_a.push(TransferEvent {
            transfer: f1,
            update: TransferUpdate::Failed {
                failure: TransferFailure::ConnectionLost,
                residue: None,
                resume: None,
            },
        });
        channel_a.push(TransferEvent {
            transfer: f2,
            update: TransferUpdate::Failed {
                failure: TransferFailure::ConnectionLost,
                residue: None,
                resume: None,
            },
        });
        views.pump();
        assert_eq!(views.failed_count_for_session(session_a), 2);
        assert_eq!(views.retry_failed_for_session(session_a), 2);
        assert_eq!(views.active_count(session_a), 2);
        let _ = (a1, a2);
    }

    #[test]
    fn newest_first_order_and_scroll_follow_rules() {
        let mut views = TransferViews::new();
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        views.attach(session, Box::new(channel));

        let first = views
            .upload(session, "/tmp/first.txt", Some("/srv"))
            .expect("first");
        let second = views
            .upload(session, "/tmp/second.txt", Some("/srv"))
            .expect("second");
        let third = views
            .upload(session, "/tmp/third.txt", Some("/srv"))
            .expect("third");

        let mut workspace = crate::app::workspace::Workspace::new();
        workspace.sync_transfers(views.transfers());
        let newest_all: Vec<TransferId> = workspace
            .transfers()
            .items()
            .iter()
            .map(Transfer::id)
            .collect();
        assert_eq!(newest_all, vec![third, second, first]);

        let newest_session: Vec<TransferId> = workspace
            .transfers()
            .items()
            .iter()
            .filter(|t| t.session() == session)
            .map(Transfer::id)
            .collect();
        assert_eq!(newest_session, vec![third, second, first]);

        // At top -> auto-follows newly prepended items at y = 0.0.
        assert_eq!(next_scroll_offset_after_prepend(0.0, 120.0, 184.0), 0.0);
        assert_eq!(next_scroll_offset_after_prepend(-2.5, 120.0, 184.0), 0.0);

        // Scrolled down browsing history -> stays pinned on history, never jumps to 0.0.
        assert_eq!(
            next_scroll_offset_after_prepend(-100.0, 200.0, 264.0),
            -164.0
        );
        // No height growth -> keeps existing scrolled position.
        assert_eq!(next_scroll_offset_after_prepend(-80.0, 200.0, 200.0), -80.0);
    }
}
