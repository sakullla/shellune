//! The batch task centre: the model a library, an editor, a run and a history are drawn
//! from (R12, R13, R19, R21, R22).
//!
//! This module holds no rendering and opens no connection of its own. It keeps four
//! surfaces apart, because the difference between them is the whole point of R12:
//!
//! * a **library** is the saved definitions. Saving one writes `tasks.json` and takes no
//!   transport factory, so "save without running" is a property of the call rather than
//!   a promise the interface makes.
//! * an **editor** is one definition being written: its targets, its steps in order, its
//!   concurrency and its failure policy. It keeps the identifier of the saved task it
//!   came from, so saving an edit replaces that record instead of adding a copy.
//! * a **preview** is a snapshot of hosts plus the commands that would run on them. It
//!   is built from the saved book, the selection and the same scope semantics the host
//!   list uses (R18), and it can be shown, edited and refused without any side effect.
//!   Nothing here can dial: a preview holds [BatchTarget] values, not sessions.
//! * a **run** starts only from a [ConfirmedBatch], which only [BatchTask::confirm]
//!   produces. So "no confirmation, no session" is a property of the types rather than
//!   a rule the interface has to remember, and a test can show a preview with a factory
//!   that counts opens and observe none.
//! * a **retry** is the [BatchTask] that [BatchTask::retry_after] derives from a
//!   finished run: the hosts that did not succeed and, per host, only the steps still
//!   owed. It goes back through the preview so the user confirms what will run again.
//!   Nothing claims a rollback: whatever ran on the remote machine stays there.
//!
//! The run's state is the fold of the events the runner produced ([BatchRun::apply]),
//! which is the same fold the stored summary is rebuilt from. Two things are added on
//! top for the page: a bounded per-host output log (a command may print more than a
//! window can show) and per-step times for the timeline.
//!
//! The **history** is what the stored records say: the summary of each run, read from
//! `runs/<id>.json`, and one host's output read from `runs/<id>.jsonl` only when it is
//! asked for, bounded by bytes. A record that cannot be read keeps its reason and does
//! not hide the others; a restart marks the unfinished runs interrupted and replays
//! nothing.
//!
//! Pause, cancel and retry follow the runner's own semantics instead of inventing a
//! second set: a pause stops new steps and leaves a running command alone, a cancel is
//! reported as [RunState::Cancelling] until the remote command has really ended, and a
//! retry never repeats a step that already succeeded. The runner belongs to the centre
//! rather than to a surface, so a run keeps polling while the library or the history is
//! on screen.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity};
use shellune_core::{
    BatchBook, BatchEvent, BatchEventKind, BatchProblem, BatchRun, BatchRunId, BatchStep,
    BatchTarget, BatchTask, BatchTaskId, ConfirmedBatch, FailurePolicy, HostConfig, HostId,
    HostState, MaintenanceStep, OutputStream, RunState,
};
use shellune_ssh::batch::{BatchRunner, HostRoute, RouteSource, RunnerOptions, TransportFactory};
use shellune_storage::{BatchStore, HostBook, HostTrust, SecretStore};

use crate::app::copy;
use crate::app::hosts::SelectionScope;
use crate::app::remote;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::view::ShelluneView;

/// Maximum height of one multi-line batch step editor before it scrolls internally (R8).
const BATCH_STEP_AREA_MAX_HEIGHT: f32 = 120.0;

fn new_batch_step_area(
    text: &str,
    placeholder: &'static str,
    cx: &mut Context<ShelluneView>,
) -> Entity<TextArea> {
    let initial = text.to_owned();
    cx.new(move |cx| {
        let mut area = TextArea::new(initial, gpui::px(BATCH_STEP_AREA_MAX_HEIGHT), cx);
        area.set_placeholder(placeholder, cx);
        area.set_monospace(true, cx);
        area
    })
}

/// How often the page asks the runner what happened.
///
/// Short enough that a step's output appears while it is still running, long enough
/// that an idle run costs almost nothing.
pub const BATCH_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

/// How many output lines one host keeps on screen.
///
/// A command can print for an hour; the page keeps what a person can read and counts
/// the rest instead of holding a log in the window. The run's file keeps every line.
pub const MAX_OUTPUT_LINES: usize = 400;

/// How many stored runs the history lists.
///
/// The count of what was left out is exact; the rows are what a person can scan, so a
/// store with thousands of runs is listed by its newest ones instead of being loaded
/// whole.
pub const MAX_HISTORY_RUNS: usize = 500;

/// How much of a run's log the history reads when it rebuilds one host's output.
///
/// A run with thousands of hosts printed more than a window can show, so the log is
/// read from its end: a bounded read, not a load of the whole file.
#[allow(dead_code)] // read by the history surface and by the tests here.
pub const MAX_HISTORY_LOG_BYTES: usize = 256 * 1024;

/// The two surfaces an earlier build drew as the whole panel.
///
/// The task centre keeps four surfaces ([BatchCenterView]) and draws each of them now,
/// so this projection is no longer how the overlay decides what to draw. It is kept for
/// the tests that ask "is the preview or the run on screen", and it is built from
/// [BatchCenterView] so the two shapes cannot disagree.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BatchPage {
    /// No batch surface: the page underneath is unobstructed.
    #[default]
    Closed,
    /// The preview: targets, commands, concurrency and failure policy, before anything
    /// is confirmed.
    Preview,
    /// The run: per-host state, output and the timeline.
    Run,
}

/// Host state filter on the active batch run page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchHostFilter {
    /// Failed or interrupted hosts.
    Failed,
    /// Hosts specifically waiting on a host-key trust decision.
    PendingTrust,
    /// Hosts waiting on a host-key or ProxyCommand answer.
    Waiting,
    /// Hosts currently queued, connecting or running.
    Running,
    /// Hosts that finished every step successfully.
    Done,
}

impl BatchHostFilter {
    /// Every narrowed filter pill offered beside "All".
    pub const ALL: [Self; 5] = [
        Self::Failed,
        Self::PendingTrust,
        Self::Waiting,
        Self::Running,
        Self::Done,
    ];

    /// Whether a host in `state` passes this filter.
    #[must_use]
    pub fn matches(self, state: HostState) -> bool {
        match self {
            Self::Failed => matches!(state, HostState::Failed | HostState::Interrupted),
            Self::PendingTrust | Self::Waiting => state == HostState::WaitingForUser,
            Self::Running => matches!(
                state,
                HostState::Queued | HostState::Connecting | HostState::Running
            ),
            Self::Done => state == HostState::Succeeded,
        }
    }

    /// Whether a host with `state` and optional pending `question` passes this filter.
    #[must_use]
    pub fn matches_host(self, state: HostState, question: Option<&BatchQuestion>) -> bool {
        match self {
            Self::PendingTrust => matches!(question, Some(BatchQuestion::HostKey { .. })),
            other => other.matches(state),
        }
    }
}

/// Which surface of the task centre is on screen.
///
/// The four surfaces are separate because they hold separate things, and the split is
/// what keeps a runner alive across a view change:
///
/// * **Library** is the saved definitions. Opening it reads `tasks.json` and starts
///   nothing.
/// * **Editor** is one definition being written: the targets, the steps in order, the
///   concurrency and the failure policy. Saving it writes the file and opens nothing;
///   only a confirmation freezes it and starts a run.
/// * **ActiveRun** is the one run this window is driving. The runner belongs to the
///   task centre, not to the surface, so leaving for the library or the history keeps
///   the poll going and coming back shows the same page.
/// * **History** is what the stored records say, read on demand: the summary of each
///   run and, when the user asks for one host's output, a bounded read of that run's
///   log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BatchCenterView {
    /// Nothing of the task centre is drawn.
    #[default]
    Closed,
    /// The saved tasks.
    Library,
    /// One definition being edited.
    Editor,
    /// The run this window is driving.
    ActiveRun,
    /// The stored runs of the past.
    History,
}

#[allow(dead_code)] // named for the task centre view, which draws these next.
impl BatchCenterView {
    /// Whether anything of the task centre is drawn.
    #[must_use]
    pub fn is_open(self) -> bool {
        self != Self::Closed
    }

    /// The earlier two-surface projection of this view, for the tests that ask for it.
    #[cfg(test)]
    #[must_use]
    pub fn page(self) -> BatchPage {
        match self {
            Self::Closed | Self::Library | Self::History => BatchPage::Closed,
            Self::Editor => BatchPage::Preview,
            Self::ActiveRun => BatchPage::Run,
        }
    }

    /// Whether this view owns the editor's fields.
    #[must_use]
    pub fn is_editor(self) -> bool {
        self == Self::Editor
    }

    /// Whether this view shows the run this window is driving.
    #[must_use]
    pub fn is_active_run(self) -> bool {
        self == Self::ActiveRun
    }
}

/// One line of a host's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputLine {
    /// Which stream it came from.
    pub stream: OutputStream,
    /// The text, without its line break.
    pub text: String,
}

impl OutputLine {
    /// Whether this line came from the error stream, which the page tints apart.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.stream == OutputStream::Stderr
    }
}

/// What one host printed, bounded.
#[derive(Clone, Debug, Default)]
pub struct HostOutput {
    lines: Vec<OutputLine>,
    dropped: usize,
    /// The last line was written without a line break, so the next chunk continues it.
    open: bool,
}

impl HostOutput {
    /// The lines kept, oldest first.
    #[must_use]
    pub fn lines(&self) -> &[OutputLine] {
        &self.lines
    }

    /// How many earlier lines were dropped to stay inside [MAX_OUTPUT_LINES].
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Appends one chunk, continuing the last line when it was not ended.
    fn push(&mut self, stream: OutputStream, chunk: &str) {
        const NEWLINE: char = '\n';
        for part in chunk.split_inclusive(NEWLINE) {
            let ends = part.ends_with(NEWLINE);
            let text = part.strip_suffix(NEWLINE).unwrap_or(part);
            match self.lines.last_mut() {
                Some(last) if self.open && last.stream == stream => {
                    last.text.push_str(text);
                }
                _ => self.lines.push(OutputLine {
                    stream,
                    text: text.to_owned(),
                }),
            }
            self.open = !ends;
        }
        while self.lines.len() > MAX_OUTPUT_LINES {
            self.lines.remove(0);
            self.dropped += 1;
        }
    }
}

/// When one step of one host started and ended.
///
/// The page shows them as offsets from the run's start, which is what makes "which host
/// was slow" readable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepTime {
    /// When the step started, in Unix seconds.
    pub started: Option<u64>,
    /// When it ended, in Unix seconds.
    pub finished: Option<u64>,
}

/// When one step of one host ran, as the stored log recorded it.
///
/// The summary of a stored run keeps the state and the exit status of every step but
/// not the times, because the times are what the log is for: the history reads them
/// from the same bounded tail it reads the output from, so "which host was slow" is
/// answered after a restart the same way it is answered while the run is going.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoredStepTime {
    /// The zero-based step.
    pub step: u32,
    /// When it started, in Unix seconds, when the read part of the log holds it.
    pub started: Option<u64>,
    /// When it ended, in Unix seconds, when the read part of the log holds it.
    pub finished: Option<u64>,
}

/// What one host of a stored run left behind: its output and its step times.
#[derive(Clone, Debug, Default)]
pub struct StoredDetail {
    /// The bounded log read could not include every event.
    pub partial: bool,
    /// What the host printed, bounded the same way a live page bounds it.
    pub output: HostOutput,
    /// When each step it reached ran, oldest first.
    pub steps: Vec<StoredStepTime>,
}

impl StoredDetail {
    /// The row for one step, made when the log first mentions it.
    fn time_mut(&mut self, step: u32) -> &mut StoredStepTime {
        if let Some(at) = self.steps.iter().position(|time| time.step == step) {
            return &mut self.steps[at];
        }
        self.steps.push(StoredStepTime {
            step,
            started: None,
            finished: None,
        });
        self.steps
            .last_mut()
            .expect("a row that was just pushed is there")
    }

    /// The times of one step, when the log holds them.
    #[must_use]
    pub fn time_of(&self, step: u32) -> Option<StoredStepTime> {
        self.steps.iter().copied().find(|time| time.step == step)
    }
}

/// A question for the user about one host.
///
/// The runner stops that host and keeps the others moving; the page turns the question
/// into two buttons whose answer goes straight back to the runner. Nothing is accepted
/// on the user's behalf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchQuestion {
    /// The host presented an identity that is not the trusted one.
    HostKey {
        /// The actual host or intermediate hop.
        label: String,
        /// A mismatch needs explicit review of both fingerprints.
        previous: Option<String>,
        /// The key algorithm.
        algorithm: String,
        /// The SHA-256 fingerprint to compare.
        fingerprint: String,
    },
    /// A ProxyCommand would run on this machine.
    ProxyCommand {
        /// The command text.
        command: String,
    },
}

impl BatchQuestion {
    /// The sentence the row shows, which is the question the user is answering.
    #[must_use]
    pub fn text(&self, ux: &copy::UxStrings) -> String {
        match self {
            Self::HostKey {
                label,
                algorithm,
                fingerprint,
                ..
            } => format!(
                "{label} · {}",
                copy::fill(
                    ux.batch_trust_question,
                    &[("algorithm", algorithm), ("fingerprint", fingerprint)],
                )
            ),
            Self::ProxyCommand { command } => {
                copy::fill(ux.batch_proxy_question, &[("command", command)])
            }
        }
    }
}

/// Why a confirmation was refused.
///
/// The two cases are separate because they call for different things: a definition
/// problem is fixed in the editor, while a run already in progress is a matter of
/// waiting for it or going back to it. Neither one starts anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmRefusal {
    /// The definition itself is not runnable.
    Definition(BatchProblem),
    /// This window is still driving a run, and one window drives one run.
    RunInProgress,
}

impl fmt::Display for ConfirmRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definition(problem) => write!(formatter, "{problem}"),
            Self::RunInProgress => write!(
                formatter,
                "a batch run is still going in this window; wait for it to end, or hide it and go back to it"
            ),
        }
    }
}

impl From<BatchProblem> for ConfirmRefusal {
    fn from(problem: BatchProblem) -> Self {
        Self::Definition(problem)
    }
}

/// The saved definitions, as the library surface reads them.
///
/// A library is a list of definitions that were written on purpose. Loading it starts
/// nothing, and a damaged file is reported instead of being replaced by an empty one:
/// the previous list is kept, so a corrupt `tasks.json` cannot look like "no saved
/// tasks".
#[derive(Debug, Default)]
pub struct BatchLibrary {
    tasks: Vec<BatchTask>,
    problem: Option<String>,
    loaded: bool,
}

#[allow(dead_code)] // named for the library surface, which draws this next.
impl BatchLibrary {
    /// The saved tasks, in the order the file keeps them.
    #[must_use]
    pub fn tasks(&self) -> &[BatchTask] {
        &self.tasks
    }

    /// One saved task.
    #[must_use]
    pub fn task(&self, id: BatchTaskId) -> Option<&BatchTask> {
        self.tasks.iter().find(|task| task.id() == id)
    }

    /// Why the file could not be read or written, when it could not.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Whether the file has been read at least once.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Replaces the list with what the file holds.
    fn adopt(&mut self, book: BatchBook) {
        self.tasks = book.tasks().to_vec();
        self.problem = None;
        self.loaded = true;
    }

    /// Keeps one definition, replacing the record with the same identifier.
    fn keep(&mut self, task: BatchTask) {
        match self.tasks.iter_mut().find(|saved| saved.id() == task.id()) {
            Some(existing) => *existing = task,
            None => self.tasks.push(task),
        }
        self.loaded = true;
    }

    /// Removes one definition and reports whether it was there.
    fn forget(&mut self, id: BatchTaskId) -> bool {
        let before = self.tasks.len();
        self.tasks.retain(|task| task.id() != id);
        before != self.tasks.len()
    }

    /// Records why the library could not do what was asked.
    fn note(&mut self, reason: impl Into<String>) {
        self.problem = Some(reason.into());
    }
}

/// One stored run, as the history surface reads it.
///
/// A record that cannot be read keeps its identifier and its reason, and the other
/// records are still listed: one damaged summary must not hide the rest of the past.
#[allow(dead_code)] // the reason and the summary are what the history surface draws.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    id: BatchRunId,
    summary: Option<BatchRun>,
    problem: Option<String>,
}

#[allow(dead_code)] // named for the history surface, which draws this next.
impl HistoryEntry {
    /// Which run this is.
    #[must_use]
    pub fn id(&self) -> BatchRunId {
        self.id
    }

    /// What the stored summary says, when it could be read.
    #[must_use]
    pub fn summary(&self) -> Option<&BatchRun> {
        self.summary.as_ref()
    }

    /// Why the record could not be read, when it could not.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }
}

/// The stored runs, newest first, read from their summaries.
///
/// Nothing here replays a run or touches a log: the summary says what happened, and a
/// host's output is read from the log only when the user asks for it.
#[derive(Debug, Default)]
pub struct BatchHistory {
    entries: Vec<HistoryEntry>,
    problem: Option<String>,
    omitted: usize,
}

#[allow(dead_code)] // named for the history surface, which draws this next.
impl BatchHistory {
    /// The runs the history lists, newest first.
    #[must_use]
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// One stored run.
    #[must_use]
    pub fn entry(&self, id: BatchRunId) -> Option<&HistoryEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Why the run directory could not be listed, when it could not.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// How many older runs were left out to keep the list bounded.
    #[must_use]
    pub fn omitted(&self) -> usize {
        self.omitted
    }
}

/// Everything the run page shows: the fold of the events, the output, the times.
pub struct BatchRunPage {
    run: BatchRun,
    confirmed: ConfirmedBatch,
    runner: Option<Box<BatchRunner>>,
    outputs: BTreeMap<HostId, HostOutput>,
    pub(crate) upgrade_selection: HashSet<HostId>,
    times: BTreeMap<(HostId, u32), StepTime>,
    questions: BTreeMap<HostId, BatchQuestion>,
    // A host may ask again during a single run, for example on a jump or
    // reconnect. Bind each visible confirmation to one occurrence.
    question_revisions: BTreeMap<HostId, u64>,
    selected: Option<HostId>,
    /// An explicit choice of a host, filter or output takes precedence at completion.
    inspected: bool,
    problem: Option<String>,
    finished: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UpdateSummary {
    pub count: u32,
    pub reboot: Option<bool>,
}

impl HostOutput {
    pub(crate) fn update_summary(&self) -> Option<UpdateSummary> {
        let last = self
            .lines
            .iter()
            .rev()
            .find(|line| !line.is_error() && !line.text.trim().is_empty())?;
        let mut parts = last.text.split_whitespace();
        if parts.next()? != "SHELLUNE_UPDATES" {
            return None;
        }
        let count = parts.next()?.parse().ok()?;
        let reboot = match parts.next()? {
            "yes" => Some(true),
            "no" => Some(false),
            "unknown" => None,
            _ => return None,
        };
        parts
            .next()
            .is_none()
            .then_some(UpdateSummary { count, reboot })
    }
}

impl BatchRunPage {
    pub(crate) fn is_update_check(&self) -> bool {
        let steps = self.run.task().steps();
        steps.len() == 2
            && steps[0].operation() == Some(MaintenanceStep::Inspect)
            && steps[1].operation() == Some(MaintenanceStep::Preview)
    }

    pub(crate) fn update_summary(&self, id: HostId) -> Option<UpdateSummary> {
        if !self.is_update_check() || self.run.host(id)?.state() != HostState::Succeeded {
            return None;
        }
        self.output(id)?.update_summary()
    }

    /// A page for a run that has just been started.
    pub fn new(confirmed: ConfirmedBatch, run: BatchRun, runner: BatchRunner) -> Self {
        let selected = confirmed.task().targets().first().map(BatchTarget::host_id);
        Self {
            run,
            confirmed,
            runner: Some(Box::new(runner)),
            outputs: BTreeMap::new(),
            upgrade_selection: HashSet::new(),
            times: BTreeMap::new(),
            questions: BTreeMap::new(),
            question_revisions: BTreeMap::new(),
            selected,
            inspected: false,
            problem: None,
            finished: false,
        }
    }

    /// The model the page reads: the state of every host and every step.
    #[must_use]
    pub fn run(&self) -> &BatchRun {
        &self.run
    }

    /// The frozen definition this run executes.
    #[must_use]
    pub fn confirmed(&self) -> &ConfirmedBatch {
        &self.confirmed
    }

    /// What the run is doing, or what it ended as.
    #[must_use]
    pub fn state(&self) -> RunState {
        self.run.state()
    }

    /// Whether the run reached its end.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// How many hosts reached a final state.
    #[must_use]
    pub fn finished_hosts(&self) -> usize {
        self.run.finished_hosts()
    }

    /// How many hosts the run has.
    #[must_use]
    pub fn total_hosts(&self) -> usize {
        self.run.hosts().len()
    }

    /// How many hosts are working right now.
    #[must_use]
    pub fn running_hosts(&self) -> usize {
        self.run
            .hosts()
            .iter()
            .filter(|host| {
                matches!(
                    host.state(),
                    HostState::Connecting | HostState::Running | HostState::WaitingForUser
                )
            })
            .count()
    }

    /// How many hosts failed.
    #[must_use]
    pub fn failed_hosts(&self) -> usize {
        self.run
            .hosts()
            .iter()
            .filter(|host| host.state() == HostState::Failed)
            .count()
    }

    /// How many hosts are waiting specifically for a host-key trust decision.
    #[must_use]
    pub fn pending_trust_hosts(&self) -> usize {
        self.run
            .hosts()
            .iter()
            .filter(|host| {
                matches!(
                    self.questions.get(&host.target().host_id()),
                    Some(BatchQuestion::HostKey { .. })
                )
            })
            .count()
    }

    /// Fraction of hosts that have finished (`0.0..=1.0`).
    #[must_use]
    pub fn progress_fraction(&self) -> f32 {
        let total = self.total_hosts();
        if total == 0 {
            return 0.0;
        }
        (self.finished_hosts() as f32 / total as f32).clamp(0.0, 1.0)
    }

    /// Hosts matching both `filter` and case-insensitive substring `query`.
    #[must_use]
    pub fn matching_hosts(
        &self,
        filter: Option<BatchHostFilter>,
        query: &str,
    ) -> Vec<&shellune_core::HostRun> {
        let needle = query.trim().to_lowercase();
        self.run
            .hosts()
            .iter()
            .filter(|host| {
                let id = host.target().host_id();
                let passes_filter =
                    filter.is_none_or(|f| f.matches_host(host.state(), self.questions.get(&id)));
                let passes_query = needle.is_empty()
                    || host.target().label().to_lowercase().contains(&needle)
                    || host.target().destination().to_lowercase().contains(&needle);
                passes_filter && passes_query
            })
            .collect()
    }

    /// The host whose output the page shows.
    #[must_use]
    pub fn selected(&self) -> Option<HostId> {
        self.selected
    }

    /// What one host printed, when it printed anything.
    #[must_use]
    pub fn output(&self, host: HostId) -> Option<&HostOutput> {
        self.outputs.get(&host)
    }

    /// When one step started and ended.
    #[must_use]
    pub fn time_of(&self, host: HostId, step: u32) -> StepTime {
        self.times.get(&(host, step)).copied().unwrap_or_default()
    }

    /// Rewrites the step times to fixed offsets from the run's start, for a capture.
    ///
    /// The timeline is drawn from the runner's real clock, which makes the last digit of
    /// an offset differ between two runs of the same revision. A shot has to be
    /// comparable with the next one, so the fixture states the offsets instead (R2).
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn normalize_times_for_capture(&mut self) {
        let start = self.run.started_at_unix();
        for ((_, step), time) in self.times.iter_mut() {
            let offset = u64::from(*step);
            time.started = time.started.map(|_| start + offset);
            time.finished = time.finished.map(|_| start + offset + 1);
        }
    }

    /// The question one host is waiting on, when it is waiting.
    #[must_use]
    pub fn question(&self, host: HostId) -> Option<&BatchQuestion> {
        self.questions.get(&host)
    }

    pub(crate) fn question_revision(&self, host: HostId) -> u64 {
        self.question_revisions
            .get(&host)
            .copied()
            .unwrap_or_default()
    }

    /// Why the page could not do what was asked, when it could not.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Whether a retry would have anything to run.
    #[must_use]
    pub fn can_retry(&self) -> bool {
        self.finished
            && self
                .run
                .hosts()
                .iter()
                .any(|host| host.state() != HostState::Succeeded)
    }

    /// Folds one batch of events into the page, writing each one to the run's log.
    ///
    /// The summary, the log, the output and the times move together, so they cannot
    /// show different stories about the same run.
    pub fn apply(&mut self, events: &[BatchEvent], store: Option<&BatchStore>) {
        for event in events {
            if let Some(store) = store {
                // The log is the record that survives a crash. A write that fails is
                // reported on the page; it is not a reason to stop the run.
                if let Err(error) =
                    store.append(self.run.id(), event.kind().clone(), event.at_unix())
                {
                    self.problem = Some(format!("{}: {error}", copy::ux().batch_log_failed));
                }
            }
            self.apply_one(event.kind());
        }
    }

    /// Folds one event kind in.
    ///
    /// It is public so a capture or a test can build the page from a recorded sequence
    /// of events without a network, through exactly the fold a live run uses.
    pub fn apply_one(&mut self, kind: &BatchEventKind) {
        match kind {
            BatchEventKind::StepStarted { host, step } => {
                let time = self.times.entry((*host, *step)).or_default();
                time.started = Some(remote::now_unix());
            }
            BatchEventKind::StepFinished { host, step, .. } => {
                let time = self.times.entry((*host, *step)).or_default();
                time.finished = Some(remote::now_unix());
                self.questions.remove(host);
            }
            BatchEventKind::Output {
                host,
                stream,
                chunk,
                ..
            } => {
                self.outputs
                    .entry(*host)
                    .or_default()
                    .push(*stream, chunk.as_str());
            }
            BatchEventKind::RebootWaiting { host, .. } => {
                self.questions.remove(host);
            }
            BatchEventKind::TrustPending {
                host,
                label,
                previous,
                algorithm,
                fingerprint,
            } => {
                *self.question_revisions.entry(*host).or_default() += 1;
                self.questions.insert(
                    *host,
                    BatchQuestion::HostKey {
                        label: label.clone(),
                        previous: previous.clone(),
                        algorithm: algorithm.clone(),
                        fingerprint: fingerprint.clone(),
                    },
                );
            }
            BatchEventKind::ProxyPending { host, command } => {
                *self.question_revisions.entry(*host).or_default() += 1;
                self.questions.insert(
                    *host,
                    BatchQuestion::ProxyCommand {
                        command: command.clone(),
                    },
                );
            }
            BatchEventKind::TrustDecided { host, .. }
            | BatchEventKind::HostFinished { host, .. } => {
                self.questions.remove(host);
            }
            BatchEventKind::RunStarted { .. }
            | BatchEventKind::RunState { .. }
            | BatchEventKind::HostState { .. } => {}
        }
        // A refused transition is the model saying no. The page keeps what it has and
        // says so instead of showing a state the log does not contain.
        if let Err(error) = self.run.apply_kind(kind) {
            self.problem = Some(error.to_string());
        }
    }

    fn take_events(&mut self) -> Vec<BatchEvent> {
        match self.runner.as_mut() {
            Some(runner) => runner.drain(),
            None => Vec::new(),
        }
    }

    fn runner_finished(&self) -> bool {
        self.runner
            .as_ref()
            .is_some_and(|runner| runner.is_finished())
    }

    /// Gives the runner back, so a caller can ask it what happened one last time.
    fn take_runner(&mut self) -> Option<Box<BatchRunner>> {
        self.runner.take()
    }

    fn runner(&self) -> Option<&BatchRunner> {
        self.runner.as_deref()
    }
}

/// The batch task centre of one window: the saved definitions, the definition being
/// edited, the one run this window is driving, and the stored history.
///
/// The four surfaces are fields rather than separate objects because they share one
/// store and one library: what the editor saves is what the library lists, and what a
/// run writes is what the history reads. What is *not* shared is the runner. It is
/// created by [BatchCenter::confirm] and lives here until the run ends, whatever
/// surface is on screen, so a view change cannot stop a run or lose its page.
pub struct BatchCenter {
    /// Which surface is drawn.
    view: BatchCenterView,
    /// Per-window navigation, confirmation and validation state.
    pub(crate) ui: crate::app::view::batch::BatchUi,
    before_retry: Option<Box<PausedDraft>>,
    // --- the editor: one definition being written -----------------------------
    /// The identifier this definition keeps, so editing a saved task stays that task.
    task_id: BatchTaskId,
    /// The scope the targets were taken from.
    scope: SelectionScope,
    /// The frozen targets of this definition.
    targets: Vec<BatchTarget>,
    /// All candidates are frozen on entry. A text filter never changes the run.
    candidates: Vec<BatchTarget>,
    current_results: HashSet<HostId>,
    explicit_selection: bool,
    // A checked box in an implicit scope isn't evidence of an explicit choice.
    template_targets: HashSet<HostId>,
    pub(crate) template_browser: Option<crate::app::view::batch::templates::Browser>,
    pub(crate) palette_templates: Vec<shellune_core::batch_templates::BatchTemplate>,
    selected_only: bool,
    /// The hosts that could not be included, with the reason.
    refused: Vec<(String, String)>,
    /// The command fields, in the order the steps will run (multi-line `TextArea`, R8).
    steps: Vec<Entity<TextArea>>,
    // Entity identity keeps operations attached through reordering.
    operations: std::collections::HashMap<gpui::EntityId, MaintenanceStep>,
    pub(crate) review: Option<BatchTask>,
    pub(crate) show_builtin_commands: bool,
    pub(crate) templates_open: bool,
    /// The concurrency field, present while the editor is open.
    concurrency: Option<Entity<TextField>>,
    /// The name field, present while the editor is open.
    name: Option<Entity<TextField>>,
    /// What a failure does to the rest of the task.
    on_failure: FailurePolicy,
    /// Why the last action was refused.
    problem: Option<String>,
    /// A sentence about this task that is not a problem, such as "this is a retry".
    note: Option<String>,
    /// The earlier run this definition retries, when it is a retry.
    retry_of: Option<BatchRunId>,
    // --- the run this window drives, and the stored past -----------------------
    /// The run this window is driving, and the page that shows it.
    active: Option<BatchRunPage>,
    /// Subsequent confirmed tasks queued to start sequentially once the active run finishes (R8).
    pending_queue: VecDeque<BatchTask>,
    /// The saved definitions.
    library: BatchLibrary,
    /// The stored runs.
    history: BatchHistory,
    /// Where the definitions and the runs are kept.
    store: Option<BatchStore>,
    // --- what the task centre shows of the two lists --------------------------
    /// The state a stored run must have ended in to be listed, or every state.
    history_filter: Option<RunState>,
    /// The stored run whose detail is open, when one is.
    history_open: Option<BatchRunId>,
    /// The host of that run whose output is on screen.
    history_host: Option<HostId>,
    pub(crate) history_host_query: String,
    pub(crate) history_failed_only: bool,
    /// That host's output and step times, read once from the log.
    history_detail: Option<StoredDetail>,
    /// The saved task the user asked to delete, waiting for the answer.
    library_confirm: Option<BatchTaskId>,
    /// Which row of the saved tasks the keyboard is on.
    library_selected: usize,
    /// Which row of the run list the keyboard is on.
    history_selected: usize,
    /// Optional host state filter on the active run page.
    run_host_filter: Option<BatchHostFilter>,
}

/// A retry borrows the editor, never the running task or its history.
/// Keep the actual field entities so unsaved text, selections and invalid input survive.
struct PausedDraft {
    task_id: BatchTaskId,
    scope: SelectionScope,
    targets: Vec<BatchTarget>,
    candidates: Vec<BatchTarget>,
    current_results: HashSet<HostId>,
    explicit_selection: bool,
    template_targets: HashSet<HostId>,
    selected_only: bool,
    refused: Vec<(String, String)>,
    steps: Vec<Entity<TextArea>>,
    operations: std::collections::HashMap<gpui::EntityId, MaintenanceStep>,
    show_builtin_commands: bool,
    templates_open: bool,
    concurrency: Option<Entity<TextField>>,
    name: Option<Entity<TextField>>,
    on_failure: FailurePolicy,
    note: Option<String>,
    retry_of: Option<BatchRunId>,
}

/// The name this panel had when it was one page.
///
/// The overlay, the capture fixtures and the existing tests still name the task centre
/// this way; [BatchCenterView] is the surface they are being moved onto.
pub type BatchPanel = BatchCenter;

impl BatchCenter {
    fn pause_draft(&mut self) {
        // A saved task can itself be a retry. Only a pending preview with
        // an already suspended draft should keep the original snapshot.
        if self.before_retry.is_some() || self.concurrency.is_none() {
            return;
        }
        self.before_retry = Some(Box::new(PausedDraft {
            task_id: self.task_id,
            scope: self.scope,
            targets: std::mem::take(&mut self.targets),
            candidates: std::mem::take(&mut self.candidates),
            current_results: std::mem::take(&mut self.current_results),
            explicit_selection: self.explicit_selection,
            template_targets: std::mem::take(&mut self.template_targets),
            selected_only: self.selected_only,
            refused: std::mem::take(&mut self.refused),
            steps: std::mem::take(&mut self.steps),
            operations: std::mem::take(&mut self.operations),
            show_builtin_commands: self.show_builtin_commands,
            templates_open: self.templates_open,
            concurrency: std::mem::take(&mut self.concurrency),
            name: std::mem::take(&mut self.name),
            on_failure: self.on_failure,
            note: std::mem::take(&mut self.note),
            retry_of: self.retry_of,
        }));
    }

    pub(crate) fn restore_draft(&mut self) -> bool {
        let Some(draft) = self.before_retry.take() else {
            return false;
        };
        self.task_id = draft.task_id;
        self.scope = draft.scope;
        self.targets = draft.targets;
        self.candidates = draft.candidates;
        self.current_results = draft.current_results;
        self.explicit_selection = draft.explicit_selection;
        self.template_targets = draft.template_targets;
        self.selected_only = draft.selected_only;
        self.refused = draft.refused;
        self.steps = draft.steps;
        self.operations = draft.operations;
        self.show_builtin_commands = draft.show_builtin_commands;
        self.templates_open = draft.templates_open;
        self.concurrency = draft.concurrency;
        self.name = draft.name;
        self.on_failure = draft.on_failure;
        self.note = draft.note;
        self.retry_of = draft.retry_of;
        self.review = None;
        self.problem = None;
        true
    }

    /// A task centre that shows nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            view: BatchCenterView::Closed,
            ui: Default::default(),
            before_retry: None,
            task_id: BatchTaskId::new(),
            scope: SelectionScope::CurrentResults,
            targets: Vec::new(),
            candidates: Vec::new(),
            current_results: HashSet::new(),
            explicit_selection: false,
            template_targets: HashSet::new(),
            template_browser: None,
            palette_templates: Vec::new(),
            selected_only: false,
            refused: Vec::new(),
            steps: Vec::new(),
            operations: Default::default(),
            review: None,
            show_builtin_commands: false,
            templates_open: false,
            concurrency: None,
            name: None,
            on_failure: FailurePolicy::default(),
            problem: None,
            note: None,
            retry_of: None,
            active: None,
            pending_queue: VecDeque::new(),
            library: BatchLibrary::default(),
            history: BatchHistory::default(),
            store: None,
            history_filter: None,
            history_open: None,
            history_host: None,
            history_host_query: String::new(),
            history_failed_only: false,
            history_detail: None,
            library_confirm: None,
            library_selected: 0,
            history_selected: 0,
            run_host_filter: None,
        }
    }

    /// Rewrites the run's step times to fixed offsets, for a capture (R2).
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn normalize_times_for_capture(&mut self) {
        if let Some(run) = self.active.as_mut() {
            run.normalize_times_for_capture();
        }
    }

    /// The scope the targets were taken from.
    #[must_use]
    pub fn scope(&self) -> SelectionScope {
        self.scope
    }

    /// The frozen targets of this preview.
    #[must_use]
    pub fn targets(&self) -> &[BatchTarget] {
        &self.targets
    }

    /// How many hosts the task would run on: the number the preview promises.
    #[must_use]
    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    /// The hosts that could not be included, with the reason.
    #[must_use]
    pub fn refused(&self) -> &[(String, String)] {
        &self.refused
    }

    /// The command fields, in the order the steps will run.
    #[must_use]
    pub fn steps(&self) -> &[Entity<TextArea>] {
        &self.steps
    }

    /// Pending tasks queued behind the active batch run (R8).
    #[must_use]
    pub fn queued_runs(&self) -> &VecDeque<BatchTask> {
        &self.pending_queue
    }

    /// Validates and queues a confirmed task to run as soon as the current active run ends (R8).
    ///
    /// # Errors
    ///
    /// Returns [`ConfirmRefusal::Definition`] if the task definition is invalid.
    pub fn enqueue_task(
        &mut self,
        task: BatchTask,
        from_editor: bool,
    ) -> Result<usize, ConfirmRefusal> {
        let confirmed = match task.confirm(remote::now_unix()) {
            Ok(confirmed) => confirmed,
            Err(problem) => {
                self.problem = Some(problem.to_string());
                return Err(ConfirmRefusal::Definition(problem));
            }
        };
        if from_editor {
            self.save_task(&confirmed);
        }
        self.pending_queue.push_back(confirmed.task().clone());
        self.problem = None;
        self.review = None;
        Ok(self.pending_queue.len())
    }

    /// Removes a queued run by 0-based queue index.
    pub fn remove_queued(&mut self, index: usize) -> Option<BatchTask> {
        self.pending_queue.remove(index)
    }

    /// Pops the next queued batch task when the active run finishes.
    pub fn pop_next_queued(&mut self) -> Option<BatchTask> {
        self.pending_queue.pop_front()
    }

    /// The concurrency field, present while the preview is open.
    #[must_use]
    pub fn concurrency(&self) -> Option<&Entity<TextField>> {
        self.concurrency.as_ref()
    }

    /// The name field, present while the preview is open.
    #[must_use]
    pub fn name(&self) -> Option<&Entity<TextField>> {
        self.name.as_ref()
    }

    /// What a failure does to the rest of the task.
    #[must_use]
    pub fn on_failure(&self) -> FailurePolicy {
        self.on_failure
    }

    /// Why the preview or the run could not do what was asked.
    #[must_use]
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// A sentence about this task that is not a problem, such as "this is a retry".
    #[must_use]
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// The run this window is driving, whatever surface is on screen.
    #[must_use]
    pub fn run(&self) -> Option<&BatchRunPage> {
        self.active.as_ref()
    }

    /// Whether the runner is still alive, whatever surface is on screen.
    ///
    /// This is the run's own lifetime, not the view's: the poll keeps going while the
    /// user is in the library or the history, so leaving the run page does not stop
    /// the run and does not lose the events it reported meanwhile.
    #[must_use]
    pub fn is_watching(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|page| page.runner.is_some() && !page.finished)
    }

    /// Opens the preview for a snapshot of targets.
    ///
    /// The targets are the ones the caller already resolved from the book and the
    /// selection, so the snapshot is taken once, when the preview opens, and an edit to
    /// a host or a group afterwards cannot change what this preview shows. The commands
    /// start with one empty step: a task with no step is refused by the model, and the
    /// field is where the user has to answer it.
    pub fn open_preview(
        &mut self,
        cx: &mut Context<ShelluneView>,
        scope: SelectionScope,
        targets: Vec<BatchTarget>,
        refused: Vec<(String, String)>,
        store: Option<BatchStore>,
    ) {
        self.before_retry = None;
        let ux = copy::ux();
        self.scope = scope;
        self.candidates = targets.clone();
        self.targets = targets;
        self.current_results.clear();
        self.explicit_selection = false;
        self.template_targets.clear();
        self.template_browser = None;
        self.selected_only = false;
        self.refused = refused;
        self.on_failure = FailurePolicy::default();
        self.problem = None;
        self.note = None;
        self.retry_of = None;
        // A new definition is its own task: only editing a saved one keeps an id.
        self.task_id = BatchTaskId::new();
        // The run this window is driving is not the editor's business: it keeps going
        // and keeps its page.
        self.view = BatchCenterView::Editor;
        self.store = store;
        self.templates_open = false;
        self.steps.clear();
        self.operations.clear();
        self.review = None;
        self.add_step_quietly(cx, ux.batch_step_placeholder);
        self.concurrency = Some(cx.new(|cx| {
            TextField::with_text("", shellune_core::DEFAULT_BATCH_CONCURRENCY.to_string(), cx)
        }));
        self.name = Some(cx.new(|cx| TextField::new(ux.batch_name_placeholder, cx)));
    }

    /// Opens the preview for the work a finished run still owes.
    ///
    /// The task comes from [BatchTask::retry_after], so it holds exactly the hosts that
    /// did not succeed and, per host, only the steps that did not already succeed. It
    /// is a new task, not a rollback: it goes through the preview and a confirmation
    /// like any other.
    ///
    /// # Errors
    ///
    /// Returns the model's refusal, which is [BatchProblem::NothingToRetry] when every
    /// host and every step already succeeded.
    pub fn open_retry(
        &mut self,
        cx: &mut Context<ShelluneView>,
        run: &BatchRun,
    ) -> Result<(), BatchProblem> {
        let task = BatchTask::retry_after(run)?;
        self.pause_draft();
        self.template_targets.clear();
        let ux = copy::ux();
        self.view = BatchCenterView::Editor;
        self.scope = SelectionScope::CurrentResults;
        self.targets = task.targets().to_vec();
        self.candidates.clone_from(&self.targets);
        self.current_results.clear();
        self.explicit_selection = true;
        self.selected_only = false;
        self.refused = Vec::new();
        self.on_failure = task.on_failure();
        self.problem = None;
        self.note = Some(ux.batch_retry_note.to_owned());
        self.retry_of = task.retry_of();
        // The retry is a new definition: it is confirmed again before anything runs.
        self.task_id = task.id();
        self.steps.clear();
        self.operations.clear();
        self.review = None;
        for step in task.steps() {
            self.append_step(step, cx);
        }
        if self.steps.is_empty() {
            self.add_step_quietly(cx, ux.batch_step_placeholder);
        }
        let concurrency = task.concurrency();
        self.concurrency =
            Some(cx.new(move |cx| TextField::with_text("", concurrency.to_string(), cx)));
        let name = task.name().unwrap_or_default().to_owned();
        self.name = Some(
            cx.new(move |cx| TextField::with_text(ux.batch_name_placeholder, name.clone(), cx)),
        );
        Ok(())
    }

    /// Puts the task centre away, without touching what it does not own.
    ///
    /// This is the dismissal of the surface - the dialog's close button and escape - so a
    /// run that is still going is refused: the page is the only place its state is
    /// visible, and dismissal is not a reason to end a run. A finished run is kept in
    /// the history by the store, which is why the page can then be dropped.
    ///
    /// Leaving for another part of the application is [Self::hide], not this: it keeps
    /// the run and its page, which is what R13 asks for.
    pub fn close(&mut self) -> bool {
        if self.is_watching() {
            return false;
        }
        self.before_retry = None;
        self.template_browser = None;
        self.view = BatchCenterView::Closed;
        self.problem = None;
        self.note = None;
        self.steps.clear();
        self.operations.clear();
        self.review = None;
        self.concurrency = None;
        self.name = None;
        self.retry_of = None;
        self.targets.clear();
        self.candidates.clear();
        self.current_results.clear();
        self.template_targets.clear();
        self.active = None;
        self.store = None;
        self.refused.clear();
        // A question about deleting a saved task and the detail of a stored run belong
        // to the surfaces that were on screen; dismissal takes them with it, so the next
        // opening starts from the lists and not from a half-asked question.
        self.library_confirm = None;
        self.history_open = None;
        self.history_host = None;
        self.history_detail = None;
        true
    }

    fn append_step(&mut self, step: &BatchStep, cx: &mut Context<ShelluneView>) {
        let field = new_batch_step_area(step.command(), copy::ux().batch_step_placeholder, cx);
        if let Some(operation) = step.operation() {
            self.operations.insert(field.entity_id(), operation);
        }
        self.steps.push(field);
    }

    pub(crate) fn operation(&self, index: usize) -> Option<MaintenanceStep> {
        self.operations
            .get(&self.steps.get(index)?.entity_id())
            .copied()
    }

    pub(crate) fn maintenance(&self) -> bool {
        !self.operations.is_empty()
    }

    pub(crate) fn add_maintenance(
        &mut self,
        steps: &[MaintenanceStep],
        cx: &mut Context<ShelluneView>,
    ) {
        let blank = self.steps.len() == 1 && self.steps[0].read(cx).text().trim().is_empty();
        let replace = self.maintenance();
        let count =
            self.steps.len() - usize::from(blank) - if replace { self.operations.len() } else { 0 }
                + steps.len();
        if count > shellune_core::MAX_BATCH_STEPS {
            self.problem = Some(
                BatchProblem::TooManySteps {
                    max: shellune_core::MAX_BATCH_STEPS,
                    found: count,
                }
                .to_string(),
            );
            return;
        }
        if blank {
            self.steps.clear();
        }
        let insertion = (0..self.steps.len())
            .find(|&at| self.operation(at).is_some())
            .unwrap_or(self.steps.len());
        if replace {
            self.steps
                .retain(|field| !self.operations.contains_key(&field.entity_id()));
            self.operations.clear();
        } else {
            self.on_failure = FailurePolicy::StopAfterFailure;
            if let Some(field) = &self.concurrency {
                field.update(cx, |field, cx| field.set_text("1", cx));
            }
        }
        for &kind in steps {
            self.append_step(&BatchStep::maintenance(kind), cx);
        }
        self.steps[insertion..].rotate_right(steps.len());
        self.problem = None;
    }

    pub(crate) fn remove_operation(&mut self, index: usize, cx: &mut Context<ShelluneView>) {
        if self.operation(index).is_none() {
            return;
        }
        if self.steps.len() == 1 {
            self.add_step_quietly(cx, copy::ux().batch_step_placeholder);
        }
        let _ = self.remove_step(index);
    }

    pub(crate) fn set_reboot(
        &mut self,
        kind: Option<MaintenanceStep>,
        cx: &mut Context<ShelluneView>,
    ) {
        if let Some(index) = self.steps.iter().position(|field| {
            self.operations
                .get(&field.entity_id())
                .is_some_and(|op| op.reboots())
        }) {
            // Personal templates can include multiple restart steps. The policy
            // applies to the entire task, preserving the first restart position.
            self.steps.retain(|field| {
                let id = field.entity_id();
                if self.operations.get(&id).is_some_and(|op| op.reboots()) {
                    self.operations.remove(&id);
                    return false;
                }
                true
            });
            if let Some(kind) = kind {
                self.append_step(&BatchStep::maintenance(kind), cx);
                let step = self.steps.pop().expect("appended step");
                self.steps.insert(index, step);
            } else if self.steps.is_empty() {
                self.add_step_quietly(cx, copy::ux().batch_step_placeholder);
            }
        } else if let Some(kind) = kind {
            let verify = (0..self.steps.len())
                .find(|&at| self.operation(at) == Some(MaintenanceStep::Verify));
            let count = self.steps.len();
            if count >= shellune_core::MAX_BATCH_STEPS {
                self.problem = Some(
                    BatchProblem::TooManySteps {
                        max: shellune_core::MAX_BATCH_STEPS,
                        found: count + 1,
                    }
                    .to_string(),
                );
                return;
            }
            self.append_step(&BatchStep::maintenance(kind), cx);
            self.problem = None;
            if let Some(index) = verify {
                let step = self.steps.pop().expect("appended step");
                self.steps.insert(index, step);
            }
        }
    }

    fn add_step_quietly(&mut self, cx: &mut Context<ShelluneView>, placeholder: &'static str) {
        self.steps.push(new_batch_step_area("", placeholder, cx));
    }

    /// Adds one more command step.
    ///
    /// # Errors
    ///
    /// Nothing is added past [shellune_core::MAX_BATCH_STEPS]; the reason is recorded so
    /// the page can say why the button stopped working.
    pub fn add_step(&mut self, cx: &mut Context<ShelluneView>) -> Result<(), BatchProblem> {
        let ux = copy::ux();
        if self.steps.len() >= shellune_core::MAX_BATCH_STEPS {
            let problem = BatchProblem::TooManySteps {
                max: shellune_core::MAX_BATCH_STEPS,
                found: self.steps.len() + 1,
            };
            self.problem = Some(problem.to_string());
            return Err(problem);
        }
        self.add_step_quietly(cx, ux.batch_step_placeholder);
        self.problem = None;
        Ok(())
    }

    /// Removes one command step.
    ///
    /// # Errors
    ///
    /// The last step cannot be removed: a task with no step has nothing to run, and the
    /// preview would only have to refuse it.
    pub fn remove_step(&mut self, index: usize) -> Result<(), BatchProblem> {
        if self.steps.len() <= 1 || index >= self.steps.len() {
            self.problem = Some(BatchProblem::NoSteps.to_string());
            return Err(BatchProblem::NoSteps);
        }
        let removed = self.steps.remove(index);
        self.operations.remove(&removed.entity_id());
        self.problem = None;
        Ok(())
    }

    /// Add the book to the frozen preview. Existing saved targets take precedence
    /// over any changes to the original host. Retries never gain new candidates.
    pub fn set_candidates(
        &mut self,
        mut all: Vec<BatchTarget>,
        current: HashSet<HostId>,
        explicit: bool,
        saved: bool,
    ) {
        if self.is_retry() {
            return;
        }
        if saved {
            let frozen: HashSet<_> = self.targets.iter().map(BatchTarget::host_id).collect();
            all.retain(|t| !frozen.contains(&t.host_id()));
            self.candidates.extend(all);
            self.scope = SelectionScope::AllHosts;
        } else {
            self.candidates = all;
        }
        self.template_targets.clear();
        if explicit && !saved {
            self.template_targets
                .extend(self.targets.iter().map(BatchTarget::host_id));
        }
        self.current_results = current;
        self.explicit_selection = explicit;
    }

    /// Retry rows have per-host starting steps that a new snapshot would lose.
    pub fn is_retry(&self) -> bool {
        self.retry_of.is_some() || self.candidates.iter().any(|target| target.starts_at() > 0)
    }

    pub fn candidates(&self) -> &[BatchTarget] {
        &self.candidates
    }

    pub fn selected_only(&self) -> bool {
        self.selected_only
    }

    pub fn toggle_selected_only(&mut self) {
        self.selected_only = !self.selected_only;
    }

    pub fn scope_count(&self, scope: SelectionScope) -> usize {
        if scope == SelectionScope::AllHosts {
            self.candidates.len()
        } else {
            self.candidates
                .iter()
                .filter(|t| self.current_results.contains(&t.host_id()))
                .count()
        }
    }

    /// Untouched implicit selections follow the scope. Once a person picks hosts,
    /// broadening the scope only adds candidates, never execution targets.
    pub fn set_scope(&mut self, scope: SelectionScope) {
        if self.is_retry() || scope == self.scope {
            return;
        }
        self.scope = scope;
        if self.explicit_selection {
            self.targets.retain(|t| {
                scope == SelectionScope::AllHosts || self.current_results.contains(&t.host_id())
            });
        } else {
            self.targets = self
                .candidates
                .iter()
                .filter(|t| {
                    scope == SelectionScope::AllHosts || self.current_results.contains(&t.host_id())
                })
                .cloned()
                .collect();
        }
        self.problem = None;
    }

    /// Indices in the complete snapshot, paired with the checkbox state.
    pub fn visible_targets(&self, query: &str) -> Vec<(usize, bool)> {
        let selected: HashSet<_> = self.targets.iter().map(BatchTarget::host_id).collect();
        let needle = query.trim().to_lowercase();
        let all = self.scope == SelectionScope::AllHosts || self.is_retry();
        self.candidates
            .iter()
            .enumerate()
            .filter_map(|(i, target)| {
                let id = target.host_id();
                let checked = selected.contains(&id);
                if (!all && !self.current_results.contains(&id)) || (self.selected_only && !checked)
                {
                    return None;
                }
                (needle.is_empty()
                    || target.label().to_lowercase().contains(&needle)
                    || target.destination().to_lowercase().contains(&needle))
                .then_some((i, checked))
            })
            .collect()
    }

    pub fn toggle_target(&mut self, id: HostId) {
        if let Some(i) = self.targets.iter().position(|t| t.host_id() == id) {
            self.targets.remove(i);
            self.template_targets.remove(&id);
        } else if let Some(t) = self.candidates.iter().find(|t| t.host_id() == id) {
            self.targets.push(t.clone());
            self.template_targets.insert(id);
        }
        self.explicit_selection = true;
        self.problem = None;
    }

    pub fn select_matching(&mut self, query: &str) {
        for (index, checked) in self.visible_targets(query) {
            self.template_targets
                .insert(self.candidates[index].host_id());
            if !checked {
                self.targets.push(self.candidates[index].clone());
            }
        }
        self.explicit_selection = true;
        self.problem = None;
    }

    pub fn clear_targets(&mut self) {
        self.template_targets.clear();
        self.explicit_selection = true;
        self.selected_only = false;
        self.targets.clear();
        self.problem = None;
    }

    pub(crate) fn template_targets(&self) -> impl Iterator<Item = &BatchTarget> {
        self.targets
            .iter()
            .filter(|t| self.template_targets.contains(&t.host_id()))
    }

    /// Commit an already validated preview as one change. Never carry over
    /// implicit scope, confirmation, or any reference to the template.
    pub(crate) fn apply_template(
        &mut self,
        steps: &[BatchStep],
        concurrency: u32,
        policy: FailurePolicy,
        cx: &mut Context<ShelluneView>,
    ) {
        self.targets
            .retain(|t| self.template_targets.contains(&t.host_id()));
        self.explicit_selection = true;
        self.selected_only = false;
        self.steps.clear();
        self.operations.clear();
        for step in steps {
            self.append_step(step, cx);
        }
        self.concurrency = Some(cx.new(|cx| TextField::with_text("", concurrency.to_string(), cx)));
        self.on_failure = policy;
        self.review = None;
        self.problem = None;
        self.note = None;
        self.show_builtin_commands = false;
        self.templates_open = false;
    }

    /// Sets what a failure does to the rest of the task.
    pub fn set_on_failure(&mut self, policy: FailurePolicy) {
        self.on_failure = policy;
    }

    /// The commands as typed, in order.
    #[must_use]
    pub fn commands(&self, cx: &App) -> Vec<String> {
        self.steps
            .iter()
            .map(|field| field.read(cx).text().to_owned())
            .collect()
    }

    /// The task this preview describes, built and validated by the domain.
    ///
    /// Nothing is confirmed here and nothing is started: the model is asked whether this
    /// task is runnable, and its sentence is the one the page shows.
    ///
    /// # Errors
    ///
    /// Returns the first [BatchProblem] the task has, such as an empty command with its
    /// one-based step number.
    pub fn candidate(&self, cx: &App) -> Result<BatchTask, BatchProblem> {
        let mut steps = BatchTask::steps_from_commands(self.commands(cx))?;
        for (index, step) in steps.iter_mut().enumerate() {
            if let Some(operation) = self.operation(index) {
                *step = BatchStep::maintenance(operation);
            }
        }
        let concurrency = self.concurrency_value(cx)?;
        // The identity is the editor's, not a fresh one: editing a saved task and
        // confirming or saving it again must stay that task.
        let mut task =
            BatchTask::new(steps, self.targets.clone(), concurrency)?.with_id(self.task_id);
        if let Some(origin) = self.retry_of {
            task = task.with_retry_origin(origin);
        }
        task.set_failure_policy(self.on_failure);
        let name = self
            .name
            .as_ref()
            .map(|field| field.read(cx).text().trim().to_owned())
            .filter(|text| !text.is_empty());
        if let Some(name) = name {
            task.set_name(Some(name));
        }
        Ok(task)
    }

    /// The concurrency as typed, refused rather than guessed when it is not a number.
    ///
    /// # Errors
    ///
    /// Returns [BatchProblem::ConcurrencyOutOfRange] for text that is not a number in
    /// 1 to MAX_BATCH_CONCURRENCY; the field keeps what was typed.
    pub fn concurrency_value(&self, cx: &App) -> Result<u32, BatchProblem> {
        let text = self
            .concurrency
            .as_ref()
            .map(|field| field.read(cx).text().trim().to_owned())
            .unwrap_or_default();
        let found = text.parse::<u32>().unwrap_or(0);
        match found {
            1..=shellune_core::MAX_BATCH_CONCURRENCY => Ok(found),
            _ => Err(BatchProblem::ConcurrencyOutOfRange {
                max: shellune_core::MAX_BATCH_CONCURRENCY,
                found,
            }),
        }
    }

    /// The refusal a second confirmation gets because this window is still driving a run.
    ///
    /// One window drives one run: starting another would replace the page and stop
    /// polling the run already under way. The view asks this before it offers the button,
    /// and a test asks it without a window.
    pub fn second_run_refusal(&self) -> Option<ConfirmRefusal> {
        self.is_watching().then_some(ConfirmRefusal::RunInProgress)
    }

    pub(crate) fn has_command_draft(&self, cx: &App) -> bool {
        self.steps
            .iter()
            .any(|field| !field.read(cx).text().trim().is_empty())
            || self
                .name
                .as_ref()
                .is_some_and(|field| !field.read(cx).text().trim().is_empty())
    }

    pub(crate) fn check_task(&self, cx: &App) -> Result<BatchTask, BatchProblem> {
        let steps =
            [MaintenanceStep::Inspect, MaintenanceStep::Preview].map(BatchStep::maintenance);
        BatchTask::new(
            steps.into(),
            self.targets.clone(),
            self.concurrency_value(cx)?,
        )
    }

    pub(crate) fn toggle_upgrade(&mut self, id: HostId) {
        if let Some(page) = self.active.as_mut()
            && page.is_finished()
            && page.update_summary(id).is_some_and(|s| s.count > 0)
            && !page.upgrade_selection.insert(id)
        {
            page.upgrade_selection.remove(&id);
        }
    }

    pub(crate) fn review_upgrade(&mut self) {
        let Some(page) = self.active.as_ref().filter(|p| p.is_finished()) else {
            return;
        };
        let targets = page
            .run
            .task()
            .targets()
            .iter()
            .filter(|t| {
                page.upgrade_selection.contains(&t.host_id())
                    && page
                        .update_summary(t.host_id())
                        .is_some_and(|s| s.count > 0)
            })
            .cloned()
            .map(|target| target.with_start_step(0))
            .collect();
        let steps = [
            MaintenanceStep::Inspect,
            MaintenanceStep::Upgrade,
            MaintenanceStep::Verify,
        ]
        .map(BatchStep::maintenance);
        if let Ok(mut task) = BatchTask::new(steps.into(), targets, 1) {
            task.set_failure_policy(FailurePolicy::StopAfterFailure);
            self.show_builtin_commands = false;
            self.review = Some(task);
        }
    }

    /// Confirms the task and starts the run.
    ///
    /// This is the only place in the task centre that can create a session, and it can
    /// only do so through a [ConfirmedBatch]: the definition is validated, frozen and
    /// then handed to a real [BatchRunner] with the caller's factory.
    ///
    /// One window drives one run. A second confirmation while a run is still going is
    /// refused rather than accepted by silently replacing the page, because replacing it
    /// would stop polling the run that is already under way. The run that is going can be
    /// hidden with [Self::hide] and returned to through [Self::show_active_run].
    ///
    /// # Errors
    ///
    /// Returns [ConfirmRefusal::RunInProgress] when this window is still driving a run,
    /// and [ConfirmRefusal::Definition] for the problem the definition has. Either way the
    /// preview stays open and nothing is started.
    pub fn confirm(
        &mut self,
        cx: &mut Context<ShelluneView>,
        factory: Arc<dyn TransportFactory>,
    ) -> Result<(), ConfirmRefusal> {
        if let Some(refusal) = self.second_run_refusal() {
            self.problem = Some(refusal.to_string());
            return Err(refusal);
        }
        let task = match self.candidate(cx) {
            Ok(task) => task,
            Err(problem) => {
                self.problem = Some(problem.to_string());
                return Err(ConfirmRefusal::Definition(problem));
            }
        };
        self.start_task(task, factory, true)
    }

    pub(crate) fn start_task(
        &mut self,
        task: BatchTask,
        factory: Arc<dyn TransportFactory>,
        from_editor: bool,
    ) -> Result<(), ConfirmRefusal> {
        if let Some(refusal) = self.second_run_refusal() {
            self.problem = Some(refusal.to_string());
            return Err(refusal);
        }
        let confirmed = match task.confirm(remote::now_unix()) {
            Ok(confirmed) => confirmed,
            Err(problem) => {
                self.problem = Some(problem.to_string());
                return Err(ConfirmRefusal::Definition(problem));
            }
        };
        if from_editor {
            self.save_task(&confirmed);
        }
        let run = BatchRun::planned(&confirmed, BatchRunId::new(), remote::now_unix());
        let runner = BatchRunner::start(
            confirmed.clone(),
            factory,
            RunnerOptions::from_task(&confirmed),
        );
        self.problem = None;
        self.view = BatchCenterView::ActiveRun;
        self.run_host_filter = None;
        self.review = None;
        if from_editor {
            self.steps.clear();
            self.operations.clear();
            self.concurrency = None;
            self.name = None;
            self.restore_draft();
        }
        self.active = Some(BatchRunPage::new(confirmed, run, runner));
        Ok(())
    }

    /// Keeps the definition, so the task can be run again after a restart.
    ///
    /// A failure here is said on the page and does not stop the run: the file is a
    /// convenience, and a task that cannot be saved is still a task the user confirmed.
    fn save_task(&mut self, confirmed: &ConfirmedBatch) {
        if self.store.is_none() {
            self.library.keep(confirmed.task().clone());
            return;
        }
        if let Err(reason) = self.store_draft(confirmed.task().clone()) {
            self.note = Some(format!("{}: {reason}", copy::ux().batch_save_failed));
        }
    }

    /// Takes what the runner has reported, and ends the run when it is over.
    ///
    /// This is not gated on the surface being drawn: the poll belongs to the run, so
    /// the events a runner produced while the user was in the library or the history
    /// are folded into the same page, and coming back shows what happened meanwhile.
    ///
    /// Returns whether the caller should keep polling: a run that is still going, or one
    /// whose last events have not been read yet, keeps the centre watching.
    pub fn pump(&mut self) -> bool {
        let Some(page) = self.active.as_mut() else {
            return false;
        };
        let mut events = page.take_events();
        let mut finished = false;
        if page.runner_finished() {
            // The coordinator thread has ended, so its queue holds the last events and
            // nothing else will arrive: joining is what ends the thread.
            if let Some(runner) = page.take_runner() {
                events.extend(runner.join());
                finished = true;
            }
        }
        page.apply(&events, self.store.as_ref());
        if finished && !page.finished {
            page.finished = true;
            // The run is over, so its summary is what the history will read. A summary
            // that cannot be written is said on the page the same way a log line that
            // cannot be appended is: the run's own result is not bent to hide the
            // storage failure, and a run that will be missing from the history says so
            // instead of disappearing from it silently.
            if let Some(store) = self.store.as_ref()
                && let Err(error) = store.save_run(&page.run)
            {
                // What failed is the run record, not the task definition: the two writes
                // go to different files and a reader has to know which one is missing.
                page.problem = Some(format!("{}: {error}", copy::ux().batch_run_save_failed));
            }
        }
        self.is_watching()
    }

    /// Stops starting new steps, leaving a running command alone.
    pub fn pause(&mut self) {
        if let Some(runner) = self.active.as_ref().and_then(BatchRunPage::runner) {
            runner.pause();
        }
    }

    /// Continues a paused run from the step it was left at.
    pub fn resume(&mut self) {
        if let Some(runner) = self.active.as_ref().and_then(BatchRunPage::runner) {
            runner.resume();
        }
    }

    /// Asks the run to stop.
    ///
    /// The run is reported as cancelling at once and as cancelled only after every
    /// running command has really ended, which is the difference the page shows.
    pub fn cancel(&mut self) {
        if let Some(runner) = self.active.as_ref().and_then(BatchRunPage::runner) {
            runner.cancel();
        }
    }

    /// Answers the question one host is waiting on.
    ///
    /// Returns whether that host was really asking, so a trust record is only written for
    /// an answer that was used.
    pub fn answer_trust(&mut self, host: HostId, accept: bool) -> bool {
        match self.active.as_ref().and_then(BatchRunPage::runner) {
            Some(runner) => runner.answer_trust(host, accept),
            None => false,
        }
    }

    /// Drop the old controls immediately after the runner accepts a response.
    /// A new prompt for the same host will be installed by its own event.
    pub(crate) fn retire_answered_question(&mut self, host: HostId) {
        if let Some(page) = self.active.as_mut() {
            page.questions.remove(&host);
        }
    }

    pub(crate) fn confirm_changed_key(&self, host: HostId, label: &str, fingerprint: &str) -> bool {
        self.active
            .as_ref()
            .and_then(BatchRunPage::runner)
            .is_some_and(|runner| runner.confirm_changed_key(host, label, fingerprint))
    }

    /// A click on the already selected row is a choice too.
    pub fn select_host(&mut self, host: HostId) {
        if let Some(page) = self.active.as_mut()
            && page.run.host(host).is_some()
        {
            page.selected = Some(host);
            page.inspected = true;
        }
    }

    pub(crate) fn keep_run_selection(&mut self) {
        if let Some(page) = self.active.as_mut() {
            page.inspected = true;
        }
    }

    /// Current host filter on the active run page.
    #[must_use]
    pub fn run_host_filter(&self) -> Option<BatchHostFilter> {
        self.run_host_filter
    }

    /// Apply both constraints together. Keeping two independent selection passes
    /// could briefly point Copy at a host outside the search.
    pub(crate) fn filter_run_hosts(
        &mut self,
        filter: Option<BatchHostFilter>,
        query: &str,
    ) -> Option<usize> {
        self.keep_run_selection();
        self.run_host_filter = filter;
        self.align_run_host(query)
    }

    /// Return the row to reveal in the virtual list. An empty result has no output.
    pub(crate) fn align_run_host(&mut self, query: &str) -> Option<usize> {
        let page = self.active.as_mut()?;
        if !query.trim().is_empty() {
            page.inspected = true;
        }
        let visible = page.matching_hosts(self.run_host_filter, query);
        if let Some(index) = visible
            .iter()
            .position(|host| Some(host.target().host_id()) == page.selected)
        {
            return Some(index);
        }
        page.selected = visible.first().map(|host| host.target().host_id());
        page.selected.map(|_| 0)
    }

    /// Show the first failed host in target order once, after the last event.
    /// Do not move the selection while a command is running or a user is reading.
    pub(crate) fn show_unattended_failure(&mut self) -> Option<usize> {
        let page = self.active.as_mut()?;
        if !page.finished || page.inspected || self.run_host_filter.is_some() {
            return None;
        }
        let index = page
            .run
            .hosts()
            .iter()
            .position(|host| BatchHostFilter::Failed.matches(host.state()))?;
        page.selected = Some(page.run.hosts()[index].target().host_id());
        Some(index)
    }

    /// Steps the selected host across the combined filter and search results.
    pub fn step_run_host_filtered(&mut self, delta: isize, query: &str) -> Option<usize> {
        let page = self.active.as_mut()?;
        let hosts = page.matching_hosts(self.run_host_filter, query);
        if hosts.is_empty() {
            return None;
        }
        let at = hosts
            .iter()
            .position(|host| Some(host.target().host_id()) == page.selected)
            .unwrap_or_default();
        let next = crate::app::palette::step(at, delta, hosts.len());
        page.selected = Some(hosts[next].target().host_id());
        page.inspected = true;
        Some(next)
    }

    /// Derive the detail selection from the historical targets, never the current host book.
    /// The task list query stays untouched when a host constraint is cleared.
    pub(crate) fn filter_stored_hosts(&mut self, query: &str, failed_only: bool) {
        self.history_host_query = query.trim().to_lowercase();
        self.history_failed_only = failed_only;
        let Some(run) = self.stored_summary() else {
            return;
        };
        let mut candidates = run.hosts().iter().filter(|h| self.includes_stored_host(h));
        let first = candidates.next();
        let selected = first
            .filter(|h| BatchHostFilter::Failed.matches(h.state()))
            .or_else(|| candidates.find(|h| BatchHostFilter::Failed.matches(h.state())))
            .or(first)
            .map(|h| h.target().host_id());
        self.history_host = None;
        self.history_detail = None;
        self.problem = None;
        if let Some(host) = selected
            && let Err(error) = self.open_stored_host(host)
        {
            self.problem = Some(error);
        }
    }

    pub(crate) fn includes_stored_host(&self, host: &shellune_core::HostRun) -> bool {
        (!self.history_failed_only || BatchHostFilter::Failed.matches(host.state()))
            && (self.history_host_query.is_empty()
                || matches_stored_target(host.target(), &self.history_host_query))
    }

    pub(crate) fn stored_rows(&self) -> Vec<usize> {
        self.stored_summary().map_or_else(Vec::new, |run| {
            run.hosts()
                .iter()
                .enumerate()
                .filter_map(|(i, h)| self.includes_stored_host(h).then_some(i))
                .collect()
        })
    }

    /// Returns the next matching host and its position in the filtered list.
    pub fn next_stored_host_index(&self, delta: isize) -> Option<(HostId, usize)> {
        let run = self.stored_summary()?;
        let ids: Vec<HostId> = run
            .hosts()
            .iter()
            .filter(|host| self.includes_stored_host(host))
            .map(|host| host.target().host_id())
            .collect();
        if ids.is_empty() {
            return None;
        }
        let at = self
            .history_host
            .and_then(|sel| ids.iter().position(|id| *id == sel))
            .unwrap_or(0);
        let next = crate::app::palette::step(at, delta, ids.len());
        Some((ids[next], next))
    }

    /// Saved tasks matching a case-insensitive keyword on name or step commands.
    #[must_use]
    pub fn library_filtered(&self, query: &str) -> Vec<&BatchTask> {
        let needle = query.trim().to_lowercase();
        self.library
            .tasks()
            .iter()
            .filter(|task| {
                needle.is_empty()
                    || task
                        .name()
                        .is_some_and(|name| name.to_lowercase().contains(&needle))
                    || task
                        .steps()
                        .iter()
                        .any(|step| step.command().to_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Stored runs matching both the active state filter and a case-insensitive keyword.
    #[must_use]
    pub fn history_filtered(&self, query: &str) -> Vec<&HistoryEntry> {
        let needle = query.trim().to_lowercase();
        self.history_visible()
            .into_iter()
            .filter(|entry| {
                needle.is_empty()
                    || entry.id().to_string().to_lowercase().contains(&needle)
                    || entry.summary().is_some_and(|run| {
                        run.hosts()
                            .iter()
                            .any(|host| matches_stored_target(host.target(), &needle))
                    })
                    || entry
                        .summary()
                        .and_then(|run| run.task().name())
                        .is_some_and(|name| name.to_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Records why an action was refused, for the page to show.
    pub fn set_problem(&mut self, problem: impl Into<String>) {
        self.problem = Some(problem.into());
    }

    pub(crate) fn clear_problem(&mut self) {
        self.problem = None;
    }
}

fn matches_stored_target(target: &BatchTarget, needle: &str) -> bool {
    target.label().to_lowercase().contains(needle)
        || target.address().to_lowercase().contains(needle)
}

impl Default for BatchCenter {
    fn default() -> Self {
        Self::new()
    }
}

/// The surfaces and actions the task centre owns beyond the run dialog.
///
/// The library, the history and the switch between the four surfaces are named here
/// because the model owns them: saving a draft, re-editing a saved task, retrying a
/// stored run and rebuilding one host's output all have semantics that a view must not
/// re-invent. The tests in this module drive them without a window; the task centre
/// view calls them next, which is why the names are kept even while the overlay still
/// draws only the preview and the run.
#[allow(dead_code)]
impl BatchCenter {
    /// Which surface of the task centre is on screen.
    #[must_use]
    pub fn view(&self) -> BatchCenterView {
        self.view
    }

    /// Whether the editor is what is on screen.
    #[must_use]
    pub fn is_previewing(&self) -> bool {
        self.view.is_editor()
    }

    /// The run this window is driving and has not finished.
    #[must_use]
    pub fn active_run(&self) -> Option<&BatchRunPage> {
        self.active.as_ref().filter(|page| !page.finished)
    }

    /// Whether this window is driving a run at all.
    #[must_use]
    pub fn has_active_run(&self) -> bool {
        self.active.is_some()
    }

    /// How many hosts of the active run have not reached a final state.
    #[must_use]
    pub fn active_unfinished_hosts(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |page| page.total_hosts() - page.finished_hosts())
    }

    /// The saved definitions.
    #[must_use]
    pub fn library(&self) -> &BatchLibrary {
        &self.library
    }

    /// The stored runs.
    #[must_use]
    pub fn history(&self) -> &BatchHistory {
        &self.history
    }

    /// The identifier the definition in the editor keeps.
    ///
    /// A saved task edited again keeps its id, so saving it replaces that record; a new
    /// definition gets a fresh one, and a run never reuses an earlier run's identity.
    #[must_use]
    pub fn task_id(&self) -> BatchTaskId {
        self.task_id
    }

    /// Shows the saved definitions, reading them from the store.
    ///
    /// Reading starts nothing: a library is a list of definitions, and its targets are
    /// snapshots that were frozen when they were written.
    pub fn show_library(&mut self) {
        self.view = BatchCenterView::Library;
        self.refresh_library();
    }

    /// Shows the stored runs, reading their summaries.
    pub fn show_history(&mut self) {
        self.view = BatchCenterView::History;
        self.refresh_history();
    }

    /// Gives the centre the store the window uses, without opening any surface.
    ///
    /// The library and the history are read from this store, so the task centre can
    /// list what is saved before a preview has ever been opened. Nothing is read here:
    /// the two lists are read by [Self::refresh_library], [Self::refresh_history] and
    /// [Self::recover].
    pub fn attach_store(&mut self, store: BatchStore) {
        self.store = Some(store);
    }

    /// Narrows the stored runs to those that ended in one state, or to every state.
    pub fn set_history_filter(&mut self, filter: Option<RunState>) {
        self.history_filter = filter;
        self.history_open = None;
        self.history_selected = 0;
    }

    /// The state the stored runs are narrowed to, when one is chosen.
    #[must_use]
    pub fn history_filter(&self) -> Option<RunState> {
        self.history_filter
    }

    /// The stored runs the filter keeps, newest first.
    ///
    /// A record that could not be read is kept whatever the filter is: its state is
    /// unknown, and hiding it would turn a damaged file into a missing run.
    #[must_use]
    pub fn history_visible(&self) -> Vec<&HistoryEntry> {
        self.history
            .entries()
            .iter()
            .filter(|entry| match self.history_filter {
                None => true,
                Some(state) => match entry.summary() {
                    Some(run) => run.state() == state,
                    None => true,
                },
            })
            .collect()
    }

    /// Puts the keyboard mark of the saved tasks on one row.
    pub fn select_library_row(&mut self, index: usize) {
        self.library_selected = index;
    }

    /// Which row of the saved tasks the keyboard is on.
    #[must_use]
    pub fn library_selected(&self) -> usize {
        self.library_selected
    }

    /// Puts the keyboard mark of the run list on one row.
    pub fn select_history_row(&mut self, index: usize) {
        self.history_selected = index;
    }

    /// Which row of the run list the keyboard is on.
    #[must_use]
    pub fn history_selected(&self) -> usize {
        self.history_selected
    }

    /// Opens one stored run's detail: its hosts, their steps and the exit statuses.
    ///
    /// Reading the summary starts nothing and replays nothing. The host output is read
    /// only when a host is chosen, so opening a run with thousands of hosts does not
    /// read thousands of logs.
    ///
    /// # Errors
    ///
    /// Returns the reason the run is not in the history, or the reason its summary
    /// could not be read.
    pub fn open_history_entry(&mut self, id: BatchRunId, query: &str) -> Result<(), String> {
        let Some(entry) = self.history.entry(id) else {
            return Err(format!("the stored run {id} is not in the history"));
        };
        if let Some(problem) = entry.problem() {
            return Err(problem.to_owned());
        }
        let needle = query.trim().to_lowercase();
        let by_host = !needle.is_empty()
            && entry.summary().is_some_and(|run| {
                run.hosts()
                    .iter()
                    .any(|host| matches_stored_target(host.target(), &needle))
            });
        self.history_open = Some(id);
        self.filter_stored_hosts(if by_host { query } else { "" }, false);
        Ok(())
    }

    /// Closes the detail of a stored run and goes back to the list.
    pub fn close_history_entry(&mut self) {
        self.problem = None;
        self.history_open = None;
        self.history_host = None;
        self.history_detail = None;
    }

    /// The stored run whose detail is open.
    #[must_use]
    pub fn stored_summary(&self) -> Option<&BatchRun> {
        let id = self.history_open?;
        self.history.entry(id)?.summary()
    }

    /// The stored run whose detail is open, by identity.
    #[must_use]
    pub fn stored_open(&self) -> Option<BatchRunId> {
        self.history_open
    }

    /// Which host of that run has its output on screen.
    #[must_use]
    pub fn stored_host(&self) -> Option<HostId> {
        self.history_host
    }

    /// Reads one host's output and step times from the run's log.
    ///
    /// The read is bounded by [MAX_HISTORY_LOG_BYTES]: the tail of a long log is what a
    /// person asks for, and the page says how many lines it does not hold.
    ///
    /// # Errors
    ///
    /// Returns the reason the log could not be read.
    pub fn open_stored_host(&mut self, host: HostId) -> Result<(), String> {
        let Some(run) = self.history_open else {
            return Err("no stored run is open".to_owned());
        };
        self.history_host = Some(host);
        self.history_detail = None;
        self.problem = None;
        let detail = self.stored_detail(run, host, MAX_HISTORY_LOG_BYTES)?;
        self.history_detail = Some(detail);
        Ok(())
    }

    /// The detail that was read for the host on screen.
    #[must_use]
    pub fn stored_detail_open(&self) -> Option<&StoredDetail> {
        self.history_detail.as_ref()
    }

    /// Asks whether one saved task may be deleted.
    pub fn ask_delete_saved(&mut self, id: BatchTaskId) {
        self.library_confirm = Some(id);
    }

    /// Withdraws the question, so nothing is deleted.
    pub fn cancel_delete_saved(&mut self) {
        self.library_confirm = None;
    }

    /// The saved task waiting for the answer, when one is.
    #[must_use]
    pub fn delete_asked(&self) -> Option<BatchTaskId> {
        self.library_confirm
    }

    /// Forgets the question, after the answer was acted on.
    pub fn clear_delete_asked(&mut self) {
        self.library_confirm = None;
    }

    /// Puts every surface away but keeps the run going.
    ///
    /// This is what leaving for another part of the application does (R13): the runner
    /// keeps its slot in the centre and keeps polling, and the page it writes to - the
    /// selected host, the output kept, the step times - is still there when
    /// [Self::show_active_run] brings it back. [Self::close] is the dismissal of the
    /// surface instead, which is why it can refuse while a run is going.
    ///
    /// Returns whether anything was on screen to put away.
    pub fn hide(&mut self) -> bool {
        if !self.view.is_open() {
            return false;
        }
        self.template_browser = None;
        self.view = BatchCenterView::Closed;
        true
    }

    /// Goes back to the run this window is driving.
    ///
    /// Returns whether there is such a run. The runner was never paused by leaving, so
    /// nothing has to be restarted to come back to it.
    pub fn show_active_run(&mut self) -> bool {
        if self.active.is_none() {
            return false;
        }
        self.view = BatchCenterView::ActiveRun;
        true
    }

    /// Goes back to the definition being edited.
    ///
    /// Returns whether there is one. Unsaved input is still there: the editor is not a
    /// copy taken when the surface was left.
    pub fn show_editor(&mut self) -> bool {
        if self.concurrency.is_none() {
            return false;
        }
        self.view = BatchCenterView::Editor;
        true
    }

    /// Re-reads the saved definitions.
    pub fn refresh_library(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        match store.load_tasks_upgrading() {
            Ok(book) => self.library.adopt(book),
            // A damaged file is reported and the previous list is kept: a corrupt
            // document must not read as "no saved tasks".
            Err(error) => self.library.note(error.to_string()),
        }
    }

    /// Re-reads the stored runs, newest first, bounded to what a list can show.
    ///
    /// One record that cannot be read keeps its identifier and its reason; the rest of
    /// the history is still listed, because one damaged run is not the end of the past.
    pub fn refresh_history(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let ids = match store.list_runs() {
            Ok(ids) => ids,
            Err(error) => {
                self.history.problem = Some(error.to_string());
                return;
            }
        };
        self.history.problem = None;
        self.history.omitted = ids.len().saturating_sub(MAX_HISTORY_RUNS);
        self.history.entries = ids
            .into_iter()
            .take(MAX_HISTORY_RUNS)
            .map(|id| match store.load_run(id) {
                Ok(summary) => HistoryEntry {
                    id,
                    summary: Some(summary),
                    problem: None,
                },
                Err(error) => HistoryEntry {
                    id,
                    summary: None,
                    problem: Some(error.to_string()),
                },
            })
            .collect();
    }

    /// Opens one saved definition in the editor under the identity it was saved with.
    ///
    /// The steps, targets, concurrency, failure policy and name come from the record;
    /// saving it again replaces that record instead of adding a second copy.
    ///
    /// # Errors
    ///
    /// Returns the reason the record is not in the library.
    pub fn edit_saved(
        &mut self,
        cx: &mut Context<ShelluneView>,
        id: BatchTaskId,
    ) -> Result<(), String> {
        let Some(task) = self.library.task(id).cloned() else {
            return Err(self.library_missing_reason(id));
        };
        self.before_retry = None;
        let ux = copy::ux();
        self.view = BatchCenterView::Editor;
        self.task_id = task.id();
        self.scope = SelectionScope::CurrentResults;
        self.targets = task.targets().to_vec();
        self.candidates.clone_from(&self.targets);
        self.current_results.clear();
        self.explicit_selection = true;
        self.selected_only = false;
        self.refused.clear();
        self.on_failure = task.on_failure();
        self.retry_of = task.retry_of();
        self.problem = None;
        self.note = None;
        self.steps.clear();
        self.operations.clear();
        self.review = None;
        for step in task.steps() {
            self.append_step(step, cx);
        }
        if self.steps.is_empty() {
            self.add_step_quietly(cx, ux.batch_step_placeholder);
        }
        let concurrency = task.concurrency();
        self.concurrency =
            Some(cx.new(move |cx| TextField::with_text("", concurrency.to_string(), cx)));
        let name = task.name().unwrap_or_default().to_owned();
        self.name = Some(
            cx.new(move |cx| TextField::with_text(ux.batch_name_placeholder, name.clone(), cx)),
        );
        Ok(())
    }

    /// Saves the definition being edited as a draft, and starts nothing.
    ///
    /// This is the "save without running" path: it writes `tasks.json` and does not take
    /// a transport factory, so no connection can be opened by it. Confirmation is still
    /// [Self::confirm].
    ///
    /// # Errors
    ///
    /// Returns the definition problem or the reason the file could not be written; the
    /// draft stays in the editor either way.
    pub fn save_draft(&mut self, cx: &App) -> Result<BatchTaskId, String> {
        let task = match self.candidate(cx) {
            Ok(task) => task,
            Err(problem) => {
                self.problem = Some(problem.to_string());
                return Err(problem.to_string());
            }
        };
        let id = task.id();
        if let Err(reason) = self.store_draft(task) {
            self.problem = Some(reason.clone());
            return Err(reason);
        }
        self.problem = None;
        Ok(id)
    }

    /// Deletes one saved definition.
    ///
    /// The record is removed from the file first and from the list after, so a write
    /// that fails leaves the library saying what the file still holds.
    ///
    /// # Errors
    ///
    /// Returns the reason the record could not be removed.
    pub fn delete_saved(&mut self, id: BatchTaskId) -> Result<(), String> {
        let Some(store) = self.store.as_ref() else {
            if self.library.forget(id) {
                return Ok(());
            }
            return Err(self.library_missing_reason(id));
        };
        let mut book = store
            .load_tasks_upgrading()
            .map_err(|error| error.to_string())?;
        if !book.remove(id) {
            return Err(self.library_missing_reason(id));
        }
        store.save_tasks(&book).map_err(|error| error.to_string())?;
        self.library.forget(id);
        Ok(())
    }

    /// Moves one step one place earlier, which changes the order they run in.
    ///
    /// # Errors
    ///
    /// Returns [BatchProblem::NoSteps] for the first step, which has nowhere to go.
    pub fn move_step_up(&mut self, index: usize) -> Result<(), BatchProblem> {
        match move_swap(self.steps.len(), index, true) {
            Some((from, to)) => {
                self.steps.swap(from, to);
                self.problem = None;
                Ok(())
            }
            None => {
                let problem = BatchProblem::NoSteps;
                self.problem = Some(problem.to_string());
                Err(problem)
            }
        }
    }

    /// Moves one step one place later, which changes the order they run in.
    ///
    /// # Errors
    ///
    /// Returns [BatchProblem::NoSteps] for the last step, which has nowhere to go.
    pub fn move_step_down(&mut self, index: usize) -> Result<(), BatchProblem> {
        match move_swap(self.steps.len(), index, false) {
            Some((from, to)) => {
                self.steps.swap(from, to);
                self.problem = None;
                Ok(())
            }
            None => {
                let problem = BatchProblem::NoSteps;
                self.problem = Some(problem.to_string());
                Err(problem)
            }
        }
    }

    /// Opens the work a stored run still owes as a new draft.
    ///
    /// The summary is the one the store kept, so a retry after a restart is derived from
    /// what was written down rather than from memory. The draft goes through the editor
    /// and a confirmation like any other; nothing is started here.
    ///
    /// # Errors
    ///
    /// Returns the reason the run is not in the history, or the model's refusal when
    /// every host and step already succeeded.
    pub fn retry_saved(
        &mut self,
        cx: &mut Context<ShelluneView>,
        id: BatchRunId,
    ) -> Result<(), String> {
        let run = self
            .history
            .entry(id)
            .and_then(|entry| entry.summary.clone())
            .or_else(|| {
                self.active
                    .as_ref()
                    .filter(|page| page.run.id() == id)
                    .map(|page| page.run.clone())
            });
        let Some(run) = run else {
            return Err(format!("the stored run {id} could not be read"));
        };
        self.open_retry(cx, &run)
            .map_err(|problem| problem.to_string())
    }

    /// Marks every unfinished stored run as interrupted, the way a restart does.
    ///
    /// The marking is written to the summary and to the log; nothing is replayed and no
    /// runner is created. Returns how many runs were marked.
    pub fn recover(&mut self, at_unix: u64) -> usize {
        let Some(store) = self.store.as_ref() else {
            return 0;
        };
        match store.recover_interrupted(at_unix) {
            Ok(runs) => {
                self.refresh_history();
                runs.len()
            }
            Err(error) => {
                self.history.problem = Some(error.to_string());
                0
            }
        }
    }

    /// One host's output of a stored run, rebuilt from its log within a byte bound.
    ///
    /// The history does not hold every line of every run: the log is read from its end,
    /// bounded by `max_bytes`, and folded into the same bounded [HostOutput] the live
    /// page uses. A log longer than the bound is read at its tail, which
    /// [HostOutput::dropped] does not claim to be the whole run.
    ///
    /// # Errors
    ///
    /// Returns the reason the log could not be read, including a log that is damaged
    /// before the part being read.
    pub fn stored_output(
        &self,
        run: BatchRunId,
        host: HostId,
        max_bytes: usize,
    ) -> Result<HostOutput, String> {
        Ok(self.stored_detail(run, host, max_bytes)?.output)
    }

    /// One host's output and step times of a stored run, read from one bounded tail.
    ///
    /// Both come from the same read because they are in the same log: the output is the
    /// chunks of that host, and the times are the `StepStarted` and `StepFinished`
    /// events of it. A tail that starts after a step had already started leaves that
    /// step's start unknown rather than guessing it, which is why the times are options.
    ///
    /// # Errors
    ///
    /// Returns the reason the log could not be read, including a log that is damaged
    /// before the part being read.
    pub fn stored_detail(
        &self,
        run: BatchRunId,
        host: HostId,
        max_bytes: usize,
    ) -> Result<StoredDetail, String> {
        let Some(store) = self.store.as_ref() else {
            return Err("no batch store is open".to_owned());
        };
        let log = store
            .read_events_tail(run, max_bytes)
            .map_err(|error| error.to_string())?;
        // A truncated final event is recoverable while there are complete
        // events to show. If it is the only event, offer a fresh read instead
        // of claiming the run produced no output.
        if log.tail_ignored() && log.events().is_empty() {
            return Err(copy::ux().batch_history_incomplete_log.to_owned());
        }
        let mut detail = StoredDetail {
            partial: log.head_skipped() || log.tail_ignored(),
            ..StoredDetail::default()
        };
        for event in log.events() {
            match event.kind() {
                BatchEventKind::Output {
                    host: at,
                    stream,
                    chunk,
                    ..
                } if *at == host => detail.output.push(*stream, chunk.as_str()),
                BatchEventKind::StepStarted { host: at, step } if *at == host => {
                    let time = detail.time_mut(*step);
                    time.started = Some(event.at_unix());
                }
                BatchEventKind::StepFinished { host: at, step, .. } if *at == host => {
                    let time = detail.time_mut(*step);
                    time.finished = Some(event.at_unix());
                }
                _ => {}
            }
        }
        detail.steps.sort_by_key(|time| time.step);
        Ok(detail)
    }

    /// Writes one definition into the library and the file.
    fn store_draft(&mut self, task: BatchTask) -> Result<(), String> {
        let Some(store) = self.store.as_ref() else {
            self.library.keep(task);
            return Ok(());
        };
        // A first save starts a book at the current format, and a file the previous
        // build wrote is migrated in place first. A file that is damaged, newer, or
        // holds a task this build would not have written is not replaced, because
        // overwriting it would bury the record of what went wrong.
        let mut book = store
            .load_tasks_upgrading()
            .map_err(|error| error.to_string())?;
        book.insert(task.clone());
        store.save_tasks(&book).map_err(|error| error.to_string())?;
        self.library.keep(task);
        Ok(())
    }

    /// The sentence for a record the library does not hold.
    fn library_missing_reason(&self, id: BatchTaskId) -> String {
        format!("the saved task {id} is not in the library")
    }
}

/// The two positions a step move swaps, or `None` when the step cannot move that way.
///
/// The editor reorders steps by swapping neighbours, so the only rule is which pairs
/// may swap: the first step cannot move up and the last cannot move down. Keeping it in
/// one place means the two directions cannot disagree about the ends.
fn move_swap(len: usize, index: usize, up: bool) -> Option<(usize, usize)> {
    if index >= len || len == 0 {
        return None;
    }
    // The two branches are written out rather than built with `then_some`, because the
    // argument of that call is evaluated eagerly and the first step would underflow.
    if up {
        if index > 0 {
            Some((index - 1, index))
        } else {
            None
        }
    } else if index + 1 < len {
        Some((index, index + 1))
    } else {
        None
    }
}

/// The remembered host passwords one batch run read from the old `host-<uuid>`
/// entries, by host: the window moves them into the vault as one job once the
/// run has ended (R3, ADR-5).
pub type BatchMigrations = Arc<std::sync::Mutex<BTreeMap<HostId, shellune_core::SecretString>>>;

/// Where a run's credentials and saved hosts come from.
///
/// It resolves one target at a time, from the book and the vault copy this window
/// already uses, and it asks for nothing over the network: a missing sign-in is reported
/// for that host, and the other hosts keep going.
///
/// A remembered password comes from the vault the run started with (R2). Only a
/// host the vault holds no record of - one not migrated yet - has its old system
/// store entry read, once per run, on the worker; what was read is collected in
/// [`Self::migrations`] for the window to move into the vault after the run.
pub struct StoredRoutes {
    hosts: Vec<HostConfig>,
    trust: HostTrust,
    secrets: Arc<dyn SecretStore>,
    /// The unlocked vault the run started with, when the window had one: a
    /// target that signs in with a managed key or a shared password resolves
    /// its body from there, exactly as a single connection does (R1).
    vault: Option<shellune_storage::VaultContent>,
    /// Remembered passwords the window holds for the vault but has not saved
    /// yet: they answer before the vault does.
    pending: BTreeMap<HostId, Option<shellune_core::SecretString>>,
    /// Whether a host without a vault record may have its old entry read:
    /// only when the vault the run started with was open, or there is none.
    legacy: bool,
    /// What the old entries answered this run, so a host used as a jump by
    /// several targets is read once.
    legacy_read: std::sync::Mutex<BTreeMap<HostId, Option<shellune_core::SecretString>>>,
    /// Global SSH transport security profile fallback when a host has no per-host override (R2).
    security_profile: shellune_core::SshSecurityProfile,
    /// The passwords read from old entries, for the window to migrate.
    migrations: BatchMigrations,
}

impl StoredRoutes {
    /// The routes a book, a trust file and a credential store describe. Without a
    /// vault ([`Self::with_vault`]) the old entries are read the way a machine with
    /// no vault file does.
    #[must_use]
    pub fn new(book: &HostBook, trust: &HostTrust, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            hosts: book.hosts().to_vec(),
            trust: trust.clone(),
            secrets,
            vault: None,
            pending: BTreeMap::new(),
            legacy: true,
            legacy_read: std::sync::Mutex::new(BTreeMap::new()),
            security_profile: shellune_core::SshSecurityProfile::default(),
            migrations: Arc::default(),
        }
    }

    /// The same routes, with the global SSH transport security profile applied to every
    /// hop that does not define its own per-host override (R2).
    #[must_use]
    pub fn with_security_profile(mut self, profile: shellune_core::SshSecurityProfile) -> Self {
        self.security_profile = profile;
        self
    }

    /// Resolves the effective SSH security profile for one hop (per-host override or global).
    #[must_use]
    pub fn effective_profile_for(&self, host: &HostConfig) -> shellune_core::SshSecurityProfile {
        host.effective_security_profile(self.security_profile)
    }

    /// The same routes, with the vault the run may sign in from.
    #[must_use]
    pub fn with_vault(mut self, vault: Option<shellune_storage::VaultContent>) -> Self {
        self.vault = vault;
        self
    }

    /// The same routes, with the remembered password changes the window has not
    /// saved into the vault yet (`None` is a deletion), and whether a host the vault
    /// does not know may have its old entry read.
    #[must_use]
    pub fn with_remembered(
        mut self,
        pending: BTreeMap<HostId, Option<shellune_core::SecretString>>,
        legacy: bool,
    ) -> Self {
        self.pending = pending;
        self.legacy = legacy;
        self
    }

    /// The passwords this run read from old entries, filled while it runs.
    #[must_use]
    pub fn migrations(&self) -> BatchMigrations {
        self.migrations.clone()
    }

    fn host(&self, id: HostId) -> Result<HostConfig, String> {
        self.hosts
            .iter()
            .find(|host| host.id() == id)
            .cloned()
            .ok_or_else(|| copy::ux().batch_reason_missing_host.to_owned())
    }

    fn secret(&self, host: &HostConfig) -> Option<shellune_core::SecretString> {
        if let Some(credential) = host.credential_id()
            && let Some(body) = self
                .vault
                .as_ref()
                .and_then(|vault| vault.credential(credential))
                .and_then(|record| record.secret())
        {
            return Some(body.clone());
        }
        if !host.remembers_secret() {
            return None;
        }
        if let Some(pending) = self.pending.get(&host.id()) {
            return pending.clone();
        }
        if let Some(vault) = &self.vault {
            match vault.host_secret_state(host.id()) {
                shellune_storage::HostSecretState::Live => {
                    return vault.host_secret(host.id()).cloned();
                }
                // A deleted password is not one to look for elsewhere.
                shellune_storage::HostSecretState::Tombstoned => return None,
                shellune_storage::HostSecretState::Absent => {}
            }
        }
        self.legacy_secret(host.id())
    }

    /// The old entry of one host the vault holds no record of, read at most once
    /// per run. A read that fails is "not saved" for this run and keeps the entry.
    fn legacy_secret(&self, id: HostId) -> Option<shellune_core::SecretString> {
        if !self.legacy {
            return None;
        }
        let mut read = match self.legacy_read.lock() {
            Ok(read) => read,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(answer) = read.get(&id) {
            return answer.clone();
        }
        let answer = self.secrets.load_legacy_host(id).ok().flatten();
        read.insert(id, answer.clone());
        drop(read);
        if let Some(secret) = &answer {
            match self.migrations.lock() {
                Ok(mut migrations) => {
                    migrations.insert(id, secret.clone());
                }
                Err(poisoned) => {
                    poisoned.into_inner().insert(id, secret.clone());
                }
            }
        }
        answer
    }
    fn auth(&self, host: &HostConfig) -> Result<shellune_core::AuthMethod, String> {
        let secret = self.secret(host);
        remote::stored_auth(host, secret.as_ref(), self.vault.as_ref()).ok_or_else(|| {
            copy::fill(
                copy::ux().batch_reason_no_credential,
                &[("host", host.name())],
            )
        })
    }
}

impl RouteSource for StoredRoutes {
    fn take_route(&self, target: &BatchTarget) -> Result<HostRoute, String> {
        let host = self.host(target.host_id())?;
        let jumps = target.jumps();
        // Both direct targets (1-hop chain) and jump chains are routed through
        // `HostRoute::Chain` so every hop carries full multi-algorithm `KnownHostKeys`
        // (R3) and its resolved `SshSecurityProfile` (R2), matching interactive dialing.
        let mut hosts = Vec::with_capacity(jumps.len() + 1);
        let mut auth = Vec::with_capacity(jumps.len() + 1);
        for id in jumps {
            let hop = self.host(*id)?;
            auth.push(
                shellune_ssh::HopAuth::new(
                    hop.id(),
                    self.auth(&hop)?,
                    remote::known_host_key(&self.trust, &hop),
                )
                .with_known_keys(remote::known_host_keys(&self.trust, &hop))
                .with_security_profile(self.effective_profile_for(&hop)),
            );
            hosts.push(hop);
        }
        auth.push(
            shellune_ssh::HopAuth::new(
                host.id(),
                self.auth(&host)?,
                remote::known_host_key(&self.trust, &host),
            )
            .with_known_keys(remote::known_host_keys(&self.trust, &host))
            .with_security_profile(self.effective_profile_for(&host)),
        );
        hosts.push(host);
        // The proxy the run leaves through signs in with a vault password, handed to
        // the host whose proxy it is - the same one an interactive dial uses (R5).
        let owner = shellune_ssh::connection_proxy(&hosts, target.host_id()).owner;
        let credential = owner
            .and_then(|owner| hosts.iter().find(|hop| hop.id() == owner))
            .and_then(HostConfig::proxy)
            .and_then(shellune_core::ProxyConfig::credential_id);
        if let (Some(owner), Some(credential)) = (owner, credential) {
            let secret = self
                .vault
                .as_ref()
                .and_then(|vault| vault.credential(credential))
                .and_then(|record| record.secret())
                .cloned()
                .ok_or_else(|| copy::proxy().credential_unavailable.to_owned())?;
            auth = auth
                .into_iter()
                .map(|hop| {
                    if hop.host_id == owner {
                        hop.with_proxy_secret(secret.clone())
                    } else {
                        hop
                    }
                })
                .collect();
        }
        Ok(HostRoute::Chain {
            hosts,
            target: target.host_id(),
            auth,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use shellune_core::ConnectionDefaults;
    use shellune_ssh::batch::{HostControl, HostTransport, RunnerOptions, StepFailure};

    use super::*;

    /// A directory of its own for one test, removed when the test starts.
    fn scratch(label: &str) -> std::path::PathBuf {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "shellune-batch-centre-{}-{}-{label}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn fixture_target(name: &str) -> BatchTarget {
        BatchTarget::new(
            HostId::new(),
            name,
            "192.0.2.20",
            22,
            "deploy",
            None,
            Vec::new(),
            ConnectionDefaults::default(),
        )
        .expect("a valid target")
    }

    #[test]
    fn only_a_complete_update_summary_at_the_end_of_stdout_is_actionable() {
        let mut log = HostOutput::default();
        log.push(OutputStream::Stdout, "SHELLUNE_UPDATES 4");
        assert_eq!(log.update_summary(), None);
        log.push(OutputStream::Stdout, "2 unknown\n");
        log.push(OutputStream::Stderr, "SHELLUNE_UPDATES 30 yes\n");
        assert_eq!(
            log.update_summary(),
            Some(UpdateSummary {
                count: 42,
                reboot: None
            })
        );
        for line in [
            "SHELLUNE_UPDATES unknown unknown",
            "SHELLUNE_UPDATES 2 maybe",
            "SHELLUNE_UPDATES 1 yes extra",
            "unrelated output",
        ] {
            log.push(OutputStream::Stdout, &format!("{line}\n"));
            assert_eq!(log.update_summary(), None);
        }
    }

    #[test]
    fn widening_scope_does_not_add_hosts_after_a_person_makes_a_selection() {
        let mut centre = BatchCenter::new();
        let first = fixture_target("one");
        let second = fixture_target("two");
        centre.set_candidates(
            vec![first.clone(), second.clone()],
            [first.host_id()].into(),
            true,
            false,
        );
        centre.toggle_target(first.host_id());
        centre.set_scope(SelectionScope::AllHosts);
        assert_eq!(centre.targets(), std::slice::from_ref(&first));
        centre.select_matching("two");
        centre.select_matching("two");
        assert_eq!(centre.target_count(), 2);
        centre.set_scope(SelectionScope::CurrentResults);
        assert_eq!(centre.targets(), std::slice::from_ref(&first));
        centre.clear_targets();
        centre.set_scope(SelectionScope::AllHosts);
        assert!(centre.targets().is_empty());
    }

    #[test]
    fn retry_selection_can_only_restore_the_original_remaining_steps() {
        let mut centre = BatchCenter::new();
        let target = fixture_target("failed").with_start_step(2);
        centre.candidates = vec![target.clone()];
        centre.set_candidates(
            vec![fixture_target("done")],
            Default::default(),
            false,
            false,
        );
        centre.clear_targets();
        centre.set_scope(SelectionScope::AllHosts);
        centre.select_matching("");
        assert_eq!(centre.targets(), &[target]);
    }

    fn fixture_task(steps: &[&str], hosts: &[&str]) -> BatchTask {
        BatchTask::new(
            BatchTask::steps_from_commands(steps.iter().map(|step| (*step).to_owned()))
                .expect("valid steps"),
            hosts.iter().map(|name| fixture_target(name)).collect(),
            2,
        )
        .expect("a valid task")
    }

    /// A latch a test can hold a command on, so a run can be observed while it is going.
    #[derive(Clone)]
    struct Gate {
        state: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl Default for Gate {
        fn default() -> Self {
            Self::open()
        }
    }

    impl Gate {
        fn open() -> Self {
            Self::closed_then(true)
        }

        fn closed() -> Self {
            Self::closed_then(false)
        }

        fn closed_then(open: bool) -> Self {
            Self {
                state: std::sync::Arc::new((
                    std::sync::Mutex::new(open),
                    std::sync::Condvar::new(),
                )),
            }
        }

        fn wait(&self) {
            let (lock, changed) = &*self.state;
            let mut open = lock.lock().expect("a free lock");
            while !*open {
                open = changed.wait(open).expect("a free lock");
            }
        }

        fn release(&self) {
            let (lock, changed) = &*self.state;
            *lock.lock().expect("a free lock") = true;
            changed.notify_all();
        }
    }

    /// A transport that counts its opens and succeeds at every command.
    ///
    /// The count is what makes "this path opens no connection" an observation instead of
    /// a reading of a signature, and the gate is what keeps a run observable while it is
    /// still going.
    #[derive(Clone, Default)]
    struct CountingHosts {
        opens: std::sync::Arc<AtomicUsize>,
        gate: Gate,
    }

    impl CountingHosts {
        fn opens(&self) -> usize {
            self.opens.load(Ordering::SeqCst)
        }
    }

    struct SilentHost {
        gate: Gate,
    }

    impl TransportFactory for CountingHosts {
        fn open(&self, _target: &BatchTarget) -> Result<Box<dyn HostTransport>, String> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(SilentHost {
                gate: self.gate.clone(),
            }))
        }
    }

    impl HostTransport for SilentHost {
        fn connect(&mut self, _control: &HostControl) -> Result<(), String> {
            Ok(())
        }

        fn exec(
            &mut self,
            command: &str,
            _control: &HostControl,
            output: &mut dyn FnMut(OutputStream, &[u8]),
        ) -> Result<Option<u32>, StepFailure> {
            self.gate.wait();
            output(OutputStream::Stdout, format!("{command}\n").as_bytes());
            Ok(Some(0))
        }

        fn disconnect(&mut self) {}
    }

    /// Starts the run a task centre would drive, without an editor.
    fn start_run(centre: &mut BatchCenter, task: &BatchTask, factory: &CountingHosts) {
        let confirmed = task.clone().confirm(10).expect("a confirmable task");
        let run = BatchRun::planned(&confirmed, BatchRunId::new(), 11);
        let options = RunnerOptions::from_task(&confirmed);
        let factory: Arc<dyn TransportFactory> = Arc::new(factory.clone());
        let runner = BatchRunner::start(confirmed.clone(), factory, options);
        centre.active = Some(BatchRunPage::new(confirmed, run, runner));
    }

    /// Polls until the run has ended, so a test never waits on a timer of its own.
    fn settle(centre: &mut BatchCenter) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while centre.is_watching() && Instant::now() < deadline {
            centre.pump();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!centre.is_watching(), "the run ended before the deadline");
    }

    /// A task centre with a store, and no editor fields.
    fn centre(dir: &std::path::Path) -> (BatchCenter, BatchStore) {
        let store = BatchStore::at(dir);
        let mut centre = BatchCenter::new();
        centre.store = Some(store.clone());
        (centre, store)
    }

    #[test]
    fn a_saved_draft_writes_the_definition_and_leaves_no_run_behind() {
        let (mut centre, store) = centre(&scratch("draft"));
        let task = fixture_task(&["uptime"], &["alpha", "beta"]);
        let id = task.id();

        // Saving is the whole action, and the draft path takes no transport factory at
        // all: `confirm` is the only entry that receives one, which is why no
        // connection can be made here. What is observable is that nothing of a run
        // exists afterwards - no runner, and no summary for the history to list.
        centre
            .store_draft(task.clone())
            .expect("the draft is saved");
        assert!(!centre.has_active_run(), "saving a draft starts no runner");
        assert!(
            store.list_runs().expect("the runs list").is_empty(),
            "saving a draft writes no run summary"
        );

        let written = store.load_tasks().expect("the file reads back");
        assert_eq!(written.tasks().len(), 1);
        assert_eq!(written.task(id), Some(&task));

        centre.refresh_library();
        assert_eq!(centre.library().tasks().len(), 1);
        assert!(centre.library().task(id).is_some());
        assert!(centre.library().problem().is_none());

        // The counter is a real measure, so the emptiness above is not an artefact of a
        // double that never counts: the same factory, driving a confirmed run, does
        // record opens.
        let factory = CountingHosts::default();
        start_run(&mut centre, &task, &factory);
        settle(&mut centre);
        assert!(
            factory.opens() > 0,
            "a confirmed run does open its transports"
        );
    }

    #[test]
    fn a_tasks_file_the_previous_build_wrote_can_be_saved_to_again() {
        let (mut centre, store) = centre(&scratch("legacy-version-zero"));
        let legacy = fixture_task(&["uptime"], &["alpha"]);
        std::fs::create_dir_all(store.directory()).expect("the directory is made");
        let document = serde_json::json!({
            "version": 0,
            "tasks": [serde_json::to_value(&legacy).expect("the task encodes")],
        });
        let bytes = serde_json::to_vec_pretty(&document).expect("the document encodes");
        std::fs::write(store.tasks_path(), &bytes).expect("the legacy file is written");
        // This is the state that made a machine unable to save at all: version 0 is not
        // a document this build reads, so every load refused and every save failed.
        assert!(store.load_tasks().is_err());

        let added = fixture_task(&["df -h"], &["beta"]);
        centre
            .store_draft(added.clone())
            .expect("a draft saves over a legacy file");

        let written = store
            .load_tasks()
            .expect("the file is a document this build writes now");
        assert_eq!(written.tasks().len(), 2, "the legacy task is kept");
        assert_eq!(
            written.task(legacy.id()),
            Some(&legacy),
            "the migration is lossless"
        );
        assert_eq!(written.task(added.id()), Some(&added));

        centre.refresh_library();
        assert!(centre.library().problem().is_none());
        assert_eq!(centre.library().tasks().len(), 2);
    }

    #[test]
    fn editing_a_saved_task_keeps_its_identity_instead_of_adding_a_copy() {
        let (mut centre, store) = centre(&scratch("draft-edit"));
        let task = fixture_task(&["uptime"], &["alpha"]);
        let id = task.id();
        centre
            .store_draft(task.clone())
            .expect("the draft is saved");

        // What an editor hands back is the same task under its own identifier.
        let mut edited = task.clone().with_id(id);
        edited.set_name(Some("nightly"));
        assert_eq!(edited.id(), id);
        centre.store_draft(edited).expect("the edit is saved");

        let written = store.load_tasks().expect("the file reads back");
        assert_eq!(
            written.tasks().len(),
            1,
            "the record is replaced, not copied"
        );
        assert_eq!(written.task(id).and_then(BatchTask::name), Some("nightly"));

        centre.refresh_library();
        centre.delete_saved(id).expect("the record is removed");
        assert!(centre.library().task(id).is_none());
        assert!(
            store
                .load_tasks()
                .expect("the file reads back")
                .tasks()
                .is_empty()
        );
    }

    #[test]
    fn a_damaged_task_file_is_reported_and_never_overwritten_by_a_save() {
        let dir = scratch("draft-damaged");
        let (mut centre, store) = centre(&dir);
        std::fs::create_dir_all(store.directory()).expect("the directory is made");
        std::fs::write(store.tasks_path(), b"{ not a book").expect("the damage is written");

        centre.show_library();
        assert_eq!(centre.view(), BatchCenterView::Library);
        assert!(
            centre.library().problem().is_some(),
            "a damaged file says so"
        );
        assert!(
            centre.library().tasks().is_empty(),
            "and no task is invented"
        );

        let draft = fixture_task(&["uptime"], &["alpha"]);
        assert!(
            centre.store_draft(draft).is_err(),
            "a save over a damaged file is refused"
        );
        assert_eq!(
            std::fs::read(store.tasks_path()).expect("the file is readable"),
            b"{ not a book",
            "the evidence of what went wrong is kept"
        );
    }

    #[test]
    fn a_damaged_stored_run_is_listed_with_its_reason_and_the_others_still_read() {
        let (mut centre, store) = centre(&scratch("history"));
        let good = BatchRun::planned(
            &fixture_task(&["uptime"], &["alpha"])
                .confirm(10)
                .expect("a confirmable task"),
            BatchRunId::new(),
            11,
        );
        store.save_run(&good).expect("the summary is written");
        let damaged = BatchRunId::new();
        std::fs::write(store.run_path(damaged), b"{ not a run").expect("the damage is written");

        centre.show_history();
        assert_eq!(centre.view(), BatchCenterView::History);
        let entries = centre.history().entries();
        assert_eq!(entries.len(), 2);
        let readable = entries
            .iter()
            .find(|entry| entry.id() == good.id())
            .expect("the readable run is listed");
        assert!(readable.summary().is_some());
        assert!(readable.problem().is_none());
        let broken = entries
            .iter()
            .find(|entry| entry.id() == damaged)
            .expect("the damaged run is still listed");
        assert!(broken.summary().is_none());
        assert!(
            broken.problem().is_some(),
            "the damaged record says why it could not be read"
        );
    }

    #[test]
    fn a_restart_marks_the_unfinished_run_interrupted_and_starts_no_runner() {
        let (mut centre, store) = centre(&scratch("recover"));
        let confirmed = fixture_task(&["one", "two"], &["alpha"])
            .confirm(10)
            .expect("a confirmable task");
        let mut run = BatchRun::planned(&confirmed, BatchRunId::new(), 11);
        run.apply(&BatchEvent::new(
            0,
            11,
            BatchEventKind::RunStarted {
                hosts: 1,
                steps: 2,
                concurrency: 1,
            },
        ))
        .expect("the run started");
        store.save_run(&run).expect("the summary is written");

        let marked = centre.recover(1_700_000_000);
        assert_eq!(marked, 1);
        assert!(!centre.has_active_run(), "a restart replays nothing");
        let entry = centre
            .history()
            .entry(run.id())
            .expect("the history has it");
        let summary = entry.summary().expect("its summary was read");
        assert_eq!(summary.state(), RunState::Interrupted);

        // The log says the same thing the summary does.
        let log = store.read_events(run.id()).expect("the log reads back");
        assert!(
            log.events().iter().any(|event| matches!(
                event.kind(),
                BatchEventKind::RunState {
                    state: RunState::Interrupted
                }
            )),
            "the interruption is recorded, not inferred later"
        );
    }

    #[test]
    fn a_stored_run_rebuilds_one_hosts_output_within_a_byte_bound() {
        let (centre, store) = centre(&scratch("output"));
        let run = BatchRun::planned(
            &fixture_task(&["uptime"], &["alpha", "beta"])
                .confirm(10)
                .expect("a confirmable task"),
            BatchRunId::new(),
            11,
        );
        store.save_run(&run).expect("the summary is written");
        let host = run.hosts()[0].target().host_id();
        let other = run.hosts()[1].target().host_id();
        for index in 0..50u64 {
            store
                .append(
                    run.id(),
                    BatchEventKind::Output {
                        host,
                        step: 0,
                        stream: OutputStream::Stdout,
                        chunk: format!("line {index}\n"),
                    },
                    index,
                )
                .expect("the line is written");
        }
        store
            .append(
                run.id(),
                BatchEventKind::Output {
                    host: other,
                    step: 0,
                    stream: OutputStream::Stderr,
                    chunk: "another host\n".to_owned(),
                },
                99,
            )
            .expect("the other host's line is written");

        let whole = centre
            .stored_output(run.id(), host, MAX_HISTORY_LOG_BYTES)
            .expect("the output reads back");
        assert_eq!(whole.lines().len(), 50);
        assert_eq!(whole.lines()[0].text, "line 0");
        assert_eq!(
            whole.lines()[49].text,
            "line 49",
            "only the host that was asked for is read"
        );

        let bounded = centre
            .stored_output(run.id(), host, 600)
            .expect("the tail reads back");
        assert!(
            bounded.lines().len() < 50,
            "a bounded read keeps fewer lines than the whole log"
        );
        assert_eq!(
            bounded.lines().last().expect("at least one line").text,
            "line 49",
            "a bounded read keeps the newest lines"
        );
    }

    #[test]
    fn a_run_keeps_polling_while_another_surface_is_on_screen() {
        let (mut centre, _store) = centre(&scratch("pump"));
        let task = fixture_task(&["uptime"], &["alpha", "beta"]);
        let factory = CountingHosts::default();
        start_run(&mut centre, &task, &factory);
        // The library is what is on screen while the run goes on.
        centre.show_library();
        assert_eq!(centre.view(), BatchCenterView::Library);

        settle(&mut centre);
        let page = centre.run().expect("the run page is still there");
        assert!(page.is_finished());
        assert_eq!(page.state(), RunState::Completed);
        assert_eq!(
            centre.view(),
            BatchCenterView::Library,
            "polling the run does not change the surface the user chose"
        );
    }

    #[test]
    fn a_hidden_run_keeps_going_and_a_second_confirmation_is_refused() {
        let (mut centre, _store) = centre(&scratch("second-run"));
        let task = fixture_task(&["uptime"], &["alpha"]);
        let factory = CountingHosts {
            gate: Gate::closed(),
            ..CountingHosts::default()
        };
        start_run(&mut centre, &task, &factory);

        // The run is held on its one command, so it is going while these checks run.
        assert!(centre.is_watching());
        assert_eq!(
            centre.second_run_refusal(),
            Some(ConfirmRefusal::RunInProgress),
            "one window drives one run"
        );

        // Leaving the surface keeps the run: hiding is not stopping.
        centre.show_library();
        assert!(centre.hide(), "the library was on screen");
        assert_eq!(centre.view(), BatchCenterView::Closed);
        assert!(centre.is_watching(), "hiding a run does not stop it");
        assert!(
            centre.show_active_run(),
            "the run is still there to return to"
        );
        assert_eq!(centre.view(), BatchCenterView::ActiveRun);

        factory.gate.release();
        settle(&mut centre);
        assert_eq!(
            centre.second_run_refusal(),
            None,
            "a finished run no longer stands in the way"
        );
        assert_eq!(
            centre.run().map(BatchRunPage::state),
            Some(RunState::Completed)
        );
    }

    #[test]
    fn a_summary_that_cannot_be_written_is_said_on_the_page() {
        // A full disk or a removed folder looks like this to the store: the runs
        // directory is not a directory any more, so neither the summary nor the log can
        // be written.
        let (mut centre, store) = centre(&scratch("summary-failure"));
        let task = fixture_task(&["uptime"], &["alpha"]);
        let factory = CountingHosts {
            gate: Gate::closed(),
            ..CountingHosts::default()
        };
        start_run(&mut centre, &task, &factory);
        assert!(centre.is_watching());
        std::fs::create_dir_all(store.directory()).expect("the batch directory is made");
        std::fs::write(store.runs_dir(), b"not a directory").expect("the obstacle is written");

        factory.gate.release();
        settle(&mut centre);

        let page = centre.run().expect("the run page is still there");
        assert_eq!(
            page.state(),
            RunState::Completed,
            "the run's own result is not bent by a storage failure"
        );
        // The log append fails for the same reason and says so first, so the message has
        // to be the run record one: that is the write the history depends on, and it is
        // not the task definition, which was written before the run started.
        let problem = page
            .problem()
            .expect("a summary that was not written is said on the page");
        assert!(
            problem.contains(copy::ux().batch_run_save_failed),
            "the run record write failure is the one reported: {problem}"
        );
        assert!(
            !problem.contains(copy::ux().batch_save_failed),
            "a run record is not a task definition: {problem}"
        );
    }

    #[test]
    fn a_confirmed_definition_is_frozen_against_a_later_edit() {
        let mut task = fixture_task(&["uptime"], &["alpha"]);
        let confirmed = task.clone().confirm(10).expect("a confirmable task");
        let run = BatchRun::planned(&confirmed, BatchRunId::new(), 11);
        task.set_name(Some("edited after the confirmation"));
        assert_eq!(task.name(), Some("edited after the confirmation"));
        assert_eq!(
            confirmed.task().name(),
            None,
            "the run keeps the definition it was confirmed with"
        );
        assert_eq!(run.task().name(), None);

        // Every run has its own identity, even for the same definition.
        let second = BatchRun::planned(&confirmed, BatchRunId::new(), 12);
        assert_ne!(run.id(), second.id());
    }

    #[test]
    fn steps_move_one_place_at_a_time_and_not_past_the_ends() {
        assert_eq!(move_swap(3, 0, true), None, "the first step cannot move up");
        assert_eq!(move_swap(3, 1, true), Some((0, 1)));
        assert_eq!(move_swap(3, 1, false), Some((1, 2)));
        assert_eq!(
            move_swap(3, 2, false),
            None,
            "the last step cannot move down"
        );
        assert_eq!(move_swap(1, 0, true), None);
        assert_eq!(move_swap(1, 0, false), None);
        assert_eq!(move_swap(0, 0, true), None, "an empty list has no order");
        assert_eq!(
            move_swap(2, 5, true),
            None,
            "an index off the end moves nothing"
        );
    }

    #[test]
    fn stored_routes_carries_multi_algorithm_trust_and_security_profile_for_direct_and_chained() {
        use shellune_core::{AuthMethodKind, SshSecurityProfile};
        use shellune_ssh::{HostKeyVerdict, PresentedKey};

        let mut direct = HostConfig::new("direct-pq", "10.10.0.1", 22, "ops").expect("host");
        direct.set_auth(Some(AuthMethodKind::Auto));
        direct.set_security_profile(Some(SshSecurityProfile::StrictPostQuantum));

        let mut bastion = HostConfig::new("bastion", "10.10.0.2", 22, "jump").expect("bastion");
        bastion.set_auth(Some(AuthMethodKind::Auto));

        let mut chained = HostConfig::new("app-behind", "10.10.0.3", 22, "ops").expect("chained");
        chained.set_auth(Some(AuthMethodKind::Auto));
        chained.set_jumps([bastion.id()]);

        let book = HostBook::from_hosts(vec![direct.clone(), bastion.clone(), chained.clone()])
            .expect("distinct hosts");

        // Trust TWO algorithms (ssh-ed25519 + ecdsa-sha2-nistp256) on both direct and bastion.
        let mut trust = HostTrust::new();
        let ed_key = shellune_storage::HostKey::new(
            "ssh-ed25519".to_owned(),
            "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            "AAAAed25519".to_owned(),
        )
        .expect("ed25519 key");
        let ecdsa_key = shellune_storage::HostKey::new(
            "ecdsa-sha2-nistp256".to_owned(),
            "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_owned(),
            "AAAAecdsa".to_owned(),
        )
        .expect("ecdsa key");
        trust
            .accept("10.10.0.1", 22, &ed_key, 1_700_000_000)
            .expect("accept direct ed25519");
        trust
            .accept("10.10.0.1", 22, &ecdsa_key, 1_700_000_001)
            .expect("accept direct ecdsa");
        trust
            .accept("10.10.0.2", 22, &ed_key, 1_700_000_000)
            .expect("accept bastion ed25519");
        trust
            .accept("10.10.0.2", 22, &ecdsa_key, 1_700_000_001)
            .expect("accept bastion ecdsa");

        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let routes = StoredRoutes::new(&book, &trust, secrets)
            .with_security_profile(SshSecurityProfile::LegacyCompat);

        assert_eq!(
            routes.effective_profile_for(&direct),
            SshSecurityProfile::StrictPostQuantum,
            "per-host StrictPostQuantum override wins over global profile"
        );
        assert_eq!(
            routes.effective_profile_for(&bastion),
            SshSecurityProfile::LegacyCompat,
            "host without override inherits global LegacyCompat profile"
        );
        assert_eq!(
            routes.effective_profile_for(&chained),
            SshSecurityProfile::LegacyCompat
        );

        let defaults = ConnectionDefaults::default();
        let direct_target = BatchTarget::snapshot(&direct, defaults).expect("direct snapshot");
        let direct_route = routes.take_route(&direct_target).expect("direct route");
        match direct_route {
            HostRoute::Chain {
                hosts,
                target,
                auth,
            } => {
                assert_eq!(hosts.len(), 1);
                assert_eq!(target, direct.id());
                assert_eq!(auth.len(), 1);
                let second_alg = PresentedKey {
                    algorithm: "ecdsa-sha2-nistp256".to_owned(),
                    fingerprint: "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_owned(),
                    public_key: "AAAAecdsa".to_owned(),
                };
                assert_eq!(
                    auth[0].effective_known_keys().verdict(&second_alg),
                    HostKeyVerdict::Trusted,
                    "direct batch target carries all v2 multi-algorithm trusted keys"
                );
            }
            HostRoute::Direct { .. } => {
                panic!(
                    "direct batch targets must route via 1-hop Chain to carry multi-algorithm KnownHostKeys and SshSecurityProfile"
                )
            }
        }

        let chain_target = BatchTarget::snapshot(&chained, defaults).expect("chain snapshot");
        let chain_route = routes.take_route(&chain_target).expect("chain route");
        match chain_route {
            HostRoute::Chain {
                hosts,
                target,
                auth,
            } => {
                assert_eq!(hosts.len(), 2);
                assert_eq!(target, chained.id());
                assert_eq!(auth.len(), 2);
                let second_alg = PresentedKey {
                    algorithm: "ecdsa-sha2-nistp256".to_owned(),
                    fingerprint: "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_owned(),
                    public_key: "AAAAecdsa".to_owned(),
                };
                assert_eq!(
                    auth[0].effective_known_keys().verdict(&second_alg),
                    HostKeyVerdict::Trusted,
                    "jump hop carries all v2 multi-algorithm trusted keys"
                );
            }
            HostRoute::Direct { .. } => panic!("expected HostRoute::Chain for jump target"),
        }
    }
}
