//! Shell state: destinations, sections and honest section status (R12, R18).
//!
//! The shell is written so that a section can only look successful when it holds
//! data that justifies it. [`SectionStatus`] separates three situations that a
//! naive "empty list" would collapse into one:
//!
//! * `Loading` — work is in flight and nothing is known yet;
//! * `Failed` — the last attempt failed, with a reason and a recovery step;
//! * `Ready` — the system reported a real result, which may still be empty.
//!
//! Only `Ready` with at least one item can render as populated, so the shell
//! cannot show a live session, a saved host or a finished transfer that no layer
//! ever produced.

#[cfg(test)]
use shellune_core::WorkspaceSnapshot;
use shellune_core::{
    ForwardRule, HostConfig, HostId, LocalShell, PaneId, PaneTarget, PanelConfig, PanelSection,
    RestoredWindow, SavedWindowBounds, Session, SessionFailure, SessionId, SessionKind,
    SessionState, SplitAxis, TabAccent, TabId, Transfer, WindowWorkspace,
};

use std::collections::BTreeMap;

use crate::app::layout::SessionLayout;

use crate::app::copy::{self, Locale, Strings};
use crate::app::nav::Destination;
use crate::app::theme::{
    EffectiveDensity, Metrics, Motion, Tone, UiDensity, Zoom, resolve_effective_density,
};

/// What the user can do about a failure.
///
/// The variants are constructed by the layers that can fail - a host file that cannot
/// be read produces [`Recovery::Retry`] today - and the rest document the recovery
/// paths the shell must be able to show before a layer needs them.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Repeat the failed operation.
    Retry,
    /// Create a host configuration so a connection has a target.
    CreateHost,
    /// Import an existing SSH configuration.
    ImportConfig,
    /// Pick a different local shell.
    ChooseShell,
}

impl Recovery {
    /// Localized action label.
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::Retry => strings.recovery_retry,
            Self::CreateHost => strings.recovery_create_host,
            Self::ImportConfig => strings.recovery_import_config,
            Self::ChooseShell => strings.recovery_choose_shell,
        }
    }
}

/// A failure the shell can show without guessing at a cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    reason: String,
    recovery: Recovery,
}

impl Failure {
    /// Builds a failure from a reason produced by a lower layer.
    #[allow(dead_code)]
    pub fn new(reason: impl Into<String>, recovery: Recovery) -> Self {
        Self {
            reason: reason.into(),
            recovery,
        }
    }

    /// What went wrong, in the words of the layer that knows.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// What the user can do next.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }
}

/// Reliability of the data behind a section.
///
/// Every capability this build ships produces one of these three: a section that has
/// not been read yet is `Loading`, not "planned", because there is no capability left
/// that this build does not have.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionStatus {
    /// A request is in flight.
    Loading,
    /// The last request failed.
    Failed(Failure),
    /// The data is a real result from the layer that owns it.
    Ready,
}

/// How a section should be drawn, derived from its status and contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionState {
    /// A request is in flight.
    Loading,
    /// A real result, and it is empty.
    Empty,
    /// A real failure.
    Failed,
    /// Real items exist.
    Populated,
}

impl SectionState {
    /// Whether the state may be drawn as a success.
    ///
    /// This is the single place that decides it, so a view cannot mark a loading or
    /// failed section as done.
    #[allow(dead_code)]
    pub fn is_success(self) -> bool {
        matches!(self, Self::Populated)
    }
}

/// One section of the shell and the data behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section<T> {
    status: SectionStatus,
    items: Vec<T>,
}

impl<T> Section<T> {
    /// A section whose request is in flight.
    #[allow(dead_code)]
    pub fn loading() -> Self {
        Self {
            status: SectionStatus::Loading,
            items: Vec::new(),
        }
    }

    /// A section holding a real, possibly empty, result.
    #[allow(dead_code)]
    pub fn ready(items: Vec<T>) -> Self {
        Self {
            status: SectionStatus::Ready,
            items,
        }
    }

    /// A section whose last request failed.
    #[allow(dead_code)]
    pub fn failed(failure: Failure) -> Self {
        Self {
            status: SectionStatus::Failed(failure),
            items: Vec::new(),
        }
    }

    /// Current status.
    pub fn status(&self) -> &SectionStatus {
        &self.status
    }

    /// Items reported by the owning layer.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// Items, so a session can record a lifecycle change in place.
    pub fn items_mut(&mut self) -> &mut [T] {
        &mut self.items
    }

    /// Replaces the whole result, keeping the status that justifies it.
    pub fn replace(&mut self, status: SectionStatus, items: Vec<T>) {
        self.status = status;
        self.items = items;
    }

    /// Number of items.
    pub fn count(&self) -> usize {
        self.items.len()
    }

    /// How the section should be drawn.
    pub fn state(&self) -> SectionState {
        match self.status {
            SectionStatus::Loading => SectionState::Loading,
            SectionStatus::Failed(_) => SectionState::Failed,
            SectionStatus::Ready if self.items.is_empty() => SectionState::Empty,
            SectionStatus::Ready => SectionState::Populated,
        }
    }
}

/// The one main status a session is stated with (R17).
///
/// Every surface that describes a session - the tab, the session bar, the sessions
/// list, the notice above its terminal - asks this projection instead of assembling
/// its own sentence from the state, the failure and the pane. That is what keeps a
/// single session from being shown as "could not start" beside "disconnected": one
/// session has exactly one phase at a time, and the phase is decided here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    /// Nothing has been started yet: a restored pane, or a record without a process.
    NotStarted,
    /// A process or a transport is on its way.
    Starting,
    /// The process or the transport is live.
    Live,
    /// It was live, or it tried to be, and it is over.
    Ended,
    /// The user closed it, so nothing will happen again.
    Closed,
}

impl SessionPhase {
    /// Whether the session is on screen as a working thing.
    #[must_use]
    pub fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    /// Whether the session is over and nothing will report from it again.
    #[must_use]
    pub fn is_over(self) -> bool {
        matches!(self, Self::Ended | Self::Closed)
    }
}

/// The one thing the user can do about a session, as its status states it (R17).
///
/// A status names at most one step, which is the whole point: two controls that both
/// claim to be "the next step" make the reader choose between the interface and the
/// session. The step is derived from the reason the session ended, so a cause that no
/// further attempt can change stops offering one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStep {
    /// Nothing is asked of the user; the connection is being made.
    Wait,
    /// Another process or transport can be started for this very session.
    Reconnect,
    /// Nothing can bring it back; the step is to close it.
    Close,
}

/// One session status: its phase, its one next step and its raw diagnostic (R17).
///
/// The diagnostic is the reason in the wording of the layer that knows, kept for the
/// disclosure the user can open and copy. It is read from the failure own text, which
/// carries no credential, and it is passed through [sanitize_diagnostic] before it can
/// reach the screen, so a reason that quotes an address cannot leak a password typed
/// into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionStatus {
    state: SessionState,
    step: Option<SessionStep>,
    diagnostic: Option<String>,
}

impl SessionStatus {
    /// The status of one session, from the record and nothing else.
    #[must_use]
    pub fn of(session: &Session) -> Self {
        let state = session.state().clone();
        let (step, diagnostic) = match &state {
            SessionState::Idle => (None, None),
            SessionState::Connecting
            | SessionState::VerifyingHost
            | SessionState::Authenticating => (Some(SessionStep::Wait), None),
            SessionState::Connected => (None, None),
            SessionState::Disconnected(failure) | SessionState::Failed(failure) => {
                // A refused reconnect is still an ended session; it just has a reason
                // that another attempt cannot resolve, so its step is to close it.
                let step = if failure.reconnect_can_help() {
                    SessionStep::Reconnect
                } else {
                    SessionStep::Close
                };
                (Some(step), Some(failure.to_string()))
            }
            SessionState::Closed => (None, None),
        };
        Self {
            state,
            step,
            diagnostic: diagnostic.map(|reason| sanitize_diagnostic(&reason)),
        }
    }

    /// The status of a pane that stopped before its session record caught up.
    ///
    /// The pane and the record are two views of one process, and the window is what
    /// carries one into the other. Until it has, the surface still needs one status
    /// rather than a second wording of its own.
    #[must_use]
    pub fn ended(failure: SessionFailure) -> Self {
        let step = if failure.reconnect_can_help() {
            SessionStep::Reconnect
        } else {
            SessionStep::Close
        };
        Self {
            step: Some(step),
            diagnostic: Some(sanitize_diagnostic(&failure.to_string())),
            state: SessionState::Failed(failure),
        }
    }
    /// The single main status.
    #[must_use]
    pub fn phase(&self) -> SessionPhase {
        match &self.state {
            SessionState::Idle => SessionPhase::NotStarted,
            SessionState::Connecting
            | SessionState::VerifyingHost
            | SessionState::Authenticating => SessionPhase::Starting,
            SessionState::Connected => SessionPhase::Live,
            SessionState::Disconnected(_) | SessionState::Failed(_) => SessionPhase::Ended,
            SessionState::Closed => SessionPhase::Closed,
        }
    }

    /// The localized headline: the one word the surfaces say about this session.
    #[must_use]
    pub fn headline(&self, locale: Locale) -> String {
        copy::session_state_label(&self.state, locale)
    }

    /// The tone the headline and its dot are drawn in.
    ///
    /// A process that ended with status 0 is neutral: the state is still over, but
    /// drawing it as a failure would make a user own exit look like a problem.
    #[must_use]
    pub fn tone(&self) -> Tone {
        Tone::for_session_state(&self.state)
    }

    /// The one step that is offered, when there is one.
    #[must_use]
    pub fn step(&self) -> Option<SessionStep> {
        self.step
    }

    /// The raw reason, free of anything that looks like a secret, for the disclosure.
    #[must_use]
    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    /// Whether the session ended the way it was asked to: a clean exit is not an error.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn ended_as_expected(&self) -> bool {
        match &self.state {
            SessionState::Disconnected(failure) | SessionState::Failed(failure) => {
                failure.ended_as_expected()
            }
            _ => false,
        }
    }
}

/// The most a short reason keeps of a diagnostic no known pattern matched, in characters.
const SHORT_REASON_MAX_CHARS: usize = 48;

/// The few words a disconnect notice states its reason in (ADR-8).
///
/// A diagnostic is the lower layer's own wording - often a long English error - and
/// the notice is one line, so the reason is drawn from the known shapes first: a hop of
/// a jump chain that refused the credentials, the credentials, a timeout, a refusal, an
/// unreachable host, the remote side closing, the server identity, an exit code. A
/// diagnostic none of them matches gives its first sentence, cut short. The whole of it
/// stays in the details.
#[must_use]
pub fn short_reason(diagnostic: &str, locale: Locale) -> String {
    let strings = copy::menus_redesign_ux::menus_redesign_ux_for(locale);
    let lowered = diagnostic.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lowered.contains(needle));
    let auth = has(&[
        "authentication",
        "rejected the credentials",
        "permission denied",
        "auth failed",
    ]);
    if auth && let Some(hop) = hop_number(&lowered) {
        return copy::fill(strings.reason_auth_hop, &[("hop", &hop.to_string())]);
    }
    if auth {
        return strings.reason_auth.to_owned();
    }
    if has(&["timed out", "timeout", "time out"]) {
        return strings.reason_timeout.to_owned();
    }
    if has(&["refused"]) {
        return strings.reason_refused.to_owned();
    }
    if has(&[
        "unreachable",
        "no route to host",
        "could not resolve",
        "failed to lookup",
        "name or service not known",
        "nodename nor servname",
        "no such host",
    ]) {
        return strings.reason_unreachable.to_owned();
    }
    if has(&[
        "connection was lost",
        "closed by remote",
        "closed by the remote",
        "connection reset",
        "broken pipe",
        "unexpected eof",
        "disconnected by",
    ]) {
        return strings.reason_remote_closed.to_owned();
    }
    if has(&["server identity", "host key"]) {
        return strings.reason_identity.to_owned();
    }
    if let Some(code) = exit_code(&lowered) {
        return copy::fill(strings.reason_exit_code, &[("code", &code)]);
    }
    first_sentence(diagnostic)
}

/// The number after "hop" in a lowered diagnostic, when it names one.
fn hop_number(lowered: &str) -> Option<u32> {
    let mut rest = lowered;
    while let Some(at) = rest.find("hop") {
        let tail = rest[at + 3..].trim_start_matches([' ', '#']);
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(hop) = digits.parse() {
            return Some(hop);
        }
        rest = &rest[at + 3..];
    }
    None
}

/// The code after "exited with code" in a lowered diagnostic.
fn exit_code(lowered: &str) -> Option<String> {
    let at = lowered.find("exited with code")?;
    let code: String = lowered[at + "exited with code".len()..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    (!code.is_empty()).then_some(code)
}

/// The first sentence of the first line, cut to [`SHORT_REASON_MAX_CHARS`].
fn first_sentence(diagnostic: &str) -> String {
    let line = diagnostic
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let sentence = line
        .find(". ")
        .map_or(line, |at| &line[..at])
        .trim_end_matches('.');
    if sentence.chars().count() <= SHORT_REASON_MAX_CHARS {
        return sentence.to_owned();
    }
    let cut: String = sentence.chars().take(SHORT_REASON_MAX_CHARS - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// Removes what must never be shown from a reason a lower layer produced.
///
/// A transport reason can quote the address it was talking to, and an address can
/// carry a password typed into a URL. The two shapes that could carry one - the user
/// information of a URL, and a name=value pair whose name says it is a secret - are
/// cut down, so the disclosure can be read and copied without reproducing a secret.
#[must_use]
pub fn sanitize_diagnostic(reason: &str) -> String {
    // First pass: drop the user information of every URL-shaped word.
    let mut without_user = String::with_capacity(reason.len());
    let mut rest = reason;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        without_user.push_str(head);
        rest = tail;
        let authority_end = rest
            .find(['/', ' ', '?', '#', '"', '\\'])
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        match authority.rfind('@') {
            // The name and the password in front of the '@' go; the host stays.
            Some(at) => without_user.push_str(&authority[at + 1..]),
            None => without_user.push_str(authority),
        }
        rest = &rest[authority_end..];
    }
    without_user.push_str(rest);

    // Second pass: keep the name of a secret-shaped pair and drop its value.
    let mut cleaned = String::with_capacity(without_user.len());
    let mut rest = without_user.as_str();
    loop {
        let lowered = rest.to_ascii_lowercase();
        let found = [
            "password=",
            "passwd=",
            "pwd=",
            "passphrase=",
            "secret=",
            "token=",
        ]
        .iter()
        .filter_map(|needle| lowered.find(needle).map(|at| (at, needle.len())))
        .min_by_key(|(at, _)| *at);
        let Some((at, len)) = found else {
            break;
        };
        cleaned.push_str(&rest[..at + len]);
        rest = &rest[at + len..];
        let value_end = rest
            .find(['&', ' ', ',', ';', '"', '\'', ')', ']', '}'])
            .unwrap_or(rest.len());
        cleaned.push_str("<hidden>");
        rest = &rest[value_end..];
    }
    cleaned.push_str(rest);
    cleaned
}

/// Why a notice is shown under the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The requested action does not exist in this build.
    ///
    /// Every main button of the redesigned header does real work (the transfers page
    /// leads to a file view or to the hosts), so the window no longer raises this; the
    /// model keeps the honest answer for a request that has no implementation.
    #[cfg_attr(not(test), allow(dead_code))]
    UnavailableBuild,
}

impl Notice {
    /// Localized notice text.
    pub fn text(self, strings: &Strings) -> &'static str {
        match self {
            Self::UnavailableBuild => strings.unavailable_notice,
        }
    }
}

/// What happened when the header's primary action was requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum PrimaryOutcome {
    /// Nothing was started, and the user was told why.
    Unavailable,
    /// The section that owns the action handled it.
    Delegated,
}

/// Which background notices may mark a tab (R7).
///
/// The two are switched independently: a bell and a command end the shell reported are
/// different news, and someone who wants to know a long command finished may not want
/// their background shells' bells to mark anything. Both start on; switching one off
/// stops that mark only, and leaves the bell byte, the command blocks, the session
/// state and a disconnect reason exactly as they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttentionSettings {
    /// A bell in a tab that is not on screen marks it.
    pub bell: bool,
    /// A command end the shell reported in a tab that is not on screen marks it.
    pub finished: bool,
}

impl Default for AttentionSettings {
    fn default() -> Self {
        Self {
            bell: true,
            finished: true,
        }
    }
}

impl AttentionSettings {
    /// Whether this kind of news is allowed to mark a tab.
    #[must_use]
    pub fn allows(self, kind: AttentionKind) -> bool {
        match kind {
            AttentionKind::Bell => self.bell,
            AttentionKind::CommandFinished => self.finished,
        }
    }

    /// Switches one kind on or off, and says whether it changed.
    pub fn set(&mut self, kind: AttentionKind, on: bool) -> bool {
        let slot = match kind {
            AttentionKind::Bell => &mut self.bell,
            AttentionKind::CommandFinished => &mut self.finished,
        };
        if *slot == on {
            return false;
        }
        *slot = on;
        true
    }
}

/// Default number of seconds a command must run before its end is a desktop
/// notification (R2).
pub const DEFAULT_LONG_COMMAND_SECS: u32 = 10;
/// Shortest long-command threshold a user can choose, in seconds (R2).
pub const MIN_LONG_COMMAND_SECS: u32 = 1;
/// Longest long-command threshold a user can choose, in seconds (R2).
pub const MAX_LONG_COMMAND_SECS: u32 = 3600;
/// How many desktop notifications one session may raise within [`NOTIFY_WINDOW`].
pub const NOTIFY_BURST: usize = 3;
/// The sliding window [`NOTIFY_BURST`] is counted over.
pub const NOTIFY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Which desktop notifications a terminal in the background may raise (R2).
///
/// Separate from [`AttentionSettings`]: a tab mark never carries text, a desktop
/// notification does, and someone may want one without the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifySettings {
    /// A program's OSC 9 / OSC 777 request is shown.
    pub program: bool,
    /// A command that ran at least `long_command_secs` is shown when it ends.
    pub long_command: bool,
    /// The long-command threshold, always within
    /// [`MIN_LONG_COMMAND_SECS`]..=[`MAX_LONG_COMMAND_SECS`].
    pub long_command_secs: u32,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            program: true,
            long_command: true,
            long_command_secs: DEFAULT_LONG_COMMAND_SECS,
        }
    }
}

impl NotifySettings {
    /// A threshold brought into the allowed range.
    #[must_use]
    pub fn clamp_secs(secs: u32) -> u32 {
        secs.clamp(MIN_LONG_COMMAND_SECS, MAX_LONG_COMMAND_SECS)
    }

    /// Whether this kind of notification may be shown at all.
    #[must_use]
    pub fn allows(self, kind: NotifyKind) -> bool {
        match kind {
            NotifyKind::Program => self.program,
            NotifyKind::LongCommand => self.long_command,
        }
    }

    /// Whether a command that ran for `duration` counts as long.
    #[must_use]
    pub fn is_long(self, duration: std::time::Duration) -> bool {
        duration >= std::time::Duration::from_secs(u64::from(self.long_command_secs))
    }
}

/// The two kinds of desktop notification a terminal can raise (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    /// A program asked with OSC 9 or OSC 777.
    Program,
    /// A long command ended.
    LongCommand,
}

/// What the rate limit decided about one notification (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyAdmission {
    /// Show it; `held_back` earlier ones from the same session were dropped since
    /// the last one shown, and the shown one says so.
    Show { held_back: usize },
    /// Too many from this session in the window: drop it and count it.
    HeldBack,
}

/// Keeps one session from flooding the desktop (R2).
///
/// At most [`NOTIFY_BURST`] notifications per session in any [`NOTIFY_WINDOW`]; the
/// rest are counted, and the next one shown mentions how many were held back.
#[derive(Debug, Default)]
pub struct NotifyGate {
    shown: BTreeMap<SessionId, std::collections::VecDeque<std::time::Instant>>,
    held_back: BTreeMap<SessionId, usize>,
}

impl NotifyGate {
    /// Decides about one notification from `session` at `now`.
    pub fn admit(&mut self, session: SessionId, now: std::time::Instant) -> NotifyAdmission {
        let shown = self.shown.entry(session).or_default();
        while shown
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= NOTIFY_WINDOW)
        {
            shown.pop_front();
        }
        if shown.len() >= NOTIFY_BURST {
            *self.held_back.entry(session).or_default() += 1;
            return NotifyAdmission::HeldBack;
        }
        shown.push_back(now);
        NotifyAdmission::Show {
            held_back: self.held_back.remove(&session).unwrap_or(0),
        }
    }

    /// Forgets a session that closed.
    pub fn forget(&mut self, session: SessionId) {
        self.shown.remove(&session);
        self.held_back.remove(&session);
    }
}

/// The two background events a tab can be marked for (R7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionKind {
    /// The program rang the bell.
    Bell,
    /// A command block ended because the shell reported it.
    CommandFinished,
}

/// What one tab is carrying until the user looks at it again (R7).
///
/// The mark says which kind of news arrived and nothing else: no command line, no
/// output and no credential ever reaches it, so a mark cannot leak what a session did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnreadNotices {
    /// A bell rang while this tab was not on screen.
    pub bell: bool,
    /// A command ended while this tab was not on screen.
    pub finished: bool,
}

impl UnreadNotices {
    /// Whether anything is waiting to be seen.
    #[must_use]
    pub fn is_empty(self) -> bool {
        !self.bell && !self.finished
    }

    /// Adds one kind of news.
    fn record(&mut self, kind: AttentionKind) {
        match kind {
            AttentionKind::Bell => self.bell = true,
            AttentionKind::CommandFinished => self.finished = true,
        }
    }

    /// Forgets one kind, when its reminder is switched off.
    fn clear(&mut self, kind: AttentionKind) {
        match kind {
            AttentionKind::Bell => self.bell = false,
            AttentionKind::CommandFinished => self.finished = false,
        }
    }
}

/// The whole shell state.
#[derive(Debug)]
pub struct Workspace {
    destination: Destination,
    locale: Locale,
    zoom: Zoom,
    ui_density: UiDensity,
    effective_density: EffectiveDensity,
    motion: Motion,
    sessions: Section<Session>,
    connection_waits: BTreeMap<SessionId, super::ConnectionWait>,
    hosts: Section<HostConfig>,
    transfers: Section<Transfer>,
    forwards: Section<ForwardRule>,
    /// Every shell a new local tab can start: the ones found on this machine, then
    /// the ones the user configured (R6).
    shells: Vec<LocalShell>,
    /// The shells found on this machine, WSL distributions and Git Bash included.
    discovered: Vec<LocalShell>,
    /// The shells the user configured in Settings, kept on this device (R6).
    custom_shells: Vec<LocalShell>,
    shell_choice: usize,
    /// The whole shell entry each local session was started with - arguments,
    /// working directory and environment included - by session (R6). The session
    /// record and the layout keep only the program, which does not tell two WSL
    /// distributions apart.
    local_entries: BTreeMap<SessionId, LocalShell>,
    /// The name of the shell the user chose as the default, kept across restarts
    /// (R6). `None` until a choice is made, so the platform default is not written
    /// down as if the user had chosen it.
    default_shell: Option<String>,
    local_font_size: f32,
    notice: Option<Notice>,
    /// Which context panel is beside the session workspace.
    context: PanelSection,
    /// Tabs and the pane tree. Leaves name sessions; they do not own a second copy.
    layout: SessionLayout,
    /// Which background notices may mark a tab (R7).
    attention: AttentionSettings,
    /// Which desktop notifications background terminals may raise (R2).
    notify: NotifySettings,
    /// The per-session rate limit on those notifications (R2).
    notify_gate: NotifyGate,
    /// The background notices each tab is carrying until it is seen (R7).
    ///
    /// This is a reminder about something that happened while the window was open, not
    /// a record: it is deliberately not saved, and nothing about it is restored on the
    /// next start.
    unread: BTreeMap<TabId, UnreadNotices>,
    /// The title the program in each live session last gave its window, cleaned.
    ///
    /// Shown on the tab, never trusted and never saved: a snapshot, the session
    /// list an agent reads and every prompt keep the session's own name.
    program_titles: BTreeMap<SessionId, String>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// A workspace where every capability is implemented and no data has been read yet.
    ///
    /// Sessions and transfers start as real, empty results: an empty page means
    /// "nothing is open" rather than "not built". Hosts start as `Loading`, because the
    /// saved records really are unread until the shell has read the store, and a page
    /// that showed "no hosts" before the file was read would be a claim no layer made.
    pub fn new() -> Self {
        let discovered = shellune_terminal::discover();
        Self {
            destination: Destination::LocalShells,
            locale: Locale::default(),
            zoom: Zoom::default(),
            ui_density: UiDensity::default(),
            effective_density: EffectiveDensity::default(),
            motion: Motion::default(),
            // The local terminal is implemented, so its section starts as a real,
            // empty result instead of unread work. Which shell can be started is
            // decided by probing this machine, not by the build.
            sessions: Section::ready(Vec::new()),
            connection_waits: BTreeMap::new(),
            // Reading the store is what fills this in, so it starts unread.
            hosts: Section::loading(),
            // The transfer list is a real, empty result: a task appears in it only
            // because a worker reported it, which is what lets an empty page mean
            // "nothing was transferred" (R10).
            transfers: Section::ready(Vec::new()),
            forwards: Section::ready(Vec::new()),
            shells: discovered.clone(),
            discovered,
            custom_shells: Vec::new(),
            shell_choice: 0,
            local_entries: BTreeMap::new(),
            default_shell: None,
            local_font_size: shellune_terminal::DEFAULT_FONT_SIZE,
            notice: None,
            context: PanelSection::None,
            layout: SessionLayout::new(),
            attention: AttentionSettings::default(),
            notify: NotifySettings::default(),
            notify_gate: NotifyGate::default(),
            unread: BTreeMap::new(),
            program_titles: BTreeMap::new(),
        }
    }

    /// A workspace with explicit sections, used by tests and by later tasks.
    #[allow(dead_code)]
    pub fn with_sections(
        sessions: Section<Session>,
        hosts: Section<HostConfig>,
        transfers: Section<Transfer>,
    ) -> Self {
        Self {
            sessions,
            hosts,
            transfers,
            ..Self::new()
        }
    }

    /// The destination currently shown.
    pub fn destination(&self) -> Destination {
        self.destination
    }

    /// Shows another destination and clears any stale notice.
    pub fn select(&mut self, destination: Destination) {
        if self.destination != destination {
            self.destination = destination;
            self.notice = None;
        }
    }

    /// Records which context panel is open. This does not start a task.
    pub fn set_context(&mut self, section: PanelSection) {
        self.context = section;
    }

    /// Tabs and panes. Reading this does not start a connection.
    #[must_use]
    pub fn layout(&self) -> &SessionLayout {
        &self.layout
    }

    /// The mutable layout, for a placement the view has already decided.
    pub fn layout_mut(&mut self) -> &mut SessionLayout {
        &mut self.layout
    }

    /// The session each open tab is known by, in tab order.
    #[must_use]
    pub fn tab_anchors(&self) -> Vec<SessionId> {
        self.layout.tab_anchors()
    }

    /// The tab that holds `session`, when the layout still has it.
    #[must_use]
    pub fn tab_of_session(&self, session: SessionId) -> Option<TabId> {
        self.layout.tab_id_of_session(session)
    }

    /// The name the user gave one tab, if they gave one.
    #[must_use]
    pub fn tab_custom_title(&self, tab: TabId) -> Option<&str> {
        self.layout.tab(tab).and_then(|tab| tab.custom_title())
    }

    /// The colour that tells one tab from its neighbours, if one was chosen.
    #[must_use]
    pub fn tab_accent(&self, tab: TabId) -> Option<TabAccent> {
        self.layout.tab(tab).and_then(|tab| tab.accent())
    }

    /// Names one tab, or returns it to its automatic title when given `None`.
    ///
    /// The tab keeps its target, its kind, its state and its place, so two tabs with
    /// one name are still told apart. Returns whether the name changed, which is what
    /// tells the caller to write the snapshot.
    pub fn rename_tab(&mut self, tab: TabId, title: Option<String>) -> bool {
        self.layout.set_custom_title(tab, title)
    }

    /// Chooses the distinguishing colour of one tab, or clears it.
    ///
    /// Clearing the colour changes nothing else: no state is read from it.
    pub fn recolor_tab(&mut self, tab: TabId, accent: Option<TabAccent>) -> bool {
        self.layout.set_accent(tab, accent)
    }

    /// Which background notices may mark a tab (R7).
    #[must_use]
    pub fn attention_settings(&self) -> AttentionSettings {
        self.attention
    }

    /// Switches one kind of background reminder on or off.
    ///
    /// Returns whether it changed. Marks already carried for that kind are dropped with
    /// it: a reminder the user turned off must not keep marking a tab. What happened —
    /// the bell byte, the command block, the disconnect reason — is untouched.
    pub fn set_attention(&mut self, kind: AttentionKind, on: bool) -> bool {
        if !self.attention.set(kind, on) {
            return false;
        }
        if !on {
            for notices in self.unread.values_mut() {
                notices.clear(kind);
            }
            self.unread.retain(|_, notices| !notices.is_empty());
        }
        true
    }

    /// Which desktop notifications background terminals may raise (R2).
    #[must_use]
    pub fn notify_settings(&self) -> NotifySettings {
        self.notify
    }

    /// Switches one kind of desktop notification on or off; says whether it changed.
    pub fn set_notify(&mut self, kind: NotifyKind, on: bool) -> bool {
        let slot = match kind {
            NotifyKind::Program => &mut self.notify.program,
            NotifyKind::LongCommand => &mut self.notify.long_command,
        };
        if *slot == on {
            return false;
        }
        *slot = on;
        true
    }

    /// Sets the long-command threshold, clamped to the allowed range; says whether
    /// it changed.
    pub fn set_long_command_secs(&mut self, secs: u32) -> bool {
        let secs = NotifySettings::clamp_secs(secs);
        if self.notify.long_command_secs == secs {
            return false;
        }
        self.notify.long_command_secs = secs;
        true
    }

    /// Passes one notification from `session` through the rate limit (R2).
    pub fn admit_notification(
        &mut self,
        session: SessionId,
        now: std::time::Instant,
    ) -> NotifyAdmission {
        self.notify_gate.admit(session, now)
    }

    /// Drops the rate-limit history of a session that closed.
    pub fn forget_notifications(&mut self, session: SessionId) {
        self.notify_gate.forget(session);
    }

    /// Records that a background notice came from one session's tab.
    ///
    /// Returns whether a tab was marked. Nothing is marked when the reminder is
    /// switched off, or when the session is not in a tab: a mark belongs to a tab the
    /// user can go back to. The caller decides what is "already seen", because only the
    /// view knows which tab is on screen.
    pub fn note_attention(&mut self, session: SessionId, kind: AttentionKind) -> bool {
        if !self.attention.allows(kind) {
            return false;
        }
        let Some(tab) = self.tab_of_session(session) else {
            return false;
        };
        self.unread.entry(tab).or_default().record(kind);
        true
    }

    /// The background notices one tab is carrying.
    #[must_use]
    pub fn unread(&self, tab: TabId) -> UnreadNotices {
        self.unread.get(&tab).copied().unwrap_or_default()
    }

    /// The background notices one session's tab is carrying.
    #[must_use]
    pub fn session_unread(&self, session: SessionId) -> UnreadNotices {
        self.tab_of_session(session)
            .map(|tab| self.unread(tab))
            .unwrap_or_default()
    }

    /// Clears the notices of one tab, because the user is looking at it.
    ///
    /// Returns whether anything was cleared, which is what tells the caller whether the
    /// marks on screen changed.
    pub fn clear_attention(&mut self, tab: TabId) -> bool {
        self.unread
            .remove(&tab)
            .is_some_and(|notices| !notices.is_empty())
    }

    /// Clears the notices of the tab one session lives in.
    pub fn clear_session_attention(&mut self, session: SessionId) -> bool {
        match self.tab_of_session(session) {
            Some(tab) => self.clear_attention(tab),
            None => false,
        }
    }

    /// Drops notices of tabs that are no longer there.
    ///
    /// A tab id is never reused, so an entry left behind could only make the map grow
    /// while the window stays open.
    fn prune_unread(&mut self) {
        let layout = &self.layout;
        self.unread.retain(|tab, _| layout.tab(*tab).is_some());
    }

    /// The next session splits the active pane instead of opening a tab.
    pub fn arm_split(&mut self, axis: SplitAxis) -> bool {
        self.layout.arm_split(axis)
    }

    /// The next session fills a pane that is already waiting.
    pub fn arm_adopt(&mut self, pane: PaneId) {
        self.layout.arm_adopt(pane);
    }

    /// Forgets a split or adopt that the start did not use.
    pub fn clear_armed(&mut self) {
        self.layout.clear_armed();
    }

    /// Clears any pending split or adopt placement so the next launch opens normally.
    pub fn disarm(&mut self) {
        self.layout.disarm();
    }

    /// Live-merges `source_tab` into the active tab beside its active pane without
    /// disconnecting any session, pruning stale unread notices for the consumed tab.
    pub fn merge_tab_into_active_split(&mut self, source_tab: TabId, axis: SplitAxis) -> bool {
        if !self.layout.merge_tab_into_active_split(source_tab, axis) {
            return false;
        }
        self.prune_unread();
        true
    }

    /// Detaches one pane from a multi-pane tab into a new independent tab without
    /// disconnecting its session, preserving its live session title on the new tab.
    pub fn detach_pane_to_tab(&mut self, pane: PaneId) -> Option<TabId> {
        let session_title = self
            .layout
            .leaves()
            .into_iter()
            .find(|leaf| leaf.id() == pane)
            .and_then(|leaf| leaf.session())
            .and_then(|id| self.session(id))
            .map(|session| session.title().to_owned());
        let new_tab = self.layout.detach_pane_to_tab(pane)?;
        if let Some(title) = session_title {
            self.layout.set_tab_auto_title(new_tab, &title);
        }
        self.prune_unread();
        Some(new_tab)
    }

    /// The layout as a snapshot. No password, socket or process is included.
    ///
    /// Captures this window's layout and optional saved bounds for a v2 snapshot (R5).
    ///
    /// # Errors
    ///
    /// Returns the reason the tree could not be written.
    pub fn capture_window_workspace(
        &self,
        bounds: Option<SavedWindowBounds>,
    ) -> Result<WindowWorkspace, String> {
        let panel = PanelConfig::new(self.context != PanelSection::None, self.context);
        self.layout
            .capture_window(
                |id| {
                    self.session(id)
                        .map(|session| session.title().to_owned())
                        .unwrap_or_else(|| "Session".to_owned())
                },
                panel,
                bounds,
            )
            .map_err(|error| error.to_string())
    }

    /// Captures this window as a single-window snapshot.
    ///
    /// # Errors
    ///
    /// Returns the reason the tree could not be written.
    #[cfg(test)]
    pub fn capture_snapshot(&self) -> Result<WorkspaceSnapshot, String> {
        let window = self.capture_window_workspace(None)?;
        WorkspaceSnapshot::from_windows(vec![window]).map_err(|error| error.to_string())
    }

    /// Replaces the layout with pending panes from a single restored window (R5).
    pub fn install_restored_window(&mut self, restored: &RestoredWindow) {
        self.context = restored.panel().section();
        self.layout.install_restored_window(restored);
    }

    /// Removes and returns one session record without marking it closed so it can
    /// be transferred live to another window (R5).
    pub fn take_session_record(&mut self, id: SessionId) -> Option<Session> {
        let mut sessions = self.sessions.items().to_vec();
        let index = sessions.iter().position(|session| session.id() == id)?;
        let session = sessions.remove(index);
        self.sessions.replace(SectionStatus::Ready, sessions);
        self.connection_waits.remove(&id);
        self.notify_gate.forget(id);
        self.program_titles.remove(&id);
        Some(session)
    }

    /// Inserts a live session record transferred from another window (R5).
    pub fn insert_session_record(&mut self, session: Session) {
        let mut sessions = self.sessions.items().to_vec();
        if !sessions
            .iter()
            .any(|existing| existing.id() == session.id())
        {
            sessions.push(session);
        }
        self.sessions.replace(SectionStatus::Ready, sessions);
    }

    /// Removes and returns unread attention notices for a tab being transferred (R5).
    pub fn take_tab_unread(&mut self, tab: TabId) -> Option<UnreadNotices> {
        self.unread.remove(&tab)
    }

    /// Restores unread attention notices for a tab transferred from another window (R5).
    pub fn restore_tab_unread(&mut self, tab: TabId, notices: UnreadNotices) {
        if !notices.is_empty() {
            self.unread.insert(tab, notices);
        }
    }

    /// Marks only the remote panes whose host is no longer saved.
    pub fn recheck_layout_hosts(&mut self, exists: impl FnMut(HostId) -> bool) {
        self.layout.recheck_hosts(exists);
    }

    /// Advances to the next destination.
    pub fn select_next(&mut self) {
        self.select(self.destination.next());
    }

    /// Goes back to the previous destination.
    pub fn select_previous(&mut self) {
        self.select(self.destination.previous());
    }

    /// UI language.
    pub fn locale(&self) -> Locale {
        self.locale
    }

    /// The active string table.
    pub fn strings(&self) -> &'static Strings {
        self.locale.strings()
    }

    /// Switches the language.
    pub fn toggle_locale(&mut self) {
        self.locale = self.locale.toggle();
    }

    /// Sets the language, as restored from the saved preferences.
    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    /// Sets the text size, as restored from the saved preferences.
    pub fn set_zoom(&mut self, zoom: Zoom) {
        self.zoom = zoom;
    }

    /// The user's interface density preference (R1).
    #[must_use]
    pub fn ui_density(&self) -> UiDensity {
        self.ui_density
    }

    /// The resolved effective interface density currently in use (R1).
    #[must_use]
    pub fn effective_density(&self) -> EffectiveDensity {
        self.effective_density
    }

    /// Sets the user's interface density preference (R1).
    ///
    /// Manual presets take effect immediately; [`UiDensity::Auto`] resolves on the next
    /// [`Self::update_viewport_density`] call.
    pub fn set_ui_density(&mut self, density: UiDensity) {
        self.ui_density = density;
        match density {
            UiDensity::Auto => {}
            UiDensity::Compact => self.effective_density = EffectiveDensity::Compact,
            UiDensity::Regular => self.effective_density = EffectiveDensity::Regular,
            UiDensity::Comfortable => self.effective_density = EffectiveDensity::Comfortable,
        }
    }

    /// Recomputes [`EffectiveDensity`] for the current logical viewport and display scale factor (R1).
    pub fn update_viewport_density(
        &mut self,
        viewport_w: f32,
        viewport_h: f32,
        scale_factor: f32,
    ) -> EffectiveDensity {
        let resolved =
            resolve_effective_density(self.ui_density, viewport_w, viewport_h, scale_factor);
        self.effective_density = resolved;
        resolved
    }

    /// Sets the motion setting, as restored from the saved preferences.
    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
    }

    /// The text-size preference.
    pub fn zoom(&self) -> Zoom {
        self.zoom
    }

    /// Metrics derived from the current text scale and effective interface density.
    pub fn metrics(&self) -> Metrics {
        Metrics::with_density(self.zoom, self.effective_density)
    }

    /// Cycles the text size through 90%, 100%, 115% and 200%.
    ///
    /// One control is easier to explain than a pair of buttons in a shell that only
    /// needs a larger or smaller label. 200% is the ceiling the layout keeps usable.
    pub fn cycle_text_size(&mut self) {
        self.zoom = self.zoom.next();
    }

    /// Whether short interface motion is played. This is not read from the OS.
    pub fn motion(&self) -> Motion {
        self.motion
    }

    /// Switches between full motion and reduced motion.
    pub fn cycle_motion(&mut self) {
        self.motion = self.motion.next();
    }

    /// The notice currently shown, if any.
    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// Removes the notice.
    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// All sessions, in the order they were opened.
    pub fn sessions(&self) -> &Section<Session> {
        &self.sessions
    }

    /// Saved hosts.
    pub fn hosts(&self) -> &Section<HostConfig> {
        &self.hosts
    }

    /// Replaces the saved hosts with what the storage layer really holds.
    ///
    /// The section is only ever filled from a loaded or saved file, so a populated
    /// hosts list cannot appear before a store produced it.
    pub fn replace_hosts(&mut self, status: SectionStatus, items: Vec<HostConfig>) {
        self.hosts.replace(status, items);
    }

    /// Reports that the host file could not be read.
    ///
    /// The list is emptied in the same step: showing the previous records beside a
    /// failure would claim they are still what is on disk.
    pub fn fail_hosts(&mut self, failure: Failure) {
        self.hosts
            .replace(SectionStatus::Failed(failure), Vec::new());
    }

    /// Transfer tasks.
    pub fn transfers(&self) -> &Section<Transfer> {
        &self.transfers
    }

    /// Mirrors the worker queue newest first. Progress ticks usually change a single
    /// row, so retain the paths and checkpoints of every unchanged history item.
    pub fn sync_transfers(&mut self, oldest_first: &[Transfer]) {
        let section = &mut self.transfers;
        section.status = SectionStatus::Ready;
        let rows = &mut section.items;
        if let Some(added) = oldest_first.len().checked_sub(rows.len())
            && rows
                .iter()
                .rev()
                .zip(oldest_first)
                .all(|(old, new)| old.id() == new.id())
        {
            for (old, new) in rows.iter_mut().rev().zip(oldest_first) {
                if old != new {
                    old.clone_from(new);
                }
            }
            if added > 0 {
                rows.splice(0..0, oldest_first.iter().rev().take(added).cloned());
            }
        } else {
            rows.clear();
            rows.extend(oldest_first.iter().rev().cloned());
        }
    }

    /// Saved forwarding rules. Replacing the list does not start a listener.
    pub fn replace_forwards(&mut self, items: Vec<ForwardRule>) {
        self.forwards.replace(SectionStatus::Ready, items);
    }

    /// Sessions that run on this machine.
    pub fn local_sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions
            .items()
            .iter()
            .filter(|session| matches!(session.kind(), SessionKind::Local { .. }))
    }

    /// How a destination should be drawn.
    ///
    /// The local shells destination shares the session section but filters it, so
    /// "no local session" and "no session at all" stay distinguishable.
    pub fn state(&self, destination: Destination) -> SectionState {
        match destination {
            // A failed launch is local. Other local sessions stay listed, and a remote
            // session alone does not make the local page look populated.
            Destination::LocalShells => {
                let any_local = self.local_sessions().next().is_some();
                match self.sessions.status() {
                    SectionStatus::Loading if !any_local => SectionState::Loading,
                    SectionStatus::Failed(_) if !any_local => SectionState::Failed,
                    _ if !any_local => SectionState::Empty,
                    _ => SectionState::Populated,
                }
            }
            Destination::Hosts => self.hosts.state(),
            // One bad launch must not replace the session list with a single failure card.
            Destination::Sessions => match self.sessions.status() {
                SectionStatus::Failed(_) if !self.sessions.items().is_empty() => {
                    SectionState::Populated
                }
                _ => self.sessions.state(),
            },
            Destination::Transfers => self.transfers.state(),
            Destination::Forwards => self.forwards.state(),
            Destination::Settings
            | Destination::Ai
            | Destination::Notes
            | Destination::Monitor
            | Destination::Batch
            | Destination::Logs => SectionState::Populated,
        }
    }

    /// Number of items a destination would list.
    pub fn item_count(&self, destination: Destination) -> usize {
        match destination {
            Destination::LocalShells => self.local_sessions().count(),
            Destination::Hosts => self.hosts.count(),
            Destination::Sessions => self.sessions.count(),
            Destination::Transfers => self.transfers.count(),
            Destination::Forwards => self.forwards.count(),
            Destination::Settings
            | Destination::Ai
            | Destination::Notes
            | Destination::Monitor
            | Destination::Batch
            | Destination::Logs => 0,
        }
    }

    /// The failure behind a destination, when it has one.
    pub fn failure(&self, destination: Destination) -> Option<&Failure> {
        let status = match destination {
            Destination::LocalShells | Destination::Sessions => self.sessions.status(),
            Destination::Hosts => self.hosts.status(),
            Destination::Transfers => self.transfers.status(),
            Destination::Forwards => self.forwards.status(),
            Destination::Settings
            | Destination::Ai
            | Destination::Notes
            | Destination::Monitor
            | Destination::Batch
            | Destination::Logs => {
                return None;
            }
        };
        match status {
            SectionStatus::Failed(failure) => Some(failure),
            _ => None,
        }
    }

    /// Runs the primary action of the current destination.
    ///
    /// A capability this build does not implement reports
    /// [`PrimaryOutcome::Unavailable`] and shows a notice instead of pretending the
    /// action happened.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request_primary(&mut self) -> PrimaryOutcome {
        if !self.can_act(self.destination) {
            self.notice = Some(Notice::UnavailableBuild);
            return PrimaryOutcome::Unavailable;
        }
        PrimaryOutcome::Delegated
    }

    /// Whether the primary action of a destination has an implementation.
    ///
    /// The local terminal can always be attempted: a machine with no shell still
    /// gets a real answer from the launch, which is more honest than greying the
    /// action out. Saving a host is the same kind of action: the store answers
    /// whether it could be written, so the button is never greyed out on a guess.
    /// The other destinations arrive with their own steps.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn can_act(&self, destination: Destination) -> bool {
        matches!(destination, Destination::LocalShells | Destination::Hosts)
    }

    /// Shells that exist on this machine.
    pub fn shells(&self) -> &[LocalShell] {
        &self.shells
    }

    /// Replaces the discovered shells, keeping the selection inside the list.
    #[cfg(test)]
    pub fn set_shells(&mut self, shells: Vec<LocalShell>) {
        self.discovered = shells;
        self.rebuild_shells();
    }

    /// The shells the user configured, in the order they were added (R6).
    pub fn custom_shells(&self) -> &[LocalShell] {
        &self.custom_shells
    }

    /// Replaces the configured shells (R6). Each is marked as configured, and the
    /// default stays the shell of the same name when there still is one.
    pub fn set_custom_shells(&mut self, shells: Vec<LocalShell>) {
        self.custom_shells = shells
            .into_iter()
            .map(|shell| shell.with_kind(shellune_core::LocalShellKind::Custom))
            .collect();
        self.rebuild_shells();
    }

    /// Lists the discovered shells, then the configured ones, and puts the selection
    /// back on the default by its name.
    fn rebuild_shells(&mut self) {
        let mut shells = self.discovered.clone();
        for shell in &self.custom_shells {
            if !shells.iter().any(|known| known.name() == shell.name()) {
                shells.push(shell.clone());
            }
        }
        self.shells = shells;
        self.shell_choice = self
            .default_shell
            .as_deref()
            .and_then(|name| self.shells.iter().position(|shell| shell.name() == name))
            .unwrap_or(0);
    }

    /// The name of the shell the user chose as the default, when one was chosen (R6).
    pub fn default_shell_name(&self) -> Option<&str> {
        self.default_shell.as_deref()
    }

    /// Restores the default shell by its name (R6). A name this machine has no shell
    /// for is kept - another device, or a configured shell added later, may have it -
    /// and the platform default is selected meanwhile.
    pub fn restore_default_shell(&mut self, name: Option<String>) {
        self.default_shell = name;
        self.rebuild_shells();
    }

    /// Index of the shell the primary action starts.
    pub fn shell_choice(&self) -> usize {
        self.shell_choice
    }

    /// The shell the primary action starts.
    pub fn selected_shell(&self) -> Option<&LocalShell> {
        self.shells.get(self.shell_choice)
    }

    /// Chooses which shell the primary action starts, and remembers it as the
    /// default (R6).
    pub fn select_shell(&mut self, index: usize) {
        if let Some(shell) = self.shells.get(index) {
            self.shell_choice = index;
            self.default_shell = Some(shell.name().to_owned());
        }
    }

    /// The full entry of a shell a session was started with: by its name and
    /// program when that entry still exists, else by its program alone. A shell
    /// started with arguments - a WSL distribution, Git Bash, a configured one -
    /// restarts with them (R6).
    pub fn shell_entry(&self, name: Option<&str>, program: &str) -> Option<&LocalShell> {
        name.and_then(|name| {
            self.shells
                .iter()
                .find(|shell| shell.name() == name && shell.program() == program)
        })
        .or_else(|| self.shells.iter().find(|shell| shell.program() == program))
    }

    /// The entry a restored local pane names by its profile (R6): the one with that
    /// name and program, else the one with that name - a profile whose program was
    /// changed since is still that profile.
    pub fn shell_profile(&self, profile: &str, program: Option<&str>) -> Option<&LocalShell> {
        self.shells
            .iter()
            .find(|shell| {
                shell.name() == profile && program.is_none_or(|program| shell.program() == program)
            })
            .or_else(|| self.shells.iter().find(|shell| shell.name() == profile))
    }

    /// The whole entry a local session was started with (R6): what a split, a
    /// duplicate or a reconnect of it starts again, whatever the tab is called now.
    pub fn local_entry(&self, id: SessionId) -> Option<&LocalShell> {
        self.local_entries.get(&id)
    }

    /// Takes the entry of a local session that moves to another window (R5, R6).
    pub fn take_local_entry(&mut self, id: SessionId) -> Option<LocalShell> {
        self.local_entries.remove(&id)
    }

    /// Keeps the entry of a local session that arrived from another window.
    pub fn restore_local_entry(&mut self, id: SessionId, shell: LocalShell) {
        self.local_entries.insert(id, shell);
    }

    /// Font size the terminal starts at and remembers across sessions.
    pub fn local_font_size(&self) -> f32 {
        self.local_font_size
    }

    /// Records the font size the user chose in the terminal.
    pub fn set_local_font_size(&mut self, size: f32) {
        self.local_font_size = shellune_terminal::sanitize_font_size(size);
    }

    /// Creates a session record for anything that is starting, and gives it a pane.
    ///
    /// One entry point for every protocol, so a local shell, an SSH connection, a
    /// desktop and a serial device are registered, listed and placed the same way. The
    /// target is what a later, explicit connect would open; nothing is dialled here.
    pub fn register_session(
        &mut self,
        kind: SessionKind,
        title: &str,
        target: PaneTarget,
    ) -> Session {
        let session = self.register_session_not_started(kind, title, target);
        // A session that is about to be dialled says so, rather than looking idle
        // while a process is on its way.
        self.session_starting(session.id());
        session
    }

    /// Registers a session that has not been started, and gives it a pane.
    ///
    /// The record stays in NotStarted: placing a tab, restoring a layout or saving a
    /// connection opens nothing, so a desktop or serial session can exist as a
    /// record without a worker behind it yet. Starting it is a separate,
    /// explicit step (R18, R21).
    pub fn register_session_not_started(
        &mut self,
        kind: SessionKind,
        title: &str,
        target: PaneTarget,
    ) -> Session {
        let session = Session::new(kind, title);
        let mut sessions = self.sessions.items().to_vec();
        sessions.push(session.clone());
        self.sessions.replace(SectionStatus::Ready, sessions);
        self.layout.attach(session.id(), target, session.title());
        session
    }

    /// Records that a registered session is now being started.
    ///
    /// Returns whether the record moved: a session that is already connecting, live
    /// or closed is left as it is, so a second start cannot restart a live one.
    pub fn session_starting(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| session.begin_connecting().is_ok())
    }

    /// Creates a session record for a local shell that is starting.
    pub fn register_local_session(&mut self, shell: &LocalShell) -> Session {
        let session = self.register_session(
            SessionKind::Local {
                shell: Some(shell.program().to_owned()),
            },
            shell.name(),
            local_pane_target(shell),
        );
        self.local_entries.insert(session.id(), shell.clone());
        session
    }

    /// Creates a session record for a host that is being connected to.
    ///
    /// The record starts in `Connecting`, so a host that never answers is listed
    /// as a session that did not open rather than one that is live.
    pub fn register_remote_session(&mut self, host: &HostConfig) -> Session {
        self.register_session(
            SessionKind::Remote { host: host.id() },
            host.name(),
            PaneTarget::remote(host.id()),
        )
    }

    /// What one session can really do, from the protocol it was started with (R18).
    ///
    /// The single place a surface asks "may this session have files, batch, forwarding
    /// or X11?" instead of matching the session kind itself. A session the shell no
    /// longer has offers nothing, which is what a stale id deserves.
    #[must_use]
    pub fn capabilities(&self, id: SessionId) -> shellune_core::SessionCapabilities {
        match self.session(id) {
            Some(session) => shellune_core::SessionCapabilities::of_kind(session.kind()),
            // A stale id allows nothing. Answering with a protocol's set would have
            // offered a session that is gone the files, batch or forwarding of one
            // that is not.
            None => shellune_core::SessionCapabilities::none(),
        }
    }

    /// The status every surface states for one session.
    #[must_use]
    pub fn status(&self, id: SessionId) -> Option<SessionStatus> {
        self.session(id).map(SessionStatus::of)
    }

    /// Records that a remote session was offered an identity to verify.
    ///
    /// Split out from [Self::session_verified_and_authenticated] because a desktop
    /// connection reports the steps one at a time: the certificate question, the
    /// sign-in and the desktop being built are three moments a user watches, so the
    /// record keeps them apart too (R19).
    pub fn session_verifying_host(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| session.begin_host_verification().is_ok())
    }

    /// Records that a remote session is signing in.
    pub fn session_authenticating(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| session.begin_authentication().is_ok())
    }

    /// Records that a remote session verified the host identity and authenticated.
    ///
    /// The two steps are one call because they happen in one place: the user
    /// answered the identity question and the server accepted the credentials.
    pub fn session_verified_and_authenticated(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| {
            session.begin_host_verification().is_ok() && session.begin_authentication().is_ok()
        })
    }

    /// Records that a local session reached the live state.
    pub fn session_connected(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| session.connected().is_ok())
    }

    /// Records why a session stopped being live.
    pub fn session_failed(&mut self, id: SessionId, failure: SessionFailure) -> bool {
        // The program that named the window is gone with the session, so the tab
        // goes back to the session's own name.
        self.program_titles.remove(&id);
        self.transition(id, |session| {
            if session.state().was_live() {
                session.disconnected(failure).is_ok()
            } else {
                session.fail(failure).is_ok()
            }
        })
    }

    /// Replaces the reason an ended session states.
    ///
    /// Used when a reconnect is refused: the session stays ended, but the reason now says
    /// that another attempt cannot work, so the surface can name the step that does (R12).
    pub fn session_end_restated(&mut self, id: SessionId, failure: SessionFailure) -> bool {
        self.transition(id, |session| session.restate_end(failure).is_ok())
    }

    /// Records that the user closed a session.
    pub fn session_closed(&mut self, id: SessionId) -> bool {
        let closed = self.transition(id, |session| session.close().is_ok());
        self.program_titles.remove(&id);
        if closed {
            self.layout.detach_session(id);
            self.prune_unread();
        }
        closed
    }

    /// Records a failure that stopped a shell from starting at all.
    ///
    /// No session is created for a process that never ran, so there is no phantom
    /// terminal. The sessions that are already open are kept: one wrong shell path
    /// says nothing about the terminals that are running, and dropping them would
    /// close what the user did not ask to close.
    pub fn fail_local_start(&mut self, failure: Failure) {
        let sessions = self.sessions.items().to_vec();
        self.sessions
            .replace(SectionStatus::Failed(failure), sessions);
    }

    /// Drops a launch failure once a later start really produced a session.
    ///
    /// The failure belonged to the launch, not to the sessions that are open. Leaving
    /// the section failed would keep a banner over terminals that started afterwards.
    pub fn clear_session_failure(&mut self) {
        if matches!(self.sessions.status(), SectionStatus::Failed(_)) {
            let items = self.sessions.items().to_vec();
            self.sessions.replace(SectionStatus::Ready, items);
        }
    }

    /// Records the title the program in a session gave its window, already cleaned;
    /// `None` when it took it back. Only a live session keeps one. Returns whether
    /// the stored title changed, so a caller redraws only for a real change.
    pub fn set_program_title(&mut self, id: SessionId, title: Option<String>) -> bool {
        let live = self
            .session(id)
            .is_some_and(|session| !session.state().is_terminal());
        match title {
            Some(title) if live => {
                if self.program_titles.get(&id) == Some(&title) {
                    false
                } else {
                    self.program_titles.insert(id, title);
                    true
                }
            }
            _ => self.program_titles.remove(&id).is_some(),
        }
    }

    /// The title the program in a session gave its window, if it gave one.
    ///
    /// Untrusted text: show it only beside the session's own name.
    #[must_use]
    pub fn program_title(&self, id: SessionId) -> Option<&str> {
        self.program_titles.get(&id).map(String::as_str)
    }

    /// Replaces the session list, for the model tests that pin one rule at a time.
    #[cfg(test)]
    pub fn set_sessions_for_test(&mut self, sessions: Vec<Session>) {
        self.sessions.replace(SectionStatus::Ready, sessions);
    }

    /// One session, by identity.
    #[must_use]
    pub fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions
            .items()
            .iter()
            .find(|session| session.id() == id)
    }

    /// Whether an event from one process of a session still belongs to it.
    ///
    /// True only for the process the session currently runs: a late event from a
    /// process that ended, or from one that a reconnect replaced, is not.
    #[must_use]
    pub fn session_accepts_event(&self, tag: shellune_core::EventTag) -> bool {
        self.session(tag.session)
            .is_some_and(|session| session.accepts_event(tag.generation))
    }

    /// Drops a record for a session whose process never ran.
    ///
    /// A shell that refused to start is not a session: the user did not get a
    /// terminal, so leaving a record behind would list something that never existed.
    /// Only an attempt that never became live may be forgotten this way.
    pub fn session_forgotten(&mut self, id: SessionId) {
        self.layout.detach_session(id);
        self.prune_unread();
        self.forget_session_record(id);
    }

    /// Undoes an adopt whose process never started.
    ///
    /// The leaf goes back to waiting, with the target it had. A launch that opened
    /// a new tab is not this case: [`Self::session_forgotten`] still removes it.
    pub(super) fn revert_failed_adopt(
        &mut self,
        id: SessionId,
        held: &super::layout::HeldLeaf,
    ) -> bool {
        if !self.layout.revert_adopted(id, held) {
            return false;
        }
        self.forget_session_record(id);
        true
    }

    fn forget_session_record(&mut self, id: SessionId) {
        self.connection_waits.remove(&id);
        self.program_titles.remove(&id);
        self.local_entries.remove(&id);
        let remaining: Vec<Session> = self
            .sessions
            .items()
            .iter()
            .filter(|session| session.id() != id)
            .cloned()
            .collect();
        let status = match self.sessions.status() {
            SectionStatus::Failed(_) => self.sessions.status().clone(),
            _ => SectionStatus::Ready,
        };
        self.sessions.replace(status, remaining);
    }

    /// The sessions whose tab was closed: records the user can remove.
    pub fn closed_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .items()
            .iter()
            .filter(|session| matches!(session.state(), SessionState::Closed))
            .map(Session::id)
            .collect()
    }

    /// Removes the record of a session whose tab was closed.
    ///
    /// Only a closed session may go: a record that still has a tab is what the tab
    /// reports from, so removing it would leave a terminal nobody can describe.
    /// Returns whether the record was removed.
    pub fn session_removed(&mut self, id: SessionId) -> bool {
        let closed = self
            .session(id)
            .is_some_and(|session| matches!(session.state(), SessionState::Closed));
        if closed {
            self.session_forgotten(id);
        }
        closed
    }

    /// Records that the user asked a session that ended to start another process.
    ///
    /// The record is the same one, so the tab keeps its name and its position; the
    /// generation moves on, which is what ends the previous process' claim on it.
    ///
    /// Returns whether the session could be restarted: a live, pending or closed one
    /// cannot.
    pub fn session_reconnecting(&mut self, id: SessionId) -> bool {
        self.transition(id, |session| session.begin_reconnect().is_ok())
    }

    pub fn connection_wait(&self, id: SessionId) -> Option<&super::ConnectionWait> {
        self.connection_waits.get(&id)
    }

    pub fn reset_connection_wait(&mut self, id: SessionId) {
        self.connection_waits
            .insert(id, super::ConnectionWait::new());
    }

    fn transition(&mut self, id: SessionId, change: impl FnOnce(&mut Session) -> bool) -> bool {
        let Some(session) = self
            .sessions
            .items_mut()
            .iter_mut()
            .find(|session| session.id() == id)
        else {
            return false;
        };
        if !change(session) {
            return false;
        }
        match session.state() {
            SessionState::Connecting => self.reset_connection_wait(id),
            SessionState::VerifyingHost | SessionState::Authenticating => {}
            _ => {
                self.connection_waits.remove(&id);
            }
        }
        true
    }
}

/// What a pane started from `shell` saves in the layout (R6).
///
/// The program always; the profile name only when the program alone does not say
/// which entry it was - arguments, a working directory, an environment or a
/// discovered or configured kind - so two WSL distributions in one tab restore as
/// themselves. A plain program saves no name, and a layout of only those keeps the
/// format an earlier build reads.
fn local_pane_target(shell: &LocalShell) -> PaneTarget {
    let described_by_program = shell.args().is_empty()
        && shell.cwd().is_none()
        && shell.env().is_empty()
        && *shell.kind() == shellune_core::LocalShellKind::Builtin;
    let profile = (!described_by_program).then(|| shell.name().to_owned());
    PaneTarget::local_profile(Some(shell.program().to_owned()), profile)
}

#[cfg(test)]
mod tests {
    use super::sanitize_diagnostic;

    #[test]
    fn sanitize_diagnostic_redacts_common_password_and_url_forms() {
        assert_eq!(
            sanitize_diagnostic("auth failed (pwd=s3cr3t, retries=2)"),
            "auth failed (pwd=<hidden>, retries=2)"
        );
        assert_eq!(
            sanitize_diagnostic("auth failed (PASSWD=hunter2; host=desk)"),
            "auth failed (PASSWD=<hidden>; host=desk)"
        );
        assert_eq!(
            sanitize_diagnostic("rdp://alice:topsecret@10.0.0.8:3389?token=abc123&pwd=xyz"),
            "rdp://10.0.0.8:3389?token=<hidden>&pwd=<hidden>"
        );
        assert_eq!(
            sanitize_diagnostic("passphrase=my-phrase secret=shh password=pw"),
            "passphrase=<hidden> secret=<hidden> password=<hidden>"
        );
        assert_eq!(
            sanitize_diagnostic("connection reset by peer"),
            "connection reset by peer"
        );
    }

    #[test]
    fn a_session_shows_three_notifications_per_window_and_counts_the_rest() {
        use super::{NOTIFY_WINDOW, NotifyAdmission, NotifyGate};
        let mut gate = NotifyGate::default();
        let a = shellune_core::SessionId::new();
        let b = shellune_core::SessionId::new();
        let start = std::time::Instant::now();
        for _ in 0..3 {
            assert_eq!(gate.admit(a, start), NotifyAdmission::Show { held_back: 0 });
        }
        assert_eq!(gate.admit(a, start), NotifyAdmission::HeldBack);
        assert_eq!(gate.admit(a, start), NotifyAdmission::HeldBack);
        // Another session has its own budget.
        assert_eq!(gate.admit(b, start), NotifyAdmission::Show { held_back: 0 });
        // Once the window has passed, the next one is shown and says two were held.
        let later = start + NOTIFY_WINDOW;
        assert_eq!(gate.admit(a, later), NotifyAdmission::Show { held_back: 2 });
        assert_eq!(gate.admit(a, later), NotifyAdmission::Show { held_back: 0 });
        gate.forget(a);
        assert_eq!(gate.admit(a, later), NotifyAdmission::Show { held_back: 0 });
    }

    #[test]
    fn the_long_command_threshold_stays_in_range_and_decides_what_is_long() {
        use super::{MAX_LONG_COMMAND_SECS, MIN_LONG_COMMAND_SECS, NotifySettings};
        assert_eq!(NotifySettings::clamp_secs(0), MIN_LONG_COMMAND_SECS);
        assert_eq!(NotifySettings::clamp_secs(99_999), MAX_LONG_COMMAND_SECS);
        assert_eq!(NotifySettings::clamp_secs(45), 45);
        let settings = NotifySettings::default();
        assert_eq!(settings.long_command_secs, 10);
        assert!(!settings.is_long(std::time::Duration::from_millis(9_999)));
        assert!(settings.is_long(std::time::Duration::from_secs(10)));
    }

    #[test]
    fn workspace_merge_detach_and_disarm_preserve_sessions_and_snapshot() {
        use super::{AttentionKind, HostConfig, SplitAxis, Workspace};
        let mut ws = Workspace::new();
        let host_a = HostConfig::new(
            "prod-app".to_owned(),
            "10.0.0.10".to_owned(),
            22,
            "ops".to_owned(),
        )
        .expect("host a");
        let host_b = HostConfig::new(
            "prod-db".to_owned(),
            "10.0.0.11".to_owned(),
            22,
            "ops".to_owned(),
        )
        .expect("host b");

        let sess_a = ws.register_remote_session(&host_a).id();
        let tab_a = ws.tab_of_session(sess_a).expect("tab a");
        let sess_b = ws.register_remote_session(&host_b).id();
        let tab_b = ws.tab_of_session(sess_b).expect("tab b");
        let pane_b = ws.layout().active_pane().expect("pane b");
        assert!(ws.note_attention(sess_b, AttentionKind::Bell));
        assert!(!ws.unread(tab_b).is_empty());

        // Focus tab_a and merge tab_b into it on the right.
        assert!(ws.layout_mut().focus_session(sess_a));
        assert!(ws.merge_tab_into_active_split(tab_b, SplitAxis::LeftRight));
        assert_eq!(ws.layout().tabs().len(), 1);
        assert_eq!(ws.tab_of_session(sess_a), Some(tab_a));
        assert_eq!(ws.tab_of_session(sess_b), Some(tab_a));
        assert!(ws.unread(tab_b).is_empty(), "consumed tab unread is pruned");

        // Detach pane_b back to its own tab and verify its automatic title & snapshot.
        let detached = ws
            .detach_pane_to_tab(pane_b)
            .expect("detaching pane_b creates a tab");
        assert_eq!(ws.layout().tabs().len(), 2);
        assert_eq!(ws.tab_of_session(sess_b), Some(detached));
        assert_eq!(
            ws.layout().tab(detached).expect("detached").title(),
            "prod-db"
        );

        // Arming and disarming prevents an accidental split on the next session.
        assert!(ws.arm_split(SplitAxis::TopBottom));
        ws.disarm();
        let host_c = HostConfig::new(
            "staging".to_owned(),
            "10.0.0.12".to_owned(),
            22,
            "ops".to_owned(),
        )
        .expect("host c");
        let _sess_c = ws.register_remote_session(&host_c).id();
        assert_eq!(ws.layout().tabs().len(), 3);
        assert!(ws.capture_snapshot().is_ok());
    }
}
