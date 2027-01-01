//! The file view of one remote session: a local directory and that session's SFTP
//! directory, each with its own path, request number and listing (R8).
//!
//! The state machine that decides what a directory listing may say lives in
//! shellune-core, because it has to be testable without a window. What lives here is
//! the wiring. A session keeps two browsers and nothing is shared with another session:
//!
//! * the link to that session's own connection, so the remote side never re-authenticates;
//! * a local filesystem channel that answers the same requests, so there is no second protocol;
//! * each browser's path, request number and listing, plus the host the remote path belongs to.
//!
//! The view asks for entries only after a real answer: pump() applies what came back
//! and reports whether anything changed, and a request that could not even be
//! delivered is turned into a connection failure for that one source. A failure of one
//! source does not clear the other, and neither becomes a failure of the terminal.
//!
//! A change is answered by a report, then the same source is listed again. The report
//! says what happened; only the next listing says what the directory holds now.

mod bookmarks;
pub mod columns;
pub mod external_edit;
pub mod preview;
mod rows;
pub mod search;
pub use rows::{FileRow, PARENT_NAME};

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use indexmap::IndexSet;
use std::path::{Path, PathBuf};

use shellune_core::{
    BrowseFailure, BrowseRequest, BrowseResponse, BrowseState, DirEntry, FileBrowser, FileKind,
    MutationAction, MutationOutcome, MutationStep, NameProblem, SessionId, TransferProtocol,
    is_single_name, join_path, normalize_path, parent_path,
};
use shellune_ssh::{FileLink, FileOpRequest, FileOpResponse, RemoteFileMeta};

use crate::copy::Strings;
use crate::transfers::{PathProblem, TransferProblem};

/// Where a file view sends its requests and reads the answers.
///
/// The real implementation is the session's connection ([FileLink]); a test supplies
/// its own, which is what makes the view's behaviour observable without a server.
pub trait BrowseChannel {
    /// Asks for something, returning whether the request left this process.
    fn send(&mut self, request: BrowseRequest) -> bool;
    /// Every answer that arrived since the last call.
    fn drain(&mut self) -> Vec<BrowseResponse>;
    /// Sends an extended file operation (`CreateEmptyFile`, `DownloadToTemp`, `UploadFromTemp`).
    fn send_op(&mut self, _request: FileOpRequest) -> bool {
        false
    }
    /// Every extended file operation response that arrived since the last call.
    fn drain_ops(&mut self) -> Vec<FileOpResponse> {
        Vec::new()
    }
    /// Requests cancellation of an in-flight extended file operation (R4).
    fn cancel_op(&mut self, _request: u64) {}
}

impl BrowseChannel for FileLink {
    fn send(&mut self, request: BrowseRequest) -> bool {
        FileLink::send(self, request)
    }

    fn drain(&mut self) -> Vec<BrowseResponse> {
        FileLink::drain(self)
    }

    fn send_op(&mut self, request: FileOpRequest) -> bool {
        FileLink::send_op(self, request)
    }

    fn drain_ops(&mut self) -> Vec<FileOpResponse> {
        FileLink::drain_ops(self)
    }

    fn cancel_op(&mut self, request: u64) {
        FileLink::cancel_op(self, request);
    }
}

/// Which directory a file view is asking about.
///
/// Local and remote stay separate values: a narrow window may show only one of them,
/// but it never folds the two into a single identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileSource {
    /// A directory on this computer.
    Local,
    /// A directory on the session's own SSH connection.
    Remote,
}

/// One control of the file view the keyboard can stop on, in the order the page
/// draws them (R4).
///
/// The window does not hand out a collection-wide tab order: the column that holds the
/// keyboard keeps it and offers its own controls, and each of them is a stop here. The
/// list is what `files_key` steps through, so a failed read of a server without an SFTP
/// subsystem really does reach its two typed-path entries with the keyboard alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilesStop {
    /// The column itself: the listing, or the card that says why there is none. The
    /// keyboard arrives here and Page Up/Down turns what it holds.
    Body,
    /// One command of the row the keyboard is on, counted from its left. The listing
    /// offers them only while such a row exists, so a hidden command is never a stop.
    RowAction(usize),
    /// The toolbar's upload entry (the typed local path).
    ToolbarUpload,
    /// The toolbar's download entry, drawn where a failed read left no row to pick.
    ToolbarDownload,
    /// The toolbar's icon that unfolds the filter.
    FilterToggle,
    /// The toolbar's "⋯" menu, which holds what the two rows do not draw.
    More,
    /// The failed read's typed-path upload entry.
    CardUpload,
    /// The failed read's typed-path download entry.
    CardDownload,
    /// The question's local path field.
    QuestionLocal,
    /// The question's remote path field.
    QuestionRemote,
    /// The question's SFTP choice.
    QuestionSftp,
    /// The question's SCP choice.
    QuestionScp,
    /// The question's recursive switch, drawn once SCP is the chosen protocol.
    QuestionRecursive,
    /// The question's confirming button.
    QuestionConfirm,
    /// The question's cancelling button.
    QuestionCancel,
    /// The field that filters one column's names (R14).
    ///
    /// It is a stop of its own so a column can be filtered with the keyboard alone:
    /// Tab reaches the field, typing narrows the list, and the keys it does not use
    /// step back out to the column.
    Filter,
    /// The switch that makes the remote column follow the shell's directory (R15).
    ///
    /// It is a stop of its own so following can be turned off or taken back without a
    /// pointer, which matters when the reported directory is one this account may not
    /// read: the switch is how the user takes over.
    Follow,
    /// The transfer strip: the failure and its retry or cancel. Page Up/Down turn the
    /// strip when the row is taller than the slice the window keeps for it (R4).
    Transfers,
    /// The session bar's switch back to the terminal, which is how the view is left: the
    /// file view takes the terminal's place, so the way back has to be reachable with the
    /// keyboard as well as by Escape (R4).
    Close,
}

/// What the follow switch of one session is doing (R15).
///
/// The state is per session and per directory report, so two servers on two
/// connections cannot describe each other's directories, and a file view says why it
/// is not following instead of showing a path nobody reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowNote {
    /// Following, and the shell of this session has not stated where it is yet.
    ///
    /// The listing keeps whatever the server really returned; it is not relabelled as
    /// the login directory and it is not filled from ordinary output.
    NoReport,
    /// Following, and the listing shows where the shell said it is.
    Following { path: String },
    /// Following was turned off because the user browsed somewhere by hand.
    Manual,
    /// The reported directory could not be read, so the last readable one is shown.
    Unreadable { path: String },
}

/// What one column orders its listing by (R14).
///
/// Ordering and filtering are the column's own: a name sorted on this computer says
/// nothing about the server's column, and a filter typed into one of them must not
/// hide rows of the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    /// By name, ignoring case; the default.
    Name,
    /// By the POSIX permission bits the server reported.
    Permissions,
    /// By the owning user the server reported.
    Owner,
    /// By the owning group the server reported.
    Group,
    /// By the size the server reported.
    Size,
    /// By when the entry last changed.
    Modified,
}

/// How one column orders its listing: a key and a direction.
///
/// Folders stay first whichever way the column is sorted, because a listing is a
/// workspace first: the folder a reader is about to open is not ranked against the
/// files beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSort {
    key: SortKey,
    descending: bool,
}

impl FileSort {
    /// The default of every column: names, A to Z.
    #[must_use]
    pub fn name() -> Self {
        Self {
            key: SortKey::Name,
            descending: false,
        }
    }

    /// What the column orders by.
    #[must_use]
    pub fn key(self) -> SortKey {
        self.key
    }

    /// Whether the order runs backwards.
    #[must_use]
    pub fn descending(self) -> bool {
        self.descending
    }

    /// The order a header press asks for: this key ascending, or the other way round
    /// when the column is already sorted by it.
    #[must_use]
    pub fn pressed(self, key: SortKey) -> Self {
        if self.key == key {
            Self {
                key,
                descending: !self.descending,
            }
        } else {
            // A time is asked for to find what changed last, so it starts newest first;
            // a name or a size starts at the small end.
            Self {
                key,
                descending: key == SortKey::Modified,
            }
        }
    }
}

/// Sharing the ordered set lets drag handles take an immutable snapshot
/// without copying every selected name for each visible row.
pub type FileMarks = Rc<IndexSet<String>>;

/// How many directories one column keeps in its recent list.
const RECENT_DIRECTORY_LIMIT: usize = 8;

/// A navigation a column asked for and has not seen answered yet.
enum PendingMove {
    Back {
        target: String,
        pushed_forward: Option<String>,
    },
    Forward {
        target: String,
        pushed_back: Option<String>,
    },
}

/// Back, forward and recent directories of one column (R4).
///
/// Only a directory the server (or this computer) really listed becomes current or
/// recent: a failed answer restores the stacks it came from instead of recording a
/// place that could not be opened.
#[derive(Default)]
struct DirectoryHistory {
    back: Vec<String>,
    forward: Vec<String>,
    recent: Vec<String>,
    current: Option<String>,
    pending: Option<PendingMove>,
}

impl DirectoryHistory {
    fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    fn request_back(&mut self) -> Option<String> {
        self.cancel_pending();
        let target = self.back.pop()?;
        let pushed_forward = self.current.clone();
        if let Some(current) = &pushed_forward {
            self.forward.push(current.clone());
        }
        self.pending = Some(PendingMove::Back {
            target: target.clone(),
            pushed_forward,
        });
        Some(target)
    }

    fn request_forward(&mut self) -> Option<String> {
        self.cancel_pending();
        let target = self.forward.pop()?;
        let pushed_back = self.current.clone();
        if let Some(current) = &pushed_back {
            self.back.push(current.clone());
        }
        self.pending = Some(PendingMove::Forward {
            target: target.clone(),
            pushed_back,
        });
        Some(target)
    }

    fn cancel_pending(&mut self) {
        match self.pending.take() {
            Some(PendingMove::Back {
                target,
                pushed_forward,
            }) => {
                if let Some(pushed) = pushed_forward
                    && self.forward.last() == Some(&pushed)
                {
                    self.forward.pop();
                }
                self.back.push(target);
            }
            Some(PendingMove::Forward {
                target,
                pushed_back,
            }) => {
                if let Some(pushed) = pushed_back
                    && self.back.last() == Some(&pushed)
                {
                    self.back.pop();
                }
                self.forward.push(target);
            }
            None => {}
        }
    }

    fn observe_success(&mut self, path: &str) {
        let matched = matches!(
            &self.pending,
            Some(PendingMove::Back { target, .. } | PendingMove::Forward { target, .. })
                if target == path
        );
        if matched {
            self.pending = None;
            self.current = Some(path.to_owned());
        } else {
            self.cancel_pending();
            let previous = self.current.replace(path.to_owned());
            if let Some(previous) = previous
                && previous != path
            {
                self.back.push(previous);
                self.forward.clear();
            }
        }
        self.recent.retain(|dir| dir != path);
        self.recent.insert(0, path.to_owned());
        self.recent.truncate(RECENT_DIRECTORY_LIMIT);
    }

    fn observe_failure(&mut self, path: &str) {
        let pending_failed = matches!(
            &self.pending,
            Some(PendingMove::Back { target, .. } | PendingMove::Forward { target, .. })
                if target == path
        );
        if pending_failed || self.pending.is_some() {
            self.cancel_pending();
        }
    }
}

/// One browsable session: the remote connection, the local disk, and both views.
pub struct SessionFiles {
    remote: Box<dyn BrowseChannel>,
    local: Box<dyn BrowseChannel>,
    // Keep the request sequence for the lifetime of the channel, including
    // across panel closes. The browsers themselves drop their listings on close.
    open: bool,
    remote_browser: FileBrowser,
    local_browser: FileBrowser,
    bookmarks: bookmarks::ConnectionBookmarks,
    search: Option<search::FileSearch>,
    reveal: Option<search::Reveal>,
    local_last_good: Option<String>,
    /// Which source a narrow window shows. A wide window shows both.
    shown: FileSource,
    local_selected: Option<String>,
    remote_selected: Option<String>,
    /// Whether the remote column follows this session's own shell (R15).
    follow: bool,
    /// The last directory the shell of this session stated, usable or not tried yet.
    ///
    /// Only OSC 7 puts a value here: output that looks like a path never does.
    reported: Option<String>,
    /// The last remote directory the server really listed.
    ///
    /// It is where following returns to when a reported directory cannot be read, so a
    /// refused path does not leave the column showing nothing.
    last_good: Option<String>,
    /// The directory a follow request is waiting for, so its answer can be told apart
    /// from an answer to a request the user made.
    follow_target: Option<String>,
    /// What is said beside the follow switch.
    note: FollowNote,
    /// Whether a directory report arrived while this session was not the active pane
    /// and still has to be followed once it is (R15).
    ///
    /// The report is kept either way; this only records that the listing and the note
    /// are behind it, so the column cannot claim to follow a directory it is not showing.
    deferred_follow: bool,
    /// How the local column orders its own listing (R14).
    local_sort: FileSort,
    /// How the remote column orders its own listing (R14).
    remote_sort: FileSort,
    /// The text the local column keeps only names containing (R14).
    local_filter: String,
    /// The text the remote column keeps only names containing (R14).
    remote_filter: String,
    /// Whether the local column includes dotfiles (names starting with `.`).
    local_show_hidden: bool,
    /// Whether the remote column includes dotfiles (names starting with `.`).
    remote_show_hidden: bool,
    /// The local entries the user marked, in the order they were marked (R14).
    ///
    /// The mark is separate from the row the keyboard is on: one row is where typing
    /// and opening happen, and the marks are what a batch action acts on.
    local_marked: FileMarks,
    /// The remote entries the user marked, in the order they were marked (R14).
    remote_marked: FileMarks,
    local_rows: rows::RowCache,
    remote_rows: rows::RowCache,
    /// Local deletions still to send, one at a time (R14).
    ///
    /// A browser answers one request at a time, so a batch is a queue rather than
    /// several requests at once: each deletion is sent when the previous one and its
    /// listing have been answered.
    local_pending: VecDeque<DeleteTarget>,
    /// Remote deletions still to send, one at a time (R14).
    remote_pending: VecDeque<DeleteTarget>,
    /// Stable key of the saved host this session belongs to, for remembered directories.
    host_key: Option<String>,
    /// Optional SFTP starting directory configured on the host (R4).
    remote_start: Option<String>,
    /// Last local directory remembered for this host (R4).
    remembered_local: Option<String>,
    /// Last remote directory remembered for this host (R4).
    remembered_remote: Option<String>,
    /// Back, forward and recent directories of the local column (R4).
    local_history: DirectoryHistory,
    /// Back, forward and recent directories of the remote column (R4).
    remote_history: DirectoryHistory,
    /// Directory a fallback is waiting to confirm for the local column (R4).
    local_fallback: Option<String>,
    /// Directory a fallback is waiting to confirm for the remote column (R4).
    remote_fallback: Option<String>,
    /// A directory that could not be opened, said beside the local column (R4).
    local_notice: Option<String>,
    /// A directory that could not be opened, said beside the remote column (R4).
    remote_notice: Option<String>,
}

impl SessionFiles {
    fn prune_hidden_selection(&mut self, source: FileSource) {
        let (filter, show_hidden, cursor, marks) = match source {
            FileSource::Local => (
                &self.local_filter,
                self.local_show_hidden,
                &mut self.local_selected,
                &mut self.local_marked,
            ),
            FileSource::Remote => (
                &self.remote_filter,
                self.remote_show_hidden,
                &mut self.remote_selected,
                &mut self.remote_marked,
            ),
        };
        let needle = filter.trim().to_lowercase();
        let keep = |name: &String| rows::visible(name, &needle, show_hidden);
        if cursor.as_ref().is_some_and(|name| !keep(name)) {
            *cursor = None;
        }
        if !marks.is_empty() && (!show_hidden || !needle.is_empty()) {
            Rc::make_mut(marks).retain(keep);
        }
    }

    /// Whether this session's remote file browser is currently open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    fn history(&self, source: FileSource) -> &DirectoryHistory {
        match source {
            FileSource::Local => &self.local_history,
            FileSource::Remote => &self.remote_history,
        }
    }

    fn history_mut(&mut self, source: FileSource) -> &mut DirectoryHistory {
        match source {
            FileSource::Local => &mut self.local_history,
            FileSource::Remote => &mut self.remote_history,
        }
    }

    fn fallback_mut(&mut self, source: FileSource) -> &mut Option<String> {
        match source {
            FileSource::Local => &mut self.local_fallback,
            FileSource::Remote => &mut self.remote_fallback,
        }
    }

    fn notice_slot_mut(&mut self, source: FileSource) -> &mut Option<String> {
        match source {
            FileSource::Local => &mut self.local_notice,
            FileSource::Remote => &mut self.remote_notice,
        }
    }

    fn notice(&self, source: FileSource) -> Option<&str> {
        match source {
            FileSource::Local => self.local_notice.as_deref(),
            FileSource::Remote => self.remote_notice.as_deref(),
        }
    }

    /// A hand-picked directory ends any pending history move and clears the fallback
    /// notice; a failed startup directory is news only until the user moves on.
    fn prepare_navigation(&mut self, source: FileSource) {
        self.history_mut(source).cancel_pending();
        *self.notice_slot_mut(source) = None;
        *self.fallback_mut(source) = None;
    }
}

/// Process-global monotonic counter for extended SFTP file operation request IDs so
/// concurrent operations across sibling windows can never collide on tab transfer (R5).
static NEXT_OP_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_op_request_id() -> u64 {
    NEXT_OP_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Every browsable session and which of them show a file view.
pub struct FileViews {
    sessions: HashMap<SessionId, SessionFiles>,
    default_local_show_hidden: bool,
    default_remote_show_hidden: bool,
    pending_ops: Vec<(SessionId, FileSource, FileOpResponse)>,
    /// Last local directory remembered for each saved host id (R4, device-local).
    remembered_local: BTreeMap<String, String>,
    /// Last remote directory remembered for each saved host id (R4, device-local).
    remembered_remote: BTreeMap<String, String>,
}

impl Default for FileViews {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            default_local_show_hidden: true,
            default_remote_show_hidden: true,
            pending_ops: Vec::new(),
            remembered_local: BTreeMap::new(),
            remembered_remote: BTreeMap::new(),
        }
    }
}

impl FileViews {
    /// No file view, and no browsable session.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that a session's connection can browse directories.
    ///
    /// The host and address are kept with the link so a view can never show a path
    /// without naming the machine it is on. The local side is this computer; it does
    /// not use the session's credentials.
    pub fn attach(
        &mut self,
        session: SessionId,
        host: impl Into<String>,
        target: impl Into<String>,
        channel: Box<dyn BrowseChannel>,
    ) {
        self.sessions.insert(
            session,
            SessionFiles {
                remote: channel,
                local: Box::new(LocalFs::new()),
                open: false,
                remote_browser: FileBrowser::new(session, host, target),
                local_browser: FileBrowser::new(session, machine_name(), "local"),
                bookmarks: Default::default(),
                search: None,
                reveal: None,
                local_last_good: None,
                shown: FileSource::Remote,
                local_selected: None,
                remote_selected: None,
                // Following is what a file view is for: it starts on, and a shell that
                // has said nothing leaves the note saying so (R15).
                follow: true,
                reported: None,
                last_good: None,
                follow_target: None,
                note: FollowNote::NoReport,
                deferred_follow: false,
                local_sort: FileSort::name(),
                remote_sort: FileSort::name(),
                local_filter: String::new(),
                remote_filter: String::new(),
                local_show_hidden: self.default_local_show_hidden,
                remote_show_hidden: self.default_remote_show_hidden,
                local_marked: Default::default(),
                remote_marked: Default::default(),
                local_rows: Default::default(),
                remote_rows: Default::default(),
                local_pending: VecDeque::new(),
                remote_pending: VecDeque::new(),
                host_key: None,
                remote_start: None,
                remembered_local: None,
                remembered_remote: None,
                local_history: DirectoryHistory::default(),
                remote_history: DirectoryHistory::default(),
                local_fallback: None,
                remote_fallback: None,
                local_notice: None,
                remote_notice: None,
            },
        );
    }

    /// Binds a session to its saved host and its remembered/start folder (R4).
    ///
    /// Remembered directories stay device-local; the start folder is the host's own
    /// optional preference. A blank start folder is no preference at all.
    pub fn configure_host(
        &mut self,
        session: SessionId,
        host_key: Option<String>,
        remote_start: Option<String>,
    ) {
        let remembered_local = host_key
            .as_ref()
            .and_then(|key| self.remembered_local.get(key).cloned());
        let remembered_remote = host_key
            .as_ref()
            .and_then(|key| self.remembered_remote.get(key).cloned());
        let Some(files) = self.sessions.get_mut(&session) else {
            return;
        };
        files.host_key = host_key;
        files.remote_start = remote_start
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty());
        files.remembered_local = remembered_local;
        files.remembered_remote = remembered_remote;
    }

    /// Replaces the remembered directory maps loaded from this device's preferences (R4).
    pub fn set_remembered_directories(
        &mut self,
        local: BTreeMap<String, String>,
        remote: BTreeMap<String, String>,
    ) {
        self.remembered_local = local;
        self.remembered_remote = remote;
        let local = &self.remembered_local;
        let remote = &self.remembered_remote;
        for files in self.sessions.values_mut() {
            if let Some(key) = &files.host_key {
                files.remembered_local = local.get(key).cloned();
                files.remembered_remote = remote.get(key).cloned();
            }
        }
    }

    /// Last local directories remembered per saved host, for preferences (R4).
    #[must_use]
    pub fn remembered_local_directories(&self) -> &BTreeMap<String, String> {
        &self.remembered_local
    }

    /// Last remote directories remembered per saved host, for preferences (R4).
    #[must_use]
    pub fn remembered_remote_directories(&self) -> &BTreeMap<String, String> {
        &self.remembered_remote
    }

    /// Replaces the local channel, for a test or a capture that scripts this computer.
    ///
    /// The remote channel is left as it was: a script for one source must not become
    /// the other source's answers.
    #[cfg(any(test, feature = "test-support"))]
    pub fn attach_local_for_test(&mut self, session: SessionId, channel: Box<dyn BrowseChannel>) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.local = channel;
        }
    }

    /// Detaches one session's live file browser state and any queued extended file op
    /// responses belonging to it so they move intact to another window without dropping
    /// already-queued responses or closing the SFTP channel (R5).
    pub fn take_session(
        &mut self,
        session: SessionId,
    ) -> (Option<SessionFiles>, Vec<(FileSource, FileOpResponse)>) {
        let mut moved_ops = Vec::new();
        let mut kept_ops = Vec::with_capacity(self.pending_ops.len());
        for (id, source, response) in self.pending_ops.drain(..) {
            if id == session {
                moved_ops.push((source, response));
            } else {
                kept_ops.push((id, source, response));
            }
        }
        self.pending_ops = kept_ops;
        (self.sessions.remove(&session), moved_ops)
    }

    /// Re-attaches a session's live file browser state transferred from another window (R5).
    pub fn insert_session(&mut self, session: SessionId, files: SessionFiles) {
        self.sessions.insert(session, files);
    }

    /// Re-inserts queued extended file op responses migrated with a detached session (R5).
    pub fn push_pending_ops(&mut self, session: SessionId, ops: Vec<(FileSource, FileOpResponse)>) {
        for (source, response) in ops {
            self.pending_ops.push((session, source, response));
        }
    }

    /// Whether any extended file op responses are currently queued waiting for processing.
    #[must_use]
    pub fn has_pending_ops(&self) -> bool {
        !self.pending_ops.is_empty()
    }

    /// Whether this session has a connection that can browse directories.
    #[must_use]
    pub fn can_browse(&self, session: SessionId) -> bool {
        self.sessions.contains_key(&session)
    }

    /// Whether the file view of a session is open.
    #[must_use]
    pub fn is_open(&self, session: SessionId) -> bool {
        self.sessions.get(&session).is_some_and(|files| files.open)
    }

    /// Whether any file view is open, which is when polling is worth its timer.
    #[must_use]
    pub fn any_open(&self) -> bool {
        self.sessions.values().any(|files| files.open)
    }

    /// The remote view of one session, when it is open.
    #[must_use]
    pub fn browser(&self, session: SessionId) -> Option<&FileBrowser> {
        self.browser_in(session, FileSource::Remote)
    }

    /// The view of one source, when the file view is open.
    #[must_use]
    pub fn browser_in(&self, session: SessionId, source: FileSource) -> Option<&FileBrowser> {
        let files = self.sessions.get(&session)?;
        files.open.then_some(match source {
            FileSource::Local => &files.local_browser,
            FileSource::Remote => &files.remote_browser,
        })
    }

    /// What the last remote change really did, when one was attempted.
    #[must_use]
    pub fn outcome(&self, session: SessionId) -> Option<&MutationOutcome> {
        self.outcome_in(session, FileSource::Remote)
    }

    /// What the last change of one source really did.
    #[must_use]
    pub fn outcome_in(&self, session: SessionId, source: FileSource) -> Option<&MutationOutcome> {
        self.browser_in(session, source)?.last_outcome()
    }

    /// Which source a narrow window is showing.
    #[must_use]
    pub fn shown(&self, session: SessionId) -> Option<FileSource> {
        let files = self.sessions.get(&session)?;
        files.open.then_some(files.shown)
    }

    /// Shows one source in a narrow window, without changing the other source's path.
    pub fn show(&mut self, session: SessionId, source: FileSource) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.open {
            return false;
        }
        files.shown = source;
        true
    }

    /// The entry the keyboard is acting on, when one is chosen.
    #[must_use]
    pub fn selected(&self, session: SessionId, source: FileSource) -> Option<&str> {
        let files = self.sessions.get(&session)?;
        match source {
            FileSource::Local => files.local_selected.as_deref(),
            FileSource::Remote => files.remote_selected.as_deref(),
        }
    }

    /// Remembers which entry the keyboard acts on. `None` clears the choice.
    pub fn select(&mut self, session: SessionId, source: FileSource, name: Option<String>) {
        let Some(files) = self.sessions.get_mut(&session) else {
            return;
        };
        match source {
            FileSource::Local => files.local_selected = name,
            FileSource::Remote => files.remote_selected = name,
        }
    }

    /// How one column orders its listing (R14).
    ///
    /// Each column keeps its own order, per session, so sorting the server's files
    /// leaves this computer's column alone and a layout switch changes nothing.
    #[must_use]
    pub fn sort_of(&self, session: SessionId, source: FileSource) -> Option<FileSort> {
        let files = self.sessions.get(&session)?;
        files.open.then_some(())?;
        Some(match source {
            FileSource::Local => files.local_sort,
            FileSource::Remote => files.remote_sort,
        })
    }

    /// Orders one column by a key, the way a press on that column's header asks for.
    ///
    /// Returns whether the order changed, so the window redraws only when it did.
    pub fn sort_by(&mut self, session: SessionId, source: FileSource, key: SortKey) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.open {
            return false;
        }
        let slot = match source {
            FileSource::Local => &mut files.local_sort,
            FileSource::Remote => &mut files.remote_sort,
        };
        let next = slot.pressed(key);
        if *slot == next {
            return false;
        }
        *slot = next;
        true
    }

    /// The text one column keeps only matching names of (R14).
    #[must_use]
    pub fn filter_of(&self, session: SessionId, source: FileSource) -> Option<&str> {
        let files = self.sessions.get(&session)?;
        files.open.then_some(())?;
        Some(match source {
            FileSource::Local => &files.local_filter,
            FileSource::Remote => &files.remote_filter,
        })
    }

    /// Filters one column by a name fragment, ignoring case.
    ///
    /// Returns whether the text changed. The listing itself is not re-read: a filter is
    /// a way of reading what the server already sent, so typing into it costs no round
    /// trip.
    pub fn set_filter(
        &mut self,
        session: SessionId,
        source: FileSource,
        text: impl Into<String>,
    ) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.open {
            return false;
        }
        let text = text.into();
        let slot = match source {
            FileSource::Local => &mut files.local_filter,
            FileSource::Remote => &mut files.remote_filter,
        };
        if *slot == text {
            return false;
        }
        *slot = text;
        files.prune_hidden_selection(source);
        true
    }

    /// Whether one column includes dotfiles (entries whose name starts with `.`).
    #[must_use]
    pub fn show_hidden(&self, session: SessionId, source: FileSource) -> bool {
        let Some(files) = self.sessions.get(&session) else {
            return true;
        };
        match source {
            FileSource::Local => files.local_show_hidden,
            FileSource::Remote => files.remote_show_hidden,
        }
    }

    /// Default dotfile visibility applied to newly opened sessions and persisted to preferences (R9).
    #[must_use]
    pub fn default_show_hidden(&self, source: FileSource) -> bool {
        match source {
            FileSource::Local => self.default_local_show_hidden,
            FileSource::Remote => self.default_remote_show_hidden,
        }
    }

    /// Updates default dotfile visibility (loaded from `Preferences`) and syncs existing sessions.
    pub fn set_default_show_hidden(&mut self, local: bool, remote: bool) {
        self.default_local_show_hidden = local;
        self.default_remote_show_hidden = remote;
        for files in self.sessions.values_mut() {
            files.local_show_hidden = local;
            files.remote_show_hidden = remote;
            files.prune_hidden_selection(FileSource::Local);
            files.prune_hidden_selection(FileSource::Remote);
        }
    }

    /// Toggles whether one column shows dotfiles and remembers the preference for new sessions (R9).
    pub fn toggle_show_hidden(&mut self, session: SessionId, source: FileSource) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return self.default_show_hidden(source);
        };
        let slot = match source {
            FileSource::Local => &mut files.local_show_hidden,
            FileSource::Remote => &mut files.remote_show_hidden,
        };
        *slot = !*slot;
        let next = *slot;
        files.prune_hidden_selection(source);
        match source {
            FileSource::Local => self.default_local_show_hidden = next,
            FileSource::Remote => self.default_remote_show_hidden = next,
        }
        next
    }

    /// The rows one column shows: its listing, filtered by the column's own text and
    /// ordered by the column's own sort (R14).
    ///
    /// Nothing is invented here: every row is an entry the server or this computer
    /// really returned, kept in the order the column asks for.
    #[must_use]
    pub fn rows(&self, session: SessionId, source: FileSource) -> rows::FileRows<'_> {
        let Some(files) = self.sessions.get(&session).filter(|files| files.open) else {
            return Default::default();
        };
        let (browser, cache, sort, filter, hidden) = match source {
            FileSource::Local => (
                &files.local_browser,
                &files.local_rows,
                files.local_sort,
                &files.local_filter,
                files.local_show_hidden,
            ),
            FileSource::Remote => (
                &files.remote_browser,
                &files.remote_rows,
                files.remote_sort,
                &files.remote_filter,
                files.remote_show_hidden,
            ),
        };
        let Some(listing) = browser.state().listing() else {
            return Default::default();
        };
        let has_parent = parent_path(listing.path()).is_some();
        cache.rows(listing.entries(), sort, filter, hidden, has_parent)
    }

    /// Number of visible entries and total entries, including hidden files.
    #[must_use]
    pub fn counts(&self, session: SessionId, source: FileSource) -> Option<(usize, usize)> {
        let total = self
            .browser_in(session, source)?
            .state()
            .listing()?
            .entries()
            .len();
        Some((self.rows(session, source).len(), total))
    }

    /// The entries one column has marked, in the order they were marked (R14).
    #[must_use]
    pub fn marked(&self, session: SessionId, source: FileSource) -> FileMarks {
        let Some(files) = self.sessions.get(&session) else {
            return Default::default();
        };
        match source {
            FileSource::Local => files.local_marked.clone(),
            FileSource::Remote => files.remote_marked.clone(),
        }
    }

    /// Whether one entry of a column is marked.
    #[must_use]
    pub fn is_marked(&self, session: SessionId, source: FileSource, name: &str) -> bool {
        let Some(files) = self.sessions.get(&session) else {
            return false;
        };
        match source {
            FileSource::Local => files.local_marked.contains(name),
            FileSource::Remote => files.remote_marked.contains(name),
        }
    }

    /// Adds one entry to a column's marks, or takes it out. Returns whether it is
    /// marked now.
    ///
    /// Only an entry the listing really holds can be marked: a mark on a name that is
    /// not there would be a batch action about a file nothing can reach.
    pub fn toggle_mark(&mut self, session: SessionId, source: FileSource, name: &str) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let present = side_mut(files, source).is_some_and(|browser| browser.entry(name).is_some());
        if !present {
            return false;
        }
        let marks = match source {
            FileSource::Local => &mut files.local_marked,
            FileSource::Remote => &mut files.remote_marked,
        };
        let marks = Rc::make_mut(marks);
        if marks.shift_remove(name) {
            false
        } else {
            marks.insert(name.to_owned());
            true
        }
    }

    /// Marks the rows from the one the keyboard is on to the clicked one, both
    /// included (R14).
    ///
    /// The range is the rows in the order the column shows them, so Shift+click marks
    /// what the reader sees between the two rows and not what the server happened to
    /// send between them.
    pub fn mark_range(&mut self, session: SessionId, source: FileSource, from: &str, to: &str) {
        let rows = self.rows(session, source);
        let Some(start) = rows.iter().position(|row| row.name() == from) else {
            return;
        };
        let Some(end) = rows.iter().position(|row| row.name() == to) else {
            return;
        };
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let names = rows
            .iter()
            .skip(start)
            .take(end - start + 1)
            .map(|row| row.name().to_owned())
            .collect();
        self.set_marked(session, source, names);
    }

    /// Replaces one column's marks.
    fn set_marked(&mut self, session: SessionId, source: FileSource, names: IndexSet<String>) {
        let Some(files) = self.sessions.get_mut(&session) else {
            return;
        };
        let marks = match source {
            FileSource::Local => &mut files.local_marked,
            FileSource::Remote => &mut files.remote_marked,
        };
        *marks = Rc::new(names);
    }

    /// Drops one column's marks. Returns whether it had any.
    pub fn clear_marked(&mut self, session: SessionId, source: FileSource) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let marks = match source {
            FileSource::Local => &mut files.local_marked,
            FileSource::Remote => &mut files.remote_marked,
        };
        let had = !marks.is_empty();
        *marks = Default::default();
        had
    }

    /// Marks every row one column shows, or drops the marks (R14).
    pub fn mark_all(&mut self, session: SessionId, source: FileSource, on: bool) -> bool {
        if !on {
            return self.clear_marked(session, source);
        }
        let names: IndexSet<String> = self
            .rows(session, source)
            .iter()
            .map(|row| row.name().to_owned())
            .collect();
        if names.is_empty() || names.iter().eq(self.marked(session, source).iter()) {
            return false;
        }
        self.set_marked(session, source, names);
        true
    }

    /// Asks one source to delete several entries, one request at a time (R14).
    ///
    /// Every name is checked against the listing on screen before anything is sent, so
    /// a batch cannot name an entry that is not there. The first request leaves now and
    /// the rest follow as each answer lands, because a browser holds one request at a
    /// time and a second one would drop the first one's report.
    ///
    /// # Errors
    ///
    /// Returns [`NameProblem`] when there is no listing, when the batch is empty, or
    /// when one of the names is no longer in the directory on screen.
    pub fn delete_many(
        &mut self,
        session: SessionId,
        source: FileSource,
        targets: &[DeleteTarget],
    ) -> Result<usize, NameProblem> {
        let Some(files) = self.sessions.get_mut(&session) else {
            return Err(NameProblem::NoDirectory);
        };
        let Some(browser) = side_mut(files, source) else {
            return Err(NameProblem::NoDirectory);
        };
        let listing = browser.state().listing().ok_or(NameProblem::NoDirectory)?;
        if targets.is_empty() {
            return Err(NameProblem::Missing);
        }
        let present: HashMap<_, _> = listing
            .entries()
            .iter()
            .map(|entry| (entry.name(), entry.kind()))
            .collect();
        if targets
            .iter()
            .any(|target| present.get(target.name.as_str()) != Some(&target.kind))
        {
            return Err(NameProblem::Missing);
        }
        let queue = match source {
            FileSource::Local => &mut files.local_pending,
            FileSource::Remote => &mut files.remote_pending,
        };
        queue.clear();
        queue.extend(targets.iter().cloned());
        advance_deletions(files, source);
        Ok(targets.len())
    }

    /// The local directory on screen, as a path of this computer.
    ///
    /// `None` when that directory has not been listed, or when the path is the
    /// Windows drive list, which is not a folder a file can be written into.
    #[must_use]
    pub fn local_os_directory(&self, session: SessionId) -> Option<PathBuf> {
        let path = self
            .browser_in(session, FileSource::Local)?
            .current_directory()?;
        local_protocol_to_os(path)
    }

    /// Opens both sources of a session.
    ///
    /// Re-read each last confirmed directory. Following a shell takes precedence
    /// over a remembered location. No cached listing can authorize an action.
    pub fn open(&mut self, session: SessionId) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.open {
            files.open = true;
            files.deferred_follow = false;
            files.local_fallback = None;
            files.remote_fallback = None;
            files.local_notice = None;
            files.remote_notice = None;
            let request = if let Some(path) = files.reported.clone().filter(|_| files.follow) {
                files.follow_target = Some(path.clone());
                files.note = FollowNote::Following { path: path.clone() };
                files.remote_browser.begin_list(path)
            } else if let Some(path) = files
                .last_good
                .clone()
                .or_else(|| files.remembered_remote.clone())
                .or_else(|| files.remote_start.clone())
            {
                // The remembered or configured start folder is tried before the login
                // directory; an unreadable one falls back with a notice below. The
                // browser normalizes the path, so the pending value is normalized too.
                let path = normalize_path(&path);
                files.remote_fallback = Some(path.clone());
                files.remote_browser.begin_list(path)
            } else {
                files.remote_browser.begin_home()
            };
            let _ = deliver(files, FileSource::Remote, request);
            let request = if let Some(path) = files
                .local_last_good
                .clone()
                .or_else(|| files.remembered_local.clone())
            {
                let path = normalize_path(&path);
                files.local_fallback = Some(path.clone());
                files.local_browser.begin_list(path)
            } else {
                files.local_browser.begin_home()
            };
            let _ = deliver(files, FileSource::Local, request);
        }
        self.is_open(session)
    }

    /// Opens the file view (if closed) and requests the remote listing at `remote_path` (R10).
    ///
    /// Disables OSC-7 shell following on the remote browser so the explicit mount jump is
    /// not immediately replaced by a shell directory report.
    pub fn open_at(&mut self, session: SessionId, remote_path: &str) -> bool {
        let path = remote_path.trim();
        if path.is_empty() {
            return false;
        }
        let is_open = self.sessions.get(&session).is_some_and(|f| f.open);
        if is_open {
            return self.list_at(session, FileSource::Remote, path);
        }
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        files.open = true;
        files.deferred_follow = false;
        files.follow = false;
        files.follow_target = None;
        files.note = FollowNote::Manual;
        files.prepare_navigation(FileSource::Remote);
        files.prepare_navigation(FileSource::Local);
        let remote_req = files.remote_browser.begin_list(path);
        let remote_sent = deliver(files, FileSource::Remote, remote_req);
        let local_req = if let Some(local_path) = files
            .local_last_good
            .clone()
            .or_else(|| files.remembered_local.clone())
        {
            let local_path = normalize_path(&local_path);
            files.local_fallback = Some(local_path.clone());
            files.local_browser.begin_list(local_path)
        } else {
            files.local_browser.begin_home()
        };
        let _ = deliver(files, FileSource::Local, local_req);
        remote_sent
    }

    /// Closes both sources, keeping the connection for a later open.
    pub fn close(&mut self, session: SessionId) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.open = false;
            files.bookmarks.cancel_all();
            files.remote_browser.clear_view();
            files.local_browser.clear_view();
            files.follow_target = None;
            files.search = None;
            files.reveal = None;
            files.local_selected = None;
            files.remote_selected = None;
            // The entries the marks and the queue name are gone with the listing: a
            // reopened view cannot act on a row it has not read yet (R14).
            files.local_marked = Default::default();
            files.remote_marked = Default::default();
            files.remote_rows.invalidate();
            files.local_rows.invalidate();
            files.local_pending.clear();
            files.remote_pending.clear();
            files.local_history.cancel_pending();
            files.remote_history.cancel_pending();
            files.local_fallback = None;
            files.remote_fallback = None;
            files.local_notice = None;
            files.remote_notice = None;
        }
    }

    /// Forgets a session entirely, which is what a closed connection does.
    ///
    /// The connection ends with the session, so both listings end with it: a path
    /// that nothing backs would keep showing files the user cannot reach.
    pub fn detach(&mut self, session: SessionId) -> bool {
        let had_view = self.is_open(session);
        self.sessions.remove(&session);
        had_view
    }

    /// Asks for the parent of the remote directory shown.
    pub fn up(&mut self, session: SessionId) -> bool {
        self.up_in(session, FileSource::Remote)
    }

    /// Asks for the parent of one source.
    ///
    /// Asking by hand is what turns following off for the remote side: the user chose
    /// this directory, and the next `cd` in the shell must not take it away (R15).
    pub fn up_in(&mut self, session: SessionId, source: FileSource) -> bool {
        // A step the browser cannot take - the column is already at the root, and there
        // is no parent to ask for - is not the user choosing a directory, so following
        // stays on. Turning it off there would leave the switch saying the user took
        // over while nothing moved (R15).
        if let Some(files) = self.sessions.get_mut(&session) {
            files.prepare_navigation(source);
        }
        let moved = self.ask_in(session, source, |browser| browser.up());
        if moved {
            self.stop_following(session, source);
        }
        moved
    }

    /// Asks again for the remote directory shown.
    pub fn refresh(&mut self, session: SessionId) -> bool {
        self.refresh_in(session, FileSource::Remote)
    }

    /// Asks again for one source. The next listing, not the previous one, is truth.
    pub fn refresh_in(&mut self, session: SessionId, source: FileSource) -> bool {
        self.ask_in(session, source, |browser| Some(browser.refresh()))
    }

    /// Whether one column can step back to a directory it visited before (R4).
    #[must_use]
    pub fn can_back_in(&self, session: SessionId, source: FileSource) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|files| files.open && files.history(source).can_back())
    }

    /// Whether one column can step forward again after going back (R4).
    #[must_use]
    pub fn can_forward_in(&self, session: SessionId, source: FileSource) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|files| files.open && files.history(source).can_forward())
    }

    /// The directories one column visited recently, newest first (R4).
    #[must_use]
    pub fn recent_in(&self, session: SessionId, source: FileSource) -> Vec<String> {
        self.sessions
            .get(&session)
            .filter(|files| files.open)
            .map(|files| files.history(source).recent.clone())
            .unwrap_or_default()
    }

    /// A directory that could not be opened as the remembered or start folder, when
    /// the column fell back to its default folder (R4).
    #[must_use]
    pub fn directory_notice(&self, session: SessionId, source: FileSource) -> Option<&str> {
        self.sessions
            .get(&session)
            .filter(|files| files.open)
            .and_then(|files| files.notice(source))
    }

    /// Steps one column back to the previous directory it really listed (R4).
    pub fn back_in(&mut self, session: SessionId, source: FileSource) -> bool {
        self.history_move(session, source, true)
    }

    /// Steps one column forward again after going back (R4).
    pub fn forward_in(&mut self, session: SessionId, source: FileSource) -> bool {
        self.history_move(session, source, false)
    }

    fn history_move(&mut self, session: SessionId, source: FileSource, back: bool) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.open {
            return false;
        }
        let target = if back {
            files.history_mut(source).request_back()
        } else {
            files.history_mut(source).request_forward()
        };
        let Some(target) = target else {
            return false;
        };
        *files.notice_slot_mut(source) = None;
        *files.fallback_mut(source) = None;
        let Some(browser) = side_mut(files, source) else {
            files.history_mut(source).cancel_pending();
            return false;
        };
        let request = browser.begin_list(target);
        let sent = deliver(files, source, request);
        if sent {
            self.stop_following(session, source);
        } else {
            files.history_mut(source).cancel_pending();
        }
        sent
    }

    /// A missing root has no parent to go up to. Ask the channel for its own
    /// home directory, without guessing a local or remote login path.
    pub fn home_in(&mut self, session: SessionId, source: FileSource) {
        self.stop_following(session, source);
        if let Some(files) = self.sessions.get_mut(&session) {
            files.prepare_navigation(source);
        }
        self.ask_in(session, source, |browser| Some(browser.begin_home()));
    }

    /// Whether the remote column of this session follows its own shell (R15).
    #[must_use]
    pub fn follows(&self, session: SessionId) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|files| files.follow)
    }

    /// What the follow switch of this session is doing, when it has a view at all.
    #[must_use]
    pub fn follow_note(&self, session: SessionId) -> Option<FollowNote> {
        let files = self.sessions.get(&session)?;
        // A session with no view has nothing to say about following: no switch is
        // drawn for it.
        files.open.then_some(())?;
        Some(files.note.clone())
    }

    /// Turns following on or off for one session.
    ///
    /// Turning it on returns to the directory the shell last reported, which is the
    /// reason a switch exists: the user browsed away by hand and now wants the
    /// terminal's directory back. Returning `true` means a listing was asked for.
    pub fn set_follow(&mut self, session: SessionId, on: bool) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !on {
            files.follow = false;
            files.follow_target = None;
            files.note = FollowNote::Manual;
            return false;
        }
        files.bookmarks.cancel(FileSource::Remote);
        files.follow = true;
        match files.reported.clone() {
            Some(path) => follow_to(files, &path),
            None => {
                files.note = FollowNote::NoReport;
                false
            }
        }
    }

    /// Records a working directory the shell of one session stated with OSC 7 (R15).
    ///
    /// `active` says whether this is the pane the user is working in. A split tab or
    /// a background tab can hold a terminal of another session, and only the active
    /// pane of this session may move this session's listing; the report is still
    /// remembered, so turning following back on goes to where the shell now is.
    ///
    /// Returns whether a listing was asked for.
    pub fn note_terminal_directory(
        &mut self,
        session: SessionId,
        path: &str,
        active: bool,
    ) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        files.reported = Some(path.to_owned());
        if !files.follow {
            return false;
        }
        if files.note
            == (FollowNote::Unreadable {
                path: path.to_owned(),
            })
        {
            // The same directory the server refused once is not asked for again on
            // every prompt: the note stays until the shell moves somewhere else.
            return false;
        }
        if !files.open {
            // Nothing is open, so there is no listing to move; the report is kept for
            // the open that follows.
            files.note = FollowNote::Following {
                path: path.to_owned(),
            };
            return false;
        }
        if !active {
            // Another pane of the tab is the one being typed into, so this session's
            // listing is left where it is. The report is remembered and followed once
            // this session is the active one again, so the switch cannot say "following"
            // while the listing shows a directory the shell already left (R15).
            files.deferred_follow = true;
            return false;
        }
        follow_to(files, path)
    }

    /// Follows a directory report that arrived while its session was not the active
    /// pane (R15).
    ///
    /// Called with the session the user is working in, so a report of a background tab
    /// moves nothing: only coming back to that session does.
    pub fn catch_up_follow(&mut self, active: Option<SessionId>) -> bool {
        let Some(session) = active else {
            return false;
        };
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.deferred_follow {
            return false;
        }
        if !files.open || !files.follow {
            files.deferred_follow = false;
            return false;
        }
        let Some(path) = files.reported.clone() else {
            files.deferred_follow = false;
            return false;
        };
        files.deferred_follow = false;
        follow_to(files, &path)
    }

    /// Turns following off because the user browsed by hand (R15).
    fn stop_following(&mut self, session: SessionId, source: FileSource) {
        if source != FileSource::Remote {
            return;
        }
        let Some(files) = self.sessions.get_mut(&session) else {
            return;
        };
        if !files.follow {
            return;
        }
        files.follow = false;
        files.follow_target = None;
        files.note = FollowNote::Manual;
    }

    /// Opens one remote entry.
    pub fn enter(&mut self, session: SessionId, name: &str) -> bool {
        self.enter_in(session, FileSource::Remote, name)
    }

    /// Opens one entry of one source.
    ///
    /// Opening a row is browsing by hand, so the remote side stops following (R15).
    pub fn enter_in(&mut self, session: SessionId, source: FileSource, name: &str) -> bool {
        if name != PARENT_NAME
            && let Some(files) = self.sessions.get_mut(&session)
        {
            files.prepare_navigation(source);
        }
        // Only a row this source really opened is browsing by hand: a click on a file,
        // or on a folder that is no longer there, must not stop following either.
        let opened = self.ask_in(session, source, |browser| browser.open(name));
        if opened {
            self.stop_following(session, source);
        }
        opened
    }

    /// Asks one source to list an absolute path it already speaks.
    ///
    /// Remote paths are POSIX. Local paths are the protocol form [`local_protocol_to_os`]
    /// reverses, so a breadcrumb cannot point the remote browser at a local disk.
    pub fn list_at(&mut self, session: SessionId, source: FileSource, path: &str) -> bool {
        self.stop_following(session, source);
        if let Some(files) = self.sessions.get_mut(&session) {
            files.prepare_navigation(source);
        }
        self.ask_in(session, source, |browser| Some(browser.begin_list(path)))
    }

    /// Asks for a new remote directory called name.
    pub fn create_directory(&mut self, session: SessionId, name: &str) -> Result<(), NameProblem> {
        self.create_directory_in(session, FileSource::Remote, name)
    }

    /// Asks one source for a new directory. A refused name sends nothing.
    pub fn create_directory_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: &str,
    ) -> Result<(), NameProblem> {
        self.mutate_in(session, source, |browser| browser.create_directory(name))
    }

    /// Asks to rename one remote entry.
    pub fn rename(&mut self, session: SessionId, from: &str, to: &str) -> Result<(), NameProblem> {
        self.rename_in(session, FileSource::Remote, from, to)
    }

    /// Asks one source to rename one entry.
    pub fn rename_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        from: &str,
        to: &str,
    ) -> Result<(), NameProblem> {
        self.mutate_in(session, source, |browser| browser.rename(from, to))
    }

    /// Asks to change POSIX permissions of one remote entry.
    pub fn set_permissions(
        &mut self,
        session: SessionId,
        name: &str,
        mode: u32,
    ) -> Result<(), NameProblem> {
        self.set_permissions_in(session, FileSource::Remote, name, mode)
    }

    /// Asks one source to change POSIX permissions of one entry.
    pub fn set_permissions_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: &str,
        mode: u32,
    ) -> Result<(), NameProblem> {
        self.set_permissions_recursive_in(session, source, name, mode, false)
    }

    /// Asks one source to change POSIX permissions of one entry, and of a directory's
    /// contents when `recursive` is set.
    pub fn set_permissions_recursive_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: &str,
        mode: u32,
        recursive: bool,
    ) -> Result<(), NameProblem> {
        self.set_permissions_many_in(session, source, &[name.to_owned()], mode, recursive)
    }

    /// Asks one source to change POSIX permissions of several entries in one request,
    /// and of each directory's contents when `recursive` is set.
    pub fn set_permissions_many_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        names: &[String],
        mode: u32,
        recursive: bool,
    ) -> Result<(), NameProblem> {
        self.mutate_in(session, source, |browser| {
            browser.set_permissions_many(names, mode, recursive)
        })
    }

    /// Runs one change and delivers it to that source only.
    fn mutate_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        ask: impl FnOnce(&mut FileBrowser) -> Result<BrowseRequest, NameProblem>,
    ) -> Result<(), NameProblem> {
        let Some(files) = self.sessions.get_mut(&session) else {
            return Err(NameProblem::NoDirectory);
        };
        let request = {
            let Some(browser) = side_mut(files, source) else {
                return Err(NameProblem::NoDirectory);
            };
            ask(browser)?
        };
        deliver(files, source, request);
        Ok(())
    }

    /// Creates a new empty regular file in the currently open directory of `source` (R9).
    pub fn create_empty_file_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: &str,
    ) -> Result<u64, NameProblem> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(NameProblem::Empty);
        }
        if matches!(trimmed, "." | "..") {
            return Err(NameProblem::Navigation);
        }
        if !is_single_name(trimmed) {
            return Err(NameProblem::Separator);
        }
        let directory = {
            let Some(browser) = self.browser_in(session, source) else {
                return Err(NameProblem::NoDirectory);
            };
            let Some(dir) = browser.current_directory() else {
                return Err(NameProblem::NoDirectory);
            };
            dir.to_owned()
        };
        let request = next_op_request_id();
        let Some(files) = self.sessions.get_mut(&session) else {
            return Err(NameProblem::NoDirectory);
        };
        let channel = match source {
            FileSource::Local => &mut files.local,
            FileSource::Remote => &mut files.remote,
        };
        let ok = channel.send_op(FileOpRequest::CreateEmptyFile {
            request,
            directory,
            name: trimmed.to_owned(),
        });
        if !ok {
            self.pending_ops.push((
                session,
                source,
                FileOpResponse::Failed {
                    request,
                    failure: BrowseFailure::ConnectionLost {
                        reason: "the connection is no longer open".to_owned(),
                    },
                },
            ));
        }
        Ok(request)
    }

    /// Downloads a remote file to a controlled local temporary path for preview or external edit (R9).
    pub fn download_to_temp(
        &mut self,
        session: SessionId,
        remote_path: String,
        local_temp_path: PathBuf,
        max_bytes: Option<u64>,
    ) -> Option<u64> {
        let request = next_op_request_id();
        let files = self.sessions.get_mut(&session)?;
        let ok = files.remote.send_op(FileOpRequest::DownloadToTemp {
            request,
            remote_path,
            local_temp_path,
            max_bytes,
        });
        if !ok {
            self.pending_ops.push((
                session,
                FileSource::Remote,
                FileOpResponse::Failed {
                    request,
                    failure: BrowseFailure::ConnectionLost {
                        reason: "the connection is no longer open".to_owned(),
                    },
                },
            ));
        }
        Some(request)
    }

    /// Uploads an edited local temp file back to `remote_path` with mtime/size conflict protection (R9).
    pub fn upload_from_temp(
        &mut self,
        session: SessionId,
        local_temp_path: PathBuf,
        remote_path: String,
        expected: RemoteFileMeta,
        force: bool,
    ) -> Option<u64> {
        let request = next_op_request_id();
        let files = self.sessions.get_mut(&session)?;
        let ok = files.remote.send_op(FileOpRequest::UploadFromTemp {
            request,
            local_temp_path,
            remote_path,
            expected,
            force,
        });
        if !ok {
            self.pending_ops.push((
                session,
                FileSource::Remote,
                FileOpResponse::Failed {
                    request,
                    failure: BrowseFailure::ConnectionLost {
                        reason: "the connection is no longer open".to_owned(),
                    },
                },
            ));
        }
        Some(request)
    }

    /// Requests cooperative cancellation of a queued or in-flight remote file op (R4).
    pub fn cancel_remote_op(&mut self, session: SessionId, request: u64) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.remote.cancel_op(request);
        }
    }

    /// Takes any arrived extended file operation responses since the last call.
    pub fn take_op_responses(&mut self) -> Vec<(SessionId, FileSource, FileOpResponse)> {
        std::mem::take(&mut self.pending_ops)
    }

    /// Applies every answer that arrived, returning whether anything changed.
    ///
    /// Each source is applied on its own. A change is followed by a fresh listing of
    /// that same source, so a remote failure cannot replace the local directory and a
    /// local change is not treated as something the server confirmed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        self.pump_preserving(|_, _| false)
    }

    /// While an action references a visible row, delay the refresh owed by
    /// a cancelled bookmark until that action has released the row.
    pub fn pump_preserving(&mut self, in_use: impl Fn(SessionId, FileSource) -> bool) -> bool {
        let mut changed = false;
        let mut remembered_updates: Vec<(String, FileSource, String)> = Vec::new();
        for (&session_id, files) in &mut self.sessions {
            let remote = pump_side(files, FileSource::Remote);
            if remote.changed {
                changed = true;
            }
            if let Some((source, path)) = remote.remembered
                && let Some(key) = files.host_key.clone()
            {
                remembered_updates.push((key, source, path));
            }
            let local = pump_side(files, FileSource::Local);
            if local.changed {
                changed = true;
            }
            if let Some((source, path)) = local.remembered
                && let Some(key) = files.host_key.clone()
            {
                remembered_updates.push((key, source, path));
            }
            for response in files.remote.drain_ops() {
                self.pending_ops
                    .push((session_id, FileSource::Remote, response));
                changed = true;
            }
            for response in files.local.drain_ops() {
                self.pending_ops
                    .push((session_id, FileSource::Local, response));
                changed = true;
            }
            // A batch of deletions sends its next request only once the one before it
            // and its listing have been answered (R14).
            if advance_deletions(files, FileSource::Remote) {
                changed = true;
            }
            if advance_deletions(files, FileSource::Local) {
                changed = true;
            }
            if files.advance_search() {
                changed = true;
            }
            if settle_follow(files) {
                changed = true;
            }
            for source in [FileSource::Remote, FileSource::Local] {
                if !in_use(session_id, source) {
                    files.flush_bookmark_refresh(source);
                }
            }
        }
        for (key, source, path) in remembered_updates {
            match source {
                FileSource::Local => {
                    self.remembered_local.insert(key, path);
                }
                FileSource::Remote => {
                    self.remembered_remote.insert(key, path);
                }
            }
        }
        changed
    }

    /// Runs one request of one browser and delivers it to that source.
    fn ask_in(
        &mut self,
        session: SessionId,
        source: FileSource,
        ask: impl FnOnce(&mut FileBrowser) -> Option<BrowseRequest>,
    ) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let request = {
            let Some(browser) = side_mut(files, source) else {
                return false;
            };
            ask(browser)
        };
        let Some(request) = request else {
            return false;
        };
        deliver(files, source, request)
    }
}

/// DirectoryListing is already in name order, so a stable sort can keep
/// equal values in place. Missing metadata stays last in both directions.
fn compare_entries(left: &DirEntry, right: &DirEntry, sort: FileSort) -> Ordering {
    let order = match sort.key {
        SortKey::Name => return Ordering::Equal,
        SortKey::Size => ordered_values(left.size(), right.size(), sort.descending),
        SortKey::Modified => ordered_values(left.modified(), right.modified(), sort.descending),
        SortKey::Permissions => {
            ordered_values(left.permissions(), right.permissions(), sort.descending)
        }
        SortKey::Owner => ordered_values(
            left.owner().map(str::to_lowercase),
            right.owner().map(str::to_lowercase),
            sort.descending,
        ),
        SortKey::Group => ordered_values(
            left.group().map(str::to_lowercase),
            right.group().map(str::to_lowercase),
            sort.descending,
        ),
    };
    right.is_directory().cmp(&left.is_directory()).then(order)
}

/// Compares two optional values, keeping a missing one last in either direction.
fn ordered_values<T: Ord>(left: Option<T>, right: Option<T>, descending: bool) -> Ordering {
    match (left, right) {
        (Some(a), Some(b)) if descending => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Sends the next deletion of one column's batch (R14).
///
/// One request at a time: a browser holds a single outstanding request, and a second
/// one would drop the report of the first. A name that is no longer in the directory is
/// skipped rather than reported, because the listing already shows what is left.
fn advance_deletions(files: &mut SessionFiles, source: FileSource) -> bool {
    let idle = side_mut(files, source)
        .is_some_and(|browser| !browser.is_waiting() && !browser.is_changing());
    if !idle {
        return false;
    }
    loop {
        let next = match source {
            FileSource::Local => files.local_pending.pop_front(),
            FileSource::Remote => files.remote_pending.pop_front(),
        };
        let Some(target) = next else {
            return false;
        };
        let Some(browser) = side_mut(files, source) else {
            return false;
        };
        // Each delete is followed by a fresh listing. A file may have
        // disappeared or been replaced by a directory since confirmation.
        if browser.entry(&target.name).map(DirEntry::kind) != Some(target.kind) {
            continue;
        }
        if let Ok(request) = browser.delete(&target.name) {
            return deliver(files, source, request);
        }
    }
}

/// The browser of one source.
fn side_mut(files: &mut SessionFiles, source: FileSource) -> Option<&mut FileBrowser> {
    files.open.then_some(match source {
        FileSource::Local => &mut files.local_browser,
        FileSource::Remote => &mut files.remote_browser,
    })
}

/// What one source's answers changed, and the directory to remember for its host.
#[derive(Default)]
struct PumpedSide {
    changed: bool,
    remembered: Option<(FileSource, String)>,
}

/// Applies one source's answers and, after a change, asks that source to list again.
fn pump_side(files: &mut SessionFiles, source: FileSource) -> PumpedSide {
    let responses = match source {
        FileSource::Local => files.local.drain(),
        FileSource::Remote => files.remote.drain(),
    };
    let mut changed = false;
    let mut remembered = None;
    for response in responses {
        if source == FileSource::Remote && files.search_response(&response) {
            changed = true;
            continue;
        }
        let Some(response) = files.resolve_bookmark(source, response) else {
            changed = true;
            continue;
        };
        let number = response.request();
        let is_change = response.outcome().is_some();
        let applied = side_mut(files, source).is_some_and(|browser| browser.apply(response));
        if !applied {
            continue;
        }
        changed = true;
        reconcile_selection(files, source);
        let landed = side_mut(files, source).map(|browser| match browser.state() {
            BrowseState::Ready(listing) => Ok(listing.path().to_owned()),
            BrowseState::Failed(_) => Err(browser.path().map(str::to_owned)),
            BrowseState::Loading => Ok(String::new()),
        });
        match landed {
            Some(Ok(path)) if !path.is_empty() => {
                files.history_mut(source).observe_success(&path);
                *files.fallback_mut(source) = None;
                remembered = Some((source, path));
            }
            Some(Err(Some(path))) => {
                files.history_mut(source).observe_failure(&path);
                let pending_matches = files
                    .fallback_mut(source)
                    .as_deref()
                    .is_some_and(|pending| normalize_path(pending) == path);
                if pending_matches {
                    *files.fallback_mut(source) = None;
                    *files.notice_slot_mut(source) = Some(path);
                    let request = side_mut(files, source).map(|browser| browser.begin_home());
                    if let Some(request) = request {
                        deliver(files, source, request);
                    }
                    changed = true;
                }
            }
            _ => {}
        }
        if source == FileSource::Remote {
            files.resolve_reveal(number);
        }
        if is_change {
            let Some(browser) = side_mut(files, source) else {
                continue;
            };
            let refreshed = browser.refresh();
            deliver(files, source, refreshed);
        }
    }
    PumpedSide {
        changed,
        remembered,
    }
}

/// Drops the marks of entries the latest listing no longer contains (R14).
///
/// A marked row that a Refresh no longer returns cannot be part of a batch: the mark
/// would name a file nothing can reach, and the batch would ask a server to delete it.
/// A row is identified by its directory and its name. A successful read
/// of another directory must never carry marks or queued deletes across.
fn reconcile_selection(files: &mut SessionFiles, source: FileSource) {
    let (browser, cache, last, filter, selected, marks, pending) = match source {
        FileSource::Local => (
            &files.local_browser,
            &mut files.local_rows,
            &mut files.local_last_good,
            &mut files.local_filter,
            &mut files.local_selected,
            &mut files.local_marked,
            &mut files.local_pending,
        ),
        FileSource::Remote => (
            &files.remote_browser,
            &mut files.remote_rows,
            &mut files.last_good,
            &mut files.remote_filter,
            &mut files.remote_selected,
            &mut files.remote_marked,
            &mut files.remote_pending,
        ),
    };
    cache.invalidate();
    let Some(listing) = browser.state().listing() else {
        *selected = None;
        *marks = Default::default();
        pending.clear();
        return;
    };
    let path = listing.path();
    if last.as_deref().is_some_and(|old| old != path) {
        filter.clear();
        *selected = None;
        *marks = Default::default();
        pending.clear();
    }
    *last = Some(path.to_owned());
    if selected.as_deref() == Some(PARENT_NAME) {
        if parent_path(path).is_none() {
            *selected = None;
        }
    } else if selected
        .as_deref()
        .is_some_and(|name| browser.entry(name).is_none())
    {
        *selected = None;
    }
    if !marks.is_empty() {
        let present: HashSet<_> = listing.entries().iter().map(DirEntry::name).collect();
        Rc::make_mut(marks).retain(|name| present.contains(name.as_str()));
    }
}

fn deliver(files: &mut SessionFiles, source: FileSource, request: BrowseRequest) -> bool {
    files.bookmarks.cancel(source);
    let sent = match source {
        FileSource::Local => files.local.send(request.clone()),
        FileSource::Remote => files.remote.send(request.clone()),
    };
    if sent {
        return true;
    }
    if let Some(browser) = side_mut(files, source) {
        let reason = match source {
            FileSource::Remote => "the SSH connection is no longer open".to_owned(),
            FileSource::Local => "this computer could not accept the request".to_owned(),
        };
        browser.apply(BrowseResponse::Failed {
            request: request.request(),
            failure: BrowseFailure::ConnectionLost { reason },
        });
    }
    false
}

/// Asks the remote side of one session for the directory the shell reported (R15).
///
/// A view that is already showing that directory is left alone, so a prompt that
/// reports the same directory does not replace the listing on screen.
fn follow_to(files: &mut SessionFiles, path: &str) -> bool {
    if !files.open {
        return false;
    }
    let browser = &mut files.remote_browser;
    if browser.path() == Some(path) && !browser.is_waiting() && !browser.is_changing() {
        files.follow_target = None;
        files.note = FollowNote::Following {
            path: path.to_owned(),
        };
        return false;
    }
    // Only the newest request counts, and the browser drops an answer for any other
    // one, so a listing that arrives late cannot put an older directory back (R15).
    files.follow_target = Some(path.to_owned());
    files.note = FollowNote::Following {
        path: path.to_owned(),
    };
    let request = browser.begin_list(path);
    deliver(files, FileSource::Remote, request)
}

/// Finishes a follow request once its answer arrived.
///
/// A directory the server refused is stated, and the column returns to the last
/// directory it really listed: following is not allowed to leave the remote side
/// pointing at a path nothing can read, and it does not silently stop either, because
/// the note and the switch are how the user takes over (R15).
fn settle_follow(files: &mut SessionFiles) -> bool {
    let Some(target) = files.follow_target.clone() else {
        return false;
    };
    let Some(browser) = files.open.then_some(&files.remote_browser) else {
        files.follow_target = None;
        return false;
    };
    if browser.is_waiting() || browser.is_changing() {
        return false;
    }
    if browser.path() != Some(target.as_str()) {
        // Another request went out in the meantime; its answer is the truth.
        files.follow_target = None;
        return false;
    }
    match browser.state() {
        BrowseState::Ready(_) => {
            files.follow_target = None;
            files.last_good = Some(target.clone());
            files.note = FollowNote::Following { path: target };
            true
        }
        BrowseState::Failed(_) => {
            files.follow_target = None;
            files.note = FollowNote::Unreadable {
                path: target.clone(),
            };
            let Some(good) = files.last_good.clone().filter(|good| *good != target) else {
                // Nothing was ever read here, so there is nowhere to return to and the
                // failure card stays with its own Refresh.
                return true;
            };
            let Some(browser) = side_mut(files, FileSource::Remote) else {
                return true;
            };
            let request = browser.begin_list(good);
            deliver(files, FileSource::Remote, request);
            true
        }
        BrowseState::Loading => false,
    }
}

/// The name of this computer, so the local column can be told from the remote host.
fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

/// A path this computer can open, or `None` for the Windows list of drives.
///
/// FileBrowser stores POSIX-shaped paths. On Windows a drive root is `/C:/Users`,
/// which is not a path `std::fs` can open until the drive letter is put back.
#[must_use]
pub fn local_protocol_to_os(path: &str) -> Option<PathBuf> {
    let path = normalize_path(path);
    if cfg!(windows) {
        if path == "/" {
            return None;
        }
        let rest = path.trim_start_matches('/');
        if let Some((drive, tail)) = rest.split_once(':')
            && drive.len() == 1
            && drive
                .chars()
                .next()
                .is_some_and(|letter| letter.is_ascii_alphabetic())
        {
            let mut os = format!("{}:\\", drive.to_ascii_uppercase());
            let tail = tail.trim_start_matches('/');
            if !tail.is_empty() {
                os.push_str(&tail.replace('/', "\\"));
            }
            return Some(PathBuf::from(os));
        }
        return Some(PathBuf::from(rest.replace('/', "\\")));
    }
    Some(PathBuf::from(path))
}

/// The protocol path of a real local path, so both browsers share one path language.
#[must_use]
pub fn local_os_to_protocol(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix("//?/"))
        .unwrap_or(text.as_ref());
    let slash = text.replace('\\', "/");
    if slash.starts_with('/') {
        normalize_path(&slash)
    } else {
        normalize_path(&format!("/{slash}"))
    }
}

/// What the local column prints for a path. The Windows drive list has no folder.
#[must_use]
pub fn display_path(source: FileSource, path: &str) -> String {
    if source == FileSource::Local {
        return local_protocol_to_os(path)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| path.to_owned());
    }
    path.to_owned()
}

/// One step of a path, from the root out to the directory on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathCrumb {
    /// The single name the user clicks.
    pub label: String,
    /// The absolute path that click lists.
    pub path: String,
}

/// The breadcrumbs of one protocol path, root first.
#[must_use]
pub fn path_crumbs(path: &str) -> Vec<PathCrumb> {
    let path = normalize_path(path);
    let mut crumbs = vec![PathCrumb {
        label: "/".to_owned(),
        path: "/".to_owned(),
    }];
    if path == "/" {
        return crumbs;
    }
    let mut built = String::new();
    for part in path.trim_start_matches('/').split('/') {
        if part.is_empty() {
            continue;
        }
        built.push('/');
        built.push_str(part);
        crumbs.push(PathCrumb {
            label: part.to_owned(),
            path: built.clone(),
        });
    }
    crumbs
}

/// Answers browse requests against this computer.
///
/// The requests and the answers are the ones the remote connection already speaks,
/// so a button, a key and a drag cannot grow a second set of file operations.
#[derive(Default)]
struct LocalFs {
    pending: Vec<BrowseResponse>,
    pending_ops: Vec<FileOpResponse>,
}

impl LocalFs {
    fn new() -> Self {
        Self::default()
    }
}

impl BrowseChannel for LocalFs {
    fn send(&mut self, request: BrowseRequest) -> bool {
        self.pending.push(local_answer(&request));
        true
    }

    fn drain(&mut self) -> Vec<BrowseResponse> {
        std::mem::take(&mut self.pending)
    }

    fn send_op(&mut self, request: FileOpRequest) -> bool {
        let response = match request {
            FileOpRequest::CreateEmptyFile {
                request,
                directory,
                name,
            } => {
                if !is_single_name(&name) {
                    FileOpResponse::Failed {
                        request,
                        failure: BrowseFailure::Refused {
                            reason: "invalid file name".to_owned(),
                        },
                    }
                } else {
                    let target = join_path(&directory, &name);
                    match local_protocol_to_os(&target) {
                        Some(os_path) => match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&os_path)
                        {
                            Ok(_) => FileOpResponse::EmptyFileCreated {
                                request,
                                path: target,
                            },
                            Err(err) => FileOpResponse::Failed {
                                request,
                                failure: BrowseFailure::Refused {
                                    reason: err.to_string(),
                                },
                            },
                        },
                        None => FileOpResponse::Failed {
                            request,
                            failure: BrowseFailure::Refused {
                                reason: "invalid local directory path".to_owned(),
                            },
                        },
                    }
                }
            }
            other => FileOpResponse::Failed {
                request: other.request(),
                failure: BrowseFailure::Refused {
                    reason: "unsupported local file operation".to_owned(),
                },
            },
        };
        self.pending_ops.push(response);
        true
    }

    fn drain_ops(&mut self) -> Vec<FileOpResponse> {
        std::mem::take(&mut self.pending_ops)
    }
}

fn local_answer(request: &BrowseRequest) -> BrowseResponse {
    let number = request.request();
    match request {
        BrowseRequest::Home { .. } => match local_home() {
            Ok(path) => match list_directory(&path) {
                Ok(entries) => BrowseResponse::Listed {
                    request: number,
                    path: local_os_to_protocol(&path),
                    entries,
                },
                Err(failure) => BrowseResponse::Failed {
                    request: number,
                    failure,
                },
            },
            Err(failure) => BrowseResponse::Failed {
                request: number,
                failure,
            },
        },
        BrowseRequest::List { path, .. } => match list_protocol(path) {
            Ok(entries) => BrowseResponse::Listed {
                request: number,
                path: normalize_path(path),
                entries,
            },
            Err(failure) => BrowseResponse::Failed {
                request: number,
                failure,
            },
        },
        BrowseRequest::CreateDirectory {
            directory, name, ..
        } => {
            let target = join_path(directory, name);
            let action = MutationAction::CreateDirectory {
                path: target.clone(),
            };
            let outcome = match create_local_directory(directory, name) {
                Ok(()) => MutationOutcome::new(
                    action,
                    vec![MutationStep::done(target, Some(FileKind::Directory))],
                ),
                Err(failure) => MutationOutcome::refused(action, failure),
            };
            BrowseResponse::Changed {
                request: number,
                outcome,
            }
        }
        BrowseRequest::Rename { from, to, .. } => {
            let action = MutationAction::Rename {
                from: from.clone(),
                to: to.clone(),
            };
            let outcome = match rename_local(from, to) {
                Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(to.clone(), None)]),
                Err(failure) => MutationOutcome::refused(action, failure),
            };
            BrowseResponse::Changed {
                request: number,
                outcome,
            }
        }
        BrowseRequest::Delete { path, kind, .. } => {
            let action = MutationAction::Delete {
                path: path.clone(),
                kind: *kind,
            };
            let outcome = match delete_local(path, *kind) {
                Ok(()) => MutationOutcome::new(
                    action,
                    vec![MutationStep::done(path.clone(), Some(*kind))],
                ),
                Err(failure) => MutationOutcome::refused(action, failure),
            };
            BrowseResponse::Changed {
                request: number,
                outcome,
            }
        }
        BrowseRequest::SetPermissions {
            paths,
            mode,
            recursive,
            ..
        } => BrowseResponse::Changed {
            request: number,
            outcome: apply_local_permissions(paths, *mode, *recursive),
        },
    }
}

fn local_home() -> Result<PathBuf, BrowseFailure> {
    let raw = if cfg!(windows) {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
    } else {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    };
    if let Some(raw) = raw {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            return Ok(path);
        }
    }
    std::env::current_dir().map_err(|error| io_failure(error, "."))
}

fn list_protocol(path: &str) -> Result<Vec<shellune_core::DirEntry>, BrowseFailure> {
    let protocol = normalize_path(path);
    #[cfg(windows)]
    if protocol == "/" {
        return Ok(windows_drives());
    }
    let Some(os_path) = local_protocol_to_os(&protocol) else {
        return Err(BrowseFailure::NotFound { path: protocol });
    };
    list_directory(&os_path)
}

fn list_directory(path: &Path) -> Result<Vec<shellune_core::DirEntry>, BrowseFailure> {
    let protocol = local_os_to_protocol(path);
    let meta = std::fs::metadata(path).map_err(|error| io_failure(error, &protocol))?;
    if !meta.is_dir() {
        return Err(BrowseFailure::NotADirectory { path: protocol });
    }
    let read = std::fs::read_dir(path).map_err(|error| io_failure(error, &protocol))?;
    let mut entries = Vec::new();
    for item in read {
        let Ok(item) = item else {
            continue;
        };
        let name = item.file_name();
        let name = name.to_string_lossy();
        let kind = entry_kind(item.path().as_path());
        let meta = item.metadata().ok();
        let size = (kind == FileKind::File)
            .then(|| meta.as_ref().map(std::fs::Metadata::len))
            .flatten();
        let modified = meta
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs());
        let permissions = local_permissions(meta.as_ref());
        let (owner, group) = local_owner_group(meta.as_ref());
        if let Some(entry) = shellune_core::DirEntry::new(name.as_ref(), kind, size) {
            entries.push(
                entry
                    .with_modified(modified)
                    .with_permissions(permissions)
                    .with_owner_group(owner, group),
            );
        }
    }
    Ok(entries)
}

/// POSIX permission bits of a local entry, when this platform reports them.
fn local_permissions(meta: Option<&std::fs::Metadata>) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.map(|meta| meta.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// The local owner's user and group, when this platform reports POSIX ids.
fn local_owner_group(meta: Option<&std::fs::Metadata>) -> (Option<String>, Option<String>) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.map(|meta| (Some(meta.uid().to_string()), Some(meta.gid().to_string())))
            .unwrap_or((None, None))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (None, None)
    }
}

fn entry_kind(path: &Path) -> FileKind {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return FileKind::Other;
    };
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        FileKind::Symlink
    } else if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    }
}

fn create_local_directory(directory: &str, name: &str) -> Result<(), BrowseFailure> {
    // The name is judged before the parent is joined. On Windows `Path::join`
    // treats `..\outside`, `D:\abs` and `\Windows\...` as paths outside the parent,
    // and a later create_dir would write there.
    if !is_single_local_name(name) {
        return Err(name_leaves_directory());
    }
    let Some(parent) = local_protocol_to_os(directory) else {
        return Err(BrowseFailure::Refused {
            reason: "a drive list is not a folder".to_owned(),
        });
    };
    let path = local_child_path(&parent, name)?;
    std::fs::create_dir(&path).map_err(|error| io_failure(error, &local_os_to_protocol(&path)))
}

fn rename_local(from: &str, to: &str) -> Result<(), BrowseFailure> {
    let leaf = confined_leaf(to)?;
    if parent_path(from) != parent_path(to) {
        return Err(name_leaves_directory());
    }
    let Some(from_path) = local_protocol_to_os(from) else {
        return Err(BrowseFailure::NotFound {
            path: from.to_owned(),
        });
    };
    let Some(parent) = from_path.parent() else {
        return Err(name_leaves_directory());
    };
    let to_path = local_child_path(parent, leaf)?;
    std::fs::rename(&from_path, &to_path).map_err(|error| io_failure(error, from))
}

/// A local entry name that stays one component of the directory it was typed in.
///
/// Slashes, backslashes and drive prefixes are rejected here, not in the shared
/// POSIX name check: a remote file may contain a backslash, and `Path::join` only
/// escapes on this computer.
fn is_single_local_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut bytes = name.chars();
    if bytes
        .next()
        .is_some_and(|letter| letter.is_ascii_alphabetic())
        && bytes.next() == Some(':')
    {
        return false;
    }
    let mut components = Path::new(name).components();
    match components.next() {
        Some(std::path::Component::Normal(part)) => {
            components.next().is_none() && part == std::ffi::OsStr::new(name)
        }
        _ => false,
    }
}

/// The last segment of a protocol path, when that segment cannot leave its directory.
fn confined_leaf(path: &str) -> Result<&str, BrowseFailure> {
    let trimmed = path.trim_end_matches('/');
    let leaf = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if is_single_local_name(leaf) {
        Ok(leaf)
    } else {
        Err(name_leaves_directory())
    }
}

/// `parent` plus one confined name. The name is checked again so a join cannot run first.
fn local_child_path(parent: &Path, name: &str) -> Result<PathBuf, BrowseFailure> {
    if !is_single_local_name(name) {
        return Err(name_leaves_directory());
    }
    let mut path = parent.to_path_buf();
    path.push(name);
    if path.parent() != Some(parent) || path.file_name() != Some(std::ffi::OsStr::new(name)) {
        return Err(name_leaves_directory());
    }
    Ok(path)
}

fn name_leaves_directory() -> BrowseFailure {
    BrowseFailure::Refused {
        reason: "the name leaves this directory".to_owned(),
    }
}

fn delete_local(path: &str, kind: FileKind) -> Result<(), BrowseFailure> {
    let Some(os_path) = local_protocol_to_os(path) else {
        return Err(BrowseFailure::NotFound {
            path: path.to_owned(),
        });
    };
    let removed = match kind {
        FileKind::Directory => std::fs::remove_dir_all(&os_path),
        FileKind::File | FileKind::Symlink | FileKind::Other => std::fs::remove_file(&os_path),
    };
    removed.map_err(|error| io_failure(error, path))
}

fn apply_local_permissions(paths: &[String], mode: u32, recursive: bool) -> MutationOutcome {
    let action = MutationAction::SetPermissions {
        paths: paths.to_vec(),
        mode,
        recursive,
    };
    if mode > 0o7777 {
        return MutationOutcome::refused(
            action,
            BrowseFailure::Refused {
                reason: format!("invalid permission mode: {mode:o}"),
            },
        );
    }
    #[cfg(not(unix))]
    {
        let _ = recursive;
        let reason = "POSIX permissions are not supported on local files on this platform";
        let steps: Vec<MutationStep> = paths
            .iter()
            .map(|path| {
                MutationStep::failed(
                    path.clone(),
                    None,
                    BrowseFailure::Refused {
                        reason: reason.to_owned(),
                    },
                )
            })
            .collect();
        let steps = if steps.is_empty() {
            vec![MutationStep::failed(
                action.target().to_owned(),
                None,
                BrowseFailure::Refused {
                    reason: "no path was reached".to_owned(),
                },
            )]
        } else {
            steps
        };
        MutationOutcome::new(action, steps)
    }
    #[cfg(unix)]
    {
        let mut steps = Vec::new();
        let mut targets = Vec::new();
        for path in paths {
            if recursive {
                let (found, mut failures) = local_permission_targets(path);
                steps.append(&mut failures);
                targets.extend(found);
            } else {
                targets.push(path.clone());
            }
        }
        let mut seen = HashSet::new();
        for target in targets {
            if !seen.insert(target.clone()) {
                continue;
            }
            match set_local_permissions(&target, mode) {
                Ok(()) => steps.push(MutationStep::done(target, None)),
                Err(failure) => {
                    steps.push(MutationStep::failed(target.clone(), None, failure));
                }
            }
        }
        if steps.is_empty() {
            steps.push(MutationStep::failed(
                paths.first().map_or("", String::as_str).to_owned(),
                None,
                BrowseFailure::Refused {
                    reason: "no path was reached".to_owned(),
                },
            ));
        }
        MutationOutcome::new(action, steps)
    }
}

#[cfg(unix)]
fn set_local_permissions(path: &str, mode: u32) -> Result<(), BrowseFailure> {
    use std::os::unix::fs::PermissionsExt;
    let Some(os_path) = local_protocol_to_os(path) else {
        return Err(BrowseFailure::NotFound {
            path: path.to_owned(),
        });
    };
    let perms = std::fs::Permissions::from_mode(mode & 0o7777);
    std::fs::set_permissions(&os_path, perms).map_err(|error| io_failure(error, path))
}

/// The local paths a recursive permissions change reaches, parents before children,
/// with any directory whose entries could not be read reported as its own step.
#[cfg(unix)]
fn local_permission_targets(root: &str) -> (Vec<String>, Vec<MutationStep>) {
    let mut targets = Vec::new();
    let mut steps = Vec::new();
    let Some(root_os) = local_protocol_to_os(root) else {
        steps.push(MutationStep::failed(
            root.to_owned(),
            None,
            BrowseFailure::NotFound {
                path: root.to_owned(),
            },
        ));
        return (targets, steps);
    };
    let mut pending = vec![(root.to_owned(), root_os)];
    while let Some((protocol, os_path)) = pending.pop() {
        let metadata = match std::fs::symlink_metadata(&os_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                steps.push(MutationStep::failed(
                    protocol.clone(),
                    None,
                    io_failure(error, &protocol),
                ));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            // A recursive change must not follow a link out of the tree it was asked for.
            continue;
        }
        if !metadata.is_dir() {
            targets.push(protocol);
            continue;
        }
        match std::fs::read_dir(&os_path) {
            Ok(children) => {
                targets.push(protocol.clone());
                for child in children {
                    let Ok(child) = child else {
                        continue;
                    };
                    let name = child.file_name();
                    let name = name.to_string_lossy().into_owned();
                    if !is_single_local_name(&name) {
                        continue;
                    }
                    let child_path = join_path(&protocol, &name);
                    pending.push((child_path, child.path()));
                }
            }
            Err(error) => steps.push(MutationStep::failed(
                protocol.clone(),
                None,
                io_failure(error, &protocol),
            )),
        }
    }
    (targets, steps)
}

#[cfg(windows)]
fn windows_drives() -> Vec<shellune_core::DirEntry> {
    (b'A'..=b'Z')
        .filter_map(|letter| {
            let root = format!("{}:\\", letter as char);
            if std::path::Path::new(&root).is_dir() {
                shellune_core::DirEntry::new(
                    format!("{}:", letter as char),
                    FileKind::Directory,
                    None,
                )
            } else {
                None
            }
        })
        .collect()
}

fn io_failure(error: std::io::Error, path: &str) -> BrowseFailure {
    let path = path.to_owned();
    match error.kind() {
        std::io::ErrorKind::NotFound => BrowseFailure::NotFound { path },
        std::io::ErrorKind::PermissionDenied => BrowseFailure::PermissionDenied { path },
        std::io::ErrorKind::AlreadyExists => BrowseFailure::AlreadyExists { path },
        std::io::ErrorKind::NotConnected
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::UnexpectedEof => BrowseFailure::ConnectionLost {
            reason: error.to_string(),
        },
        _ => {
            let raw = error.raw_os_error();
            // ENOTDIR on Unix, ERROR_DIRECTORY on Windows.
            if raw == Some(20) || raw == Some(267) {
                return BrowseFailure::NotADirectory { path };
            }
            let text = error.to_string();
            if text.to_lowercase().contains("not a directory") {
                BrowseFailure::NotADirectory { path }
            } else {
                BrowseFailure::Refused { reason: text }
            }
        }
    }
}
/// One entry a delete question is about (R14).
///
/// The name and the kind travel together from the listing, so the question states what
/// is being deleted and whether it takes anything with it, and the request that follows
/// cannot be about a different entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteTarget {
    /// The entry as the listing named it.
    pub name: String,
    /// What the entry is, as the listing reported it.
    pub kind: FileKind,
}

impl DeleteTarget {
    /// One entry of a listing.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: FileKind) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }

    /// Whether deleting this entry takes other entries with it.
    #[must_use]
    pub fn is_folder(&self) -> bool {
        self.kind.is_directory()
    }
}

/// One entry a permissions question is about (R14).
///
/// The name and kind travel together from the listing, so a batch states what it
/// covers and a target that changed since the listing is refused before anything is
/// sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionTarget {
    /// The entry as the listing named it.
    pub name: String,
    /// What the entry is, as the listing reported it.
    pub kind: FileKind,
}

impl PermissionTarget {
    /// One entry of a listing.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: FileKind) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }

    /// Whether this target's permissions can be applied recursively.
    #[must_use]
    pub fn is_folder(&self) -> bool {
        self.kind.is_directory()
    }
}

/// The question the file view is asking before anything is sent (R11, R10).
///
/// A change to a server is asked for twice: once in the dialog, where the user sees
/// the exact target, the kind and - for a directory - that its contents go too, and
/// once when the answer arrives. Nothing is sent while this exists, so cancelling is
/// never a request the server has to ignore.
///
/// The two transfer questions are shaped the same way: the upload names the file and
/// the directory it would land in, the download names the entry and the folder it would
/// be written to. Neither starts a task until it is answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilesDialog {
    /// A new directory is named but not created.
    NewDirectory {
        /// The session whose directory it would go into.
        session: SessionId,
        /// Which source the directory belongs to.
        source: FileSource,
        directory: String,
        /// What the user typed.
        text: String,
        /// Why the last attempt to send it was refused, when it was.
        problem: Option<NameProblem>,
    },
    /// A new empty regular file is named but not created yet (R9).
    NewFile {
        /// The session whose directory it would go into.
        session: SessionId,
        /// Which source the directory belongs to.
        source: FileSource,
        directory: String,
        /// What the user typed.
        text: String,
        /// Why the last attempt to send it was refused, when it was.
        problem: Option<NameProblem>,
    },
    /// One entry is being renamed.
    Rename {
        /// The session whose directory holds the entry.
        session: SessionId,
        /// Which source holds the entry.
        source: FileSource,
        directory: String,
        kind: FileKind,
        /// The entry as the listing named it.
        from: String,
        /// The name the user typed.
        text: String,
        /// Why the last attempt to send it was refused, when it was.
        problem: Option<NameProblem>,
    },
    /// One or more entries are being deleted, with everything inside a folder (R14).
    ///
    /// The entries are facts from the listing rather than something the user typed, and
    /// every one of them is named in the question: a batch that says only "4 entries"
    /// would ask the user to confirm a deletion they cannot check.
    Delete {
        /// The session whose directory holds the entries.
        session: SessionId,
        /// Which source holds the entries.
        source: FileSource,
        directory: String,
        /// The entries as the listing named them, with what each one is.
        entries: Rc<[DeleteTarget]>,
        /// Why the deletion could not be sent, when it could not.
        ///
        /// A confirmation that is answered with nothing is the one thing this dialog
        /// must never do: the entry may have vanished since the listing was read, and
        /// that is a reason the user has to see rather than a button that does nothing.
        problem: Option<NameProblem>,
    },
    /// A local file is chosen for upload but nothing was sent yet.
    Upload {
        /// The session whose directory would receive the file.
        session: SessionId,
        /// The source that would receive the file. An upload is always remote.
        source: FileSource,
        /// The remote directory the file would land in.
        ///
        /// It starts at the directory on screen and is editable, because a server
        /// without an SFTP subsystem has no directory on screen and a traditional SCP
        /// copy is still allowed there - the user types the path instead.
        directory: String,
        /// The local path the user typed.
        text: String,
        /// Which protocol would copy it, chosen for this task.
        protocol: TransferProtocol,
        /// Whether a directory source would be copied with its contents.
        recursive: bool,
        /// Why the last attempt could not start, when it could not.
        problem: Option<PathProblem>,
    },
    /// A remote entry is chosen for download but nothing was sent yet.
    Download {
        /// The session the entry belongs to.
        session: SessionId,
        /// The source the entry is copied from. A download is always remote.
        source: FileSource,
        /// The remote path of the entry, editable for the same reason an upload's
        /// directory is.
        remote: String,
        /// The local directory the user typed.
        text: String,
        /// Which protocol would copy it, chosen for this task.
        protocol: TransferProtocol,
        /// Whether a remote directory would be copied with its contents.
        recursive: bool,
        /// Why the last attempt could not start, when it could not.
        problem: Option<PathProblem>,
    },
    /// Jump directly to a typed folder path on one column.
    GoTo {
        /// The session whose column is jumping.
        session: SessionId,
        /// Which source the path belongs to.
        source: FileSource,
        /// The path the user typed.
        text: String,
        /// Why the path could not be used, when it was empty.
        problem: Option<PathProblem>,
    },
    /// Change POSIX permissions (chmod) of one entry or a marked batch.
    SetPermissions {
        /// The session whose directory holds the entries.
        session: SessionId,
        /// Which source holds the entries.
        source: FileSource,
        directory: String,
        /// The entries the question applies to.
        targets: Rc<[PermissionTarget]>,
        /// The octal mode text the user typed (e.g. `0755`).
        text: String,
        /// Whether each directory's contents are changed with it.
        recursive: bool,
        /// Why the last attempt to send it was refused, when it was.
        problem: Option<NameProblem>,
    },
}

impl FilesDialog {
    /// The directory the user saw when the form opened. Transfers have
    /// editable absolute endpoints and Go To navigates independently.
    #[must_use]
    pub fn mutation_directory(&self) -> Option<&str> {
        match self {
            Self::NewDirectory { directory, .. }
            | Self::NewFile { directory, .. }
            | Self::Rename { directory, .. }
            | Self::Delete { directory, .. }
            | Self::SetPermissions { directory, .. } => Some(directory),
            Self::Upload { .. } | Self::Download { .. } | Self::GoTo { .. } => None,
        }
    }

    pub fn validate_origin(&self, browser: Option<&FileBrowser>) -> Result<(), NameProblem> {
        let Some(expected) = self.mutation_directory() else {
            return Ok(());
        };
        let browser = browser.ok_or(NameProblem::NoDirectory)?;
        if browser.current_directory() != Some(expected) {
            return Err(NameProblem::NoDirectory);
        }
        // Deletion validates all target kinds together just before queuing.
        if let Self::Rename {
            from: name, kind, ..
        } = self
            && browser.entry(name).map(DirEntry::kind) != Some(*kind)
        {
            return Err(NameProblem::Missing);
        }
        if let Self::SetPermissions { targets, .. } = self
            && targets
                .iter()
                .any(|target| browser.entry(&target.name).map(DirEntry::kind) != Some(target.kind))
        {
            return Err(NameProblem::Missing);
        }
        Ok(())
    }

    /// The session this question belongs to.
    #[must_use]
    pub fn session(&self) -> SessionId {
        match self {
            Self::NewDirectory { session, .. }
            | Self::NewFile { session, .. }
            | Self::Rename { session, .. }
            | Self::Delete { session, .. }
            | Self::Upload { session, .. }
            | Self::Download { session, .. }
            | Self::GoTo { session, .. }
            | Self::SetPermissions { session, .. } => *session,
        }
    }

    /// The source this question would change.
    #[must_use]
    pub fn source(&self) -> FileSource {
        match self {
            Self::NewDirectory { source, .. }
            | Self::NewFile { source, .. }
            | Self::Rename { source, .. }
            | Self::Delete { source, .. }
            | Self::Upload { source, .. }
            | Self::Download { source, .. }
            | Self::GoTo { source, .. }
            | Self::SetPermissions { source, .. } => *source,
        }
    }

    /// The text the user is typing, when the question has a field.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::NewDirectory { text, .. }
            | Self::NewFile { text, .. }
            | Self::Rename { text, .. }
            | Self::Upload { text, .. }
            | Self::Download { text, .. }
            | Self::GoTo { text, .. }
            | Self::SetPermissions { text, .. } => Some(text),
            Self::Delete { .. } => None,
        }
    }

    /// Replaces the typed text and forgets the previous refusal.
    pub fn set_text(&mut self, typed: String) {
        match self {
            Self::NewDirectory { text, problem, .. }
            | Self::NewFile { text, problem, .. }
            | Self::Rename { text, problem, .. }
            | Self::SetPermissions { text, problem, .. } => {
                *text = typed;
                *problem = None;
            }
            Self::Upload { text, problem, .. }
            | Self::Download { text, problem, .. }
            | Self::GoTo { text, problem, .. } => {
                *text = typed;
                *problem = None;
            }
            Self::Delete { .. } => {}
        }
    }

    /// Replaces the remote path of a transfer question and forgets the last refusal.
    ///
    /// The remote side of an upload is the directory its file would land in; the remote
    /// side of a download is the entry itself. Either way it is the path the user typed,
    /// so a server that offers no directory listing is still usable.
    pub fn set_remote(&mut self, typed: String) {
        match self {
            Self::Upload {
                directory, problem, ..
            } => {
                *directory = typed;
                *problem = None;
            }
            Self::Download {
                remote, problem, ..
            } => {
                *remote = typed;
                *problem = None;
            }
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. }
            | Self::SetPermissions { .. } => {}
        }
    }

    /// The remote path of a transfer question, when it has one.
    #[must_use]
    pub fn remote(&self) -> Option<&str> {
        match self {
            Self::Upload { directory, .. } => Some(directory),
            Self::Download { remote, .. } => Some(remote),
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. }
            | Self::SetPermissions { .. } => None,
        }
    }

    /// Which protocol this question would copy with, when it is a transfer question.
    #[must_use]
    pub fn protocol(&self) -> Option<TransferProtocol> {
        match self {
            Self::Upload { protocol, .. } | Self::Download { protocol, .. } => Some(*protocol),
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. }
            | Self::SetPermissions { .. } => None,
        }
    }

    /// Chooses the protocol for this one transfer.
    ///
    /// The choice starts at the host's default and belongs to this task: it never
    /// changes the host, and a failure of the chosen protocol is reported as that
    /// protocol's failure instead of being retried over the other one.
    pub fn set_protocol(&mut self, chosen: TransferProtocol) {
        match self {
            Self::Upload {
                protocol,
                recursive,
                problem,
                ..
            }
            | Self::Download {
                protocol,
                recursive,
                problem,
                ..
            } => {
                *protocol = chosen;
                if !chosen.copies_directories() {
                    *recursive = false;
                }
                *problem = None;
            }
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. }
            | Self::SetPermissions { .. } => {}
        }
    }

    /// Whether this question would copy a directory with its contents, or change the
    /// contents of a directory along with the directory itself.
    #[must_use]
    pub fn recursive(&self) -> bool {
        match self {
            Self::Upload { recursive, .. } | Self::Download { recursive, .. } => *recursive,
            Self::SetPermissions { recursive, .. } => *recursive,
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. } => false,
        }
    }

    /// Turns the explicit recursive choice on or off.
    pub fn set_recursive(&mut self, recursive: bool) {
        match self {
            Self::Upload {
                recursive: current,
                protocol,
                problem,
                ..
            }
            | Self::Download {
                recursive: current,
                protocol,
                problem,
                ..
            } => {
                *current = recursive && protocol.copies_directories();
                *problem = None;
            }
            Self::SetPermissions {
                recursive: current,
                problem,
                ..
            } => {
                *current = recursive;
                *problem = None;
            }
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::GoTo { .. } => {}
        }
    }

    /// States why the text cannot be sent, keeping the text in front of the user.
    pub fn fail(&mut self, failure: NameProblem) {
        match self {
            Self::NewDirectory { problem, .. }
            | Self::NewFile { problem, .. }
            | Self::Rename { problem, .. }
            | Self::Delete { problem, .. }
            | Self::SetPermissions { problem, .. } => {
                *problem = Some(failure);
            }
            Self::Upload { .. } | Self::Download { .. } | Self::GoTo { .. } => {}
        }
    }

    /// States why a transfer could not start, keeping what the user typed.
    pub fn fail_path(&mut self, failure: PathProblem) {
        match self {
            Self::Upload { problem, .. }
            | Self::Download { problem, .. }
            | Self::GoTo { problem, .. } => {
                *problem = Some(failure);
            }
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::SetPermissions { .. } => {}
        }
    }

    /// Why the text cannot be sent, when it cannot.
    #[must_use]
    pub fn problem(&self) -> Option<&NameProblem> {
        match self {
            Self::NewDirectory { problem, .. }
            | Self::NewFile { problem, .. }
            | Self::Rename { problem, .. }
            | Self::Delete { problem, .. }
            | Self::SetPermissions { problem, .. } => problem.as_ref(),
            Self::Upload { .. } | Self::Download { .. } | Self::GoTo { .. } => None,
        }
    }

    /// Why a transfer could not start, when it could not.
    #[must_use]
    pub fn path_problem(&self) -> Option<&PathProblem> {
        match self {
            Self::Upload { problem, .. }
            | Self::Download { problem, .. }
            | Self::GoTo { problem, .. } => problem.as_ref(),
            Self::NewDirectory { .. }
            | Self::NewFile { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::SetPermissions { .. } => None,
        }
    }

    /// The entries a delete question is about, and nothing for any other question (R14).
    #[must_use]
    pub fn targets(&self) -> &[DeleteTarget] {
        match self {
            Self::Delete { entries, .. } => entries,
            _ => &[],
        }
    }

    /// How many of those entries are folders, which take their contents with them.
    #[must_use]
    pub fn target_folders(&self) -> usize {
        self.targets()
            .iter()
            .filter(|target| target.is_folder())
            .count()
    }

    /// The entries a permissions question applies to, and nothing for any other question.
    #[must_use]
    pub fn permission_targets(&self) -> &[PermissionTarget] {
        match self {
            Self::SetPermissions { targets, .. } => targets,
            _ => &[],
        }
    }
}

/// What the transfer questions say about a path the window refused, in the current
/// language.
///
/// The domain names the reason; the words come from the string table, because a reason
/// the user cannot read is the same as no reason at all.
#[must_use]
pub fn path_problem_text(problem: &PathProblem, strings: &Strings) -> &'static str {
    match problem {
        PathProblem::Empty => strings.transfers_problem_empty_path,
        PathProblem::NoName => strings.transfers_problem_no_name,
        PathProblem::NeedsRecursion => strings.transfers_problem_needs_recursion,
    }
}

/// What the view says when a transfer cannot be started at all.
#[must_use]
pub fn transfer_problem_text(problem: &TransferProblem, strings: &Strings) -> &'static str {
    match problem {
        TransferProblem::SourceNamesNoFile => strings.transfers_problem_no_source,
        TransferProblem::DirectoryUnknown => strings.transfers_problem_no_directory,
        TransferProblem::CommandRefused => strings.transfers_problem_no_connection,
        TransferProblem::DirectoryNeedsRecursion => strings.transfers_problem_needs_recursion,
    }
}

/// What the view says about a name it refused, in the current language.
///
/// The domain names the reason; only the words come from here, because a reason the
/// user cannot read is the same as no reason at all.
#[must_use]
pub fn problem_text(problem: &NameProblem, strings: &Strings) -> &'static str {
    match problem {
        NameProblem::NoDirectory => strings.files_problem_no_directory,
        NameProblem::Empty => strings.files_problem_empty,
        NameProblem::Navigation => strings.files_problem_navigation,
        NameProblem::Separator => strings.files_problem_separator,
        NameProblem::Taken => strings.files_problem_taken,
        NameProblem::Missing => strings.files_problem_missing,
        NameProblem::Unchanged => strings.files_problem_unchanged,
        NameProblem::InvalidPermissions => strings.files_problem_invalid_permissions,
    }
}

/// Keep the explanation in the UI language. A remote diagnostic can be
/// inspected separately without being mistaken for a local error.
#[must_use]
pub fn browse_failure_text(
    failure: &BrowseFailure,
    source: FileSource,
    locale: crate::copy::Locale,
) -> String {
    let strings = locale.strings();
    if source == FileSource::Remote {
        let words = crate::copy::sftp_ux::sftp_ux_for(locale);
        let message = match failure {
            BrowseFailure::Unavailable { .. } => words.unavailable_help,
            BrowseFailure::NotFound { .. } => words.not_found,
            BrowseFailure::NotADirectory { .. } => words.not_directory,
            BrowseFailure::PermissionDenied { .. } => words.permission_denied,
            BrowseFailure::AlreadyExists { .. } => words.already_exists,
            BrowseFailure::ConnectionLost { .. } => words.lost,
            BrowseFailure::Refused { .. } => words.refused,
        };
        return crate::copy::fill(message, &[("path", failure.path().unwrap_or(""))]);
    }
    let path = failure.path().unwrap_or("");
    match failure {
        BrowseFailure::Unavailable { reason } => {
            format!("{} {reason}", strings.files_local_unavailable)
        }
        BrowseFailure::NotFound { .. } => format!("{} {path}", strings.files_local_not_found),
        BrowseFailure::NotADirectory { .. } => {
            format!("{} {path}", strings.files_local_not_directory)
        }
        BrowseFailure::PermissionDenied { .. } => {
            format!("{} {path}", strings.files_local_denied)
        }
        BrowseFailure::AlreadyExists { .. } => format!("{} {path}", strings.files_local_exists),
        BrowseFailure::ConnectionLost { reason } => {
            format!("{} {reason}", strings.files_local_lost)
        }
        BrowseFailure::Refused { reason } => format!("{} {reason}", strings.files_local_refused),
    }
}

/// What the view prints for one kind of entry, in the current language.
#[must_use]
pub fn kind_label(kind: FileKind, strings: &Strings) -> &'static str {
    match kind {
        FileKind::Directory => strings.files_kind_directory,
        FileKind::File => strings.files_kind_file,
        FileKind::Symlink => strings.files_kind_link,
        FileKind::Other => strings.files_kind_other,
    }
}

/// How long a pause ends a type-ahead word: the next letter starts a new one.
pub const TYPE_AHEAD_PAUSE: std::time::Duration = std::time::Duration::from_millis(1000);

/// The row a type-ahead word lands on, the way a file manager's listing answers letters.
///
/// `typed` is every letter of the word so far, the newest last. A word of one letter, or
/// of one letter pressed again and again, steps to the next row after `current` that
/// starts with that letter and wraps around, so "d d d" walks through every folder
/// whose name starts with d. A longer word keeps the row it is on while that row still
/// matches, and otherwise finds the first row after it that does. Case is ignored;
/// `None` means no row starts with the word, and the selection stays where it was.
#[must_use]
pub fn type_ahead_index<'a>(
    len: usize,
    current: Option<usize>,
    typed: &str,
    name_at: impl Fn(usize) -> &'a str,
) -> Option<usize> {
    let word = typed.to_lowercase();
    let mut letters = word.chars();
    let first = letters.next()?;
    let repeated = letters.all(|letter| letter == first);
    let (needle, start) = if repeated {
        (first.to_string(), current.map_or(0, |index| index + 1))
    } else {
        (word.clone(), current.unwrap_or(0))
    };
    (0..len)
        .map(|offset| (start + offset) % len)
        .find(|&index| name_at(index).to_lowercase().starts_with(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::DirEntry;
    use std::path::{Path, PathBuf};

    /// What a scripted connection holds.
    #[derive(Default)]
    struct FakeScript {
        sent: Vec<BrowseRequest>,
        answers: Vec<BrowseResponse>,
        accepting: bool,
    }

    /// A channel that records requests and answers the ones a test chooses.
    ///
    /// The handle is shared with the test, because an answer to a change arrives after
    /// the view exists: what the view does with it is the behaviour under test.
    #[derive(Clone, Default)]
    struct FakeChannel(std::sync::Arc<std::sync::Mutex<FakeScript>>);

    impl FakeChannel {
        fn accepting() -> Self {
            let channel = Self::default();
            channel.0.lock().expect("a free lock").accepting = true;
            channel
        }

        fn reply(&self, request: u64, path: &str, names: &[(&str, FileKind)]) {
            let entries = names
                .iter()
                .filter_map(|(name, kind)| DirEntry::new(*name, *kind, None))
                .collect();
            self.0
                .lock()
                .expect("a free lock")
                .answers
                .push(BrowseResponse::Listed {
                    request,
                    path: path.to_owned(),
                    entries,
                });
        }

        fn changed(&self, request: u64, outcome: MutationOutcome) {
            self.0
                .lock()
                .expect("a free lock")
                .answers
                .push(BrowseResponse::Changed { request, outcome });
        }

        fn requests(&self) -> Vec<BrowseRequest> {
            self.0.lock().expect("a free lock").sent.clone()
        }
    }

    impl BrowseChannel for FakeChannel {
        fn send(&mut self, request: BrowseRequest) -> bool {
            let mut script = self.0.lock().expect("a free lock");
            if !script.accepting {
                return false;
            }
            script.sent.push(request);
            true
        }

        fn drain(&mut self) -> Vec<BrowseResponse> {
            std::mem::take(&mut self.0.lock().expect("a free lock").answers)
        }
    }

    fn views(session: SessionId, channel: FakeChannel) -> FileViews {
        let mut views = FileViews::new();
        views.attach(session, "web", "deploy@10.0.0.7:22", Box::new(channel));
        views
    }

    /// Opens one view whose directory is already listed by the server.
    fn listed_view(channel: &FakeChannel) {
        channel.reply(
            1,
            "/home/deploy",
            &[("docs", FileKind::Directory), ("notes.txt", FileKind::File)],
        );
    }

    #[test]
    fn a_change_needs_a_listing_and_is_followed_by_the_servers_next_listing() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        listed_view(&channel);
        let mut views = FileViews::new();
        views.attach(
            session,
            "web",
            "deploy@10.0.0.7:22",
            Box::new(channel.clone()),
        );
        views.open(session);
        assert_eq!(
            views.create_directory(session, "logs"),
            Err(NameProblem::NoDirectory),
            "no directory was listed yet, so there is nowhere to create one"
        );
        views.pump();

        assert_eq!(views.create_directory(session, "日志"), Ok(()));
        let requests = channel.requests();
        assert_eq!(
            requests.last(),
            Some(&BrowseRequest::CreateDirectory {
                request: 2,
                directory: "/home/deploy".to_owned(),
                name: "日志".to_owned(),
            }),
            "the change names the directory on screen and the exact new name: {requests:?}"
        );
        assert!(
            views.browser(session).is_some_and(FileBrowser::is_changing),
            "the view knows a change is with the server"
        );
        assert!(
            views
                .browser(session)
                .is_some_and(|browser| browser.state().listing().is_some()),
            "the entries stay on screen while the change is in flight"
        );

        let outcome = MutationOutcome::new(
            shellune_core::MutationAction::CreateDirectory {
                path: "/home/deploy/日志".to_owned(),
            },
            vec![shellune_core::MutationStep::done(
                "/home/deploy/日志",
                Some(FileKind::Directory),
            )],
        );
        channel.changed(2, outcome.clone());
        assert!(views.pump(), "the report arrived");
        assert_eq!(views.outcome(session), Some(&outcome));
        assert!(
            !views.browser(session).is_some_and(FileBrowser::is_changing),
            "the change is answered"
        );
        let requests = channel.requests();
        assert_eq!(
            requests.last(),
            Some(&BrowseRequest::List {
                request: 3,
                path: "/home/deploy".to_owned(),
            }),
            "the directory is read again instead of being assumed: {requests:?}"
        );

        channel.reply(
            3,
            "/home/deploy",
            &[
                ("docs", FileKind::Directory),
                ("日志", FileKind::Directory),
                ("notes.txt", FileKind::File),
            ],
        );
        views.pump();
        let names: Vec<String> = views
            .browser(session)
            .and_then(|browser| browser.state().listing())
            .map(|listing| {
                listing
                    .entries()
                    .iter()
                    .map(|entry| entry.name().to_owned())
                    .collect()
            })
            .expect("a listing is shown");
        assert_eq!(
            names,
            vec!["docs".to_owned(), "日志".to_owned(), "notes.txt".to_owned()],
            "the list after the change is the server's own answer"
        );
    }

    /// A directory of this process, removed when the test returns.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "shellune-files-{}-{}",
                std::process::id(),
                SessionId::new()
            ));
            std::fs::create_dir_all(&path).expect("a temporary directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_local_name_that_would_escape_is_refused_before_the_filesystem_is_touched() {
        let root = TempDir::new();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(work.join("inside")).unwrap();
        let directory = local_os_to_protocol(&work);
        let from = join_path(&directory, "inside");
        // The shared POSIX check still allows a backslash: a remote name may contain one.
        assert!(shellune_core::check_name(r"..\outside").is_ok());
        let escapes = [r"..\outside", r"D:\abs", r"\Windows\shellune-escape"];
        for name in escapes {
            let created = create_local_directory(&directory, name);
            assert!(
                matches!(
                    &created,
                    Err(BrowseFailure::Refused { reason })
                        if reason == "the name leaves this directory"
                ),
                "{name} must be refused before create_dir, got {created:?}"
            );
            let renamed = rename_local(&from, &join_path(&directory, name));
            assert!(
                matches!(
                    &renamed,
                    Err(BrowseFailure::Refused { reason })
                        if reason == "the name leaves this directory"
                ),
                "{name} must be refused before rename, got {renamed:?}"
            );
        }
        assert!(
            work.join("inside").is_dir(),
            "the entry that would have been renamed is still in this directory"
        );
        assert!(
            !root.path().join("outside").exists(),
            "a parent-relative name must not be created beside the open directory"
        );
        let children: Vec<_> = std::fs::read_dir(&work)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(children, vec!["inside".to_owned()]);
        assert!(create_local_directory(&directory, "日志").is_ok());
        assert!(work.join("日志").is_dir());
        assert!(
            rename_local(
                &join_path(&directory, "日志"),
                &join_path(&directory, "说明")
            )
            .is_ok()
        );
        assert!(work.join("说明").is_dir());
        assert!(!work.join("日志").exists());

        // The local panel reads the permissions and owning ids the file system reports.
        std::fs::write(work.join("说明").join("note.txt"), b"hello").unwrap();
        let listed = list_directory(&work).expect("the temporary folder is listed");
        let nested = listed
            .iter()
            .find(|entry| entry.name() == "说明")
            .expect("the renamed folder is listed");
        #[cfg(unix)]
        {
            assert!(
                nested.permissions().is_some(),
                "local POSIX modes are reported"
            );
            assert!(
                nested.owner().is_some(),
                "the local owning user is reported"
            );
            assert!(
                nested.group().is_some(),
                "the local owning group is reported"
            );
        }
        #[cfg(not(unix))]
        {
            assert_eq!(nested.permissions(), None);
            assert_eq!(nested.owner(), None);
            assert_eq!(nested.group(), None);
        }

        // A recursive local chmod reaches the nested entry and reports every path.
        let root = join_path(&directory, "说明");
        let root_paths = vec![root.clone()];
        let outcome = apply_local_permissions(&root_paths, 0o750, true);
        #[cfg(unix)]
        {
            assert!(outcome.succeeded(), "{outcome:?}");
            assert_eq!(
                outcome.changed(),
                2,
                "the folder and its file are both changed"
            );
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(work.join("说明").join("note.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o750);
        }
        #[cfg(not(unix))]
        assert!(
            !outcome.succeeded(),
            "local POSIX chmod is unavailable here"
        );
        let missing_paths = vec![join_path(&directory, "missing")];
        let missing = apply_local_permissions(&missing_paths, 0o755, true);
        assert!(
            !missing.succeeded(),
            "a missing root is reported, not swallowed"
        );
        assert_eq!(missing.refused_paths(), 1);
        assert!(missing.first_failure().is_some());
        let one = apply_local_permissions(&root_paths, 0o755, false);
        #[cfg(unix)]
        {
            assert!(one.succeeded(), "{one:?}");
            assert_eq!(one.changed(), 1, "a plain chmod reaches only its entry");
        }
        #[cfg(not(unix))]
        assert!(!one.succeeded());

        // A batch names every checked target; a directory and a file inside it are each
        // changed once, and a missing member is reported beside the paths that changed.
        let batch = vec![root.clone(), join_path(&root, "note.txt")];
        let batch_outcome = apply_local_permissions(&batch, 0o700, true);
        #[cfg(unix)]
        {
            assert!(batch_outcome.succeeded(), "{batch_outcome:?}");
            assert_eq!(
                batch_outcome.changed(),
                2,
                "overlapping targets are not repeated"
            );
            use std::os::unix::fs::PermissionsExt;
            for path in [work.join("说明"), work.join("说明").join("note.txt")] {
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        #[cfg(not(unix))]
        assert_eq!(batch_outcome.refused_paths(), 2);
        let partial = apply_local_permissions(
            &[root.clone(), join_path(&directory, "missing")],
            0o710,
            true,
        );
        #[cfg(unix)]
        {
            assert!(!partial.succeeded());
            assert_eq!(partial.changed(), 2);
            assert_eq!(partial.refused_paths(), 1);
            assert_eq!(
                partial.steps().len(),
                3,
                "one step per reached path plus the missing one"
            );
            assert!(
                partial
                    .failures()
                    .any(|step| step.path().ends_with("/missing"))
            );
        }
        #[cfg(not(unix))]
        let _ = partial;

        // Column visibility and widths persist together, and a legacy file still loads.
        let columns_root = TempDir::new();
        let legacy = columns_root.path().join("files-columns.json");
        std::fs::write(
            &legacy,
            r#"{"permissions":100.0,"modified":96.0,"size":64.0}"#,
        )
        .unwrap();
        let mut prefs = columns::FileColumnWidths::load_from(columns_root.path());
        assert_eq!(prefs.permissions, 100.0);
        assert_eq!(prefs.permissions_visible, None);
        assert!(!prefs.owner_visible);
        assert!(!prefs.group_visible);
        assert!(prefs.toggle_visibility(columns::FileListColumn::Permissions, true));
        assert!(prefs.toggle_visibility(columns::FileListColumn::Owner, false));
        assert!(prefs.toggle_visibility(columns::FileListColumn::Group, false));
        assert!(prefs.set(columns::ResizableFileColumn::Owner, 120.0));
        prefs.save_to(columns_root.path());
        let reloaded = columns::FileColumnWidths::load_from(columns_root.path());
        assert_eq!(reloaded.permissions_visible, Some(false));
        assert!(reloaded.owner_visible);
        assert!(reloaded.group_visible);
        assert_eq!(reloaded.owner, 120.0);

        // Sorting by permissions, owner and group orders values and keeps missing last.
        let make = |name: &str, mode: Option<u32>, owner: Option<&str>, group: Option<&str>| {
            DirEntry::new(name, FileKind::File, None)
                .unwrap()
                .with_permissions(mode)
                .with_owner_group(owner.map(str::to_owned), group.map(str::to_owned))
        };
        let entries = vec![
            make("c", Some(0o644), Some("carol"), None),
            make("a", Some(0o755), Some("alice"), Some("staff")),
            make("b", None, Some("bob"), Some("ops")),
        ];
        let by = |key: SortKey| {
            let sort = FileSort::name().pressed(key);
            let mut copy = entries.clone();
            copy.sort_by(|left, right| compare_entries(left, right, sort));
            copy.into_iter()
                .map(|entry| entry.name().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(by(SortKey::Permissions), ["c", "a", "b"]);
        assert_eq!(by(SortKey::Owner), ["a", "b", "c"]);
        assert_eq!(by(SortKey::Group), ["b", "a", "c"]);
    }

    /// A view whose first listing already arrived at `/home/deploy`.
    fn opened_at(session: SessionId, channel: &FakeChannel) -> FileViews {
        let mut views = views(session, channel.clone());
        channel.reply(1, "/home/deploy", &[("docs", FileKind::Directory)]);
        views.open(session);
        views.pump();
        views
    }

    #[test]
    fn a_late_listing_does_not_put_an_older_directory_back() {
        let session = SessionId::new();
        let channel = FakeChannel::accepting();
        let mut views = opened_at(session, &channel);
        views.note_terminal_directory(session, "/var/log", true);
        let first = match channel.requests().last() {
            Some(BrowseRequest::List { path, request, .. }) => {
                assert_eq!(path, "/var/log");
                *request
            }
            other => panic!("a listing was asked for, got {other:?}"),
        };
        // The shell moves again before the first answer arrives.
        views.note_terminal_directory(session, "/etc", true);
        let second = match channel.requests().last() {
            Some(BrowseRequest::List { path, request, .. }) => {
                assert_eq!(path, "/etc");
                *request
            }
            other => panic!("a listing was asked for, got {other:?}"),
        };
        assert!(second > first);

        // The answer for the directory the user has left arrives last.
        channel.reply(second, "/etc", &[("hosts", FileKind::File)]);
        views.pump();
        channel.reply(first, "/var/log", &[("syslog", FileKind::File)]);
        views.pump();

        assert_eq!(
            views.browser(session).and_then(FileBrowser::path),
            Some("/etc"),
            "a late listing for a directory the user left changes nothing"
        );

        // The first drawn row is the synthetic parent, and history steps only through
        // directories the server really listed (R4).
        let rows = views.rows(session, FileSource::Remote);
        assert_eq!(rows.row_count(), 2);
        assert!(rows.row(0).is_some_and(FileRow::is_parent));
        assert_eq!(rows.row(1).map(FileRow::name), Some("hosts"));
        assert!(views.list_at(session, FileSource::Remote, "/home"));
        let request = match channel.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/home");
                *request
            }
            other => panic!("a listing was asked for, got {other:?}"),
        };
        channel.reply(request, "/home", &[("web", FileKind::Directory)]);
        views.pump();
        assert_eq!(
            views.browser(session).and_then(FileBrowser::path),
            Some("/home")
        );
        assert_eq!(
            views.recent_in(session, FileSource::Remote),
            vec![
                "/home".to_owned(),
                "/etc".to_owned(),
                "/home/deploy".to_owned(),
            ]
        );
        assert!(views.can_back_in(session, FileSource::Remote));
        assert!(!views.can_forward_in(session, FileSource::Remote));
        assert!(views.back_in(session, FileSource::Remote));
        let request = match channel.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/etc");
                *request
            }
            other => panic!("back asked for /etc, got {other:?}"),
        };
        channel.reply(request, "/etc", &[("hosts", FileKind::File)]);
        views.pump();
        assert!(views.can_forward_in(session, FileSource::Remote));
        assert!(views.forward_in(session, FileSource::Remote));
        let request = match channel.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/home");
                *request
            }
            other => panic!("forward asked for /home, got {other:?}"),
        };
        // A failed history move restores the stacks instead of forgetting a directory.
        channel
            .0
            .lock()
            .expect("a free lock")
            .answers
            .push(BrowseResponse::Failed {
                request,
                failure: BrowseFailure::NotFound {
                    path: "/home".to_owned(),
                },
            });
        views.pump();
        assert!(views.can_forward_in(session, FileSource::Remote));
        assert!(views.can_back_in(session, FileSource::Remote));

        // A host's configured SFTP start folder is tried first; an unreadable one falls
        // back to the login directory with a notice, and the remembered directory follows
        // the host to its next session (R4).
        let second = SessionId::new();
        let remote = FakeChannel::accepting();
        let mut host_views = FileViews::new();
        host_views.attach(
            second,
            "web",
            "deploy@10.0.0.7:22",
            Box::new(remote.clone()),
        );
        host_views.configure_host(
            second,
            Some("host-one".to_owned()),
            Some("/start/".to_owned()),
        );
        assert!(host_views.open(second));
        let request = match remote.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/start");
                *request
            }
            other => panic!("the start folder was asked for, got {other:?}"),
        };
        remote
            .0
            .lock()
            .expect("a free lock")
            .answers
            .push(BrowseResponse::Failed {
                request,
                failure: BrowseFailure::NotFound {
                    path: "/start".to_owned(),
                },
            });
        host_views.pump();
        assert_eq!(
            host_views.directory_notice(second, FileSource::Remote),
            Some("/start"),
            "a start folder written with a trailing slash still falls back with a notice"
        );
        let request = match remote.requests().last() {
            Some(BrowseRequest::Home { request }) => *request,
            other => panic!("the fallback asked for home, got {other:?}"),
        };
        remote.reply(request, "/home/ops", &[("logs", FileKind::Directory)]);
        host_views.pump();
        assert_eq!(
            host_views.browser(second).and_then(FileBrowser::path),
            Some("/home/ops")
        );
        assert_eq!(
            host_views.remembered_remote_directories().get("host-one"),
            Some(&"/home/ops".to_owned())
        );

        let third = SessionId::new();
        let next = FakeChannel::accepting();
        let mut next_views = FileViews::new();
        next_views.set_remembered_directories(
            host_views.remembered_local_directories().clone(),
            host_views.remembered_remote_directories().clone(),
        );
        next_views.attach(third, "web", "deploy@10.0.0.7:22", Box::new(next.clone()));
        next_views.configure_host(
            third,
            Some("host-one".to_owned()),
            Some("/start".to_owned()),
        );
        assert!(next_views.open(third));
        let request = match next.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/home/ops");
                *request
            }
            other => panic!("the remembered folder was asked for, got {other:?}"),
        };
        next.reply(request, "/home/ops", &[("logs", FileKind::Directory)]);
        next_views.pump();
        assert_eq!(
            next_views.browser(third).and_then(FileBrowser::path),
            Some("/home/ops")
        );

        // Back and forward are hand navigation: on the remote column they stop shell
        // following, while the local column leaves following alone (R4).
        let follow_session = SessionId::new();
        let follow_remote = FakeChannel::accepting();
        let follow_local = FakeChannel::accepting();
        let mut follow_views = FileViews::new();
        follow_views.attach(
            follow_session,
            "web",
            "deploy@10.0.0.7:22",
            Box::new(follow_remote.clone()),
        );
        follow_views.attach_local_for_test(follow_session, Box::new(follow_local.clone()));
        follow_remote.reply(1, "/home/deploy", &[("docs", FileKind::Directory)]);
        follow_local.reply(1, "/work", &[("project", FileKind::Directory)]);
        assert!(follow_views.open(follow_session));
        follow_views.pump();
        assert!(follow_views.follows(follow_session));
        assert!(follow_views.list_at(follow_session, FileSource::Local, "/work/sub"));
        let request = match follow_local.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/work/sub");
                *request
            }
            other => panic!("a local listing was asked for, got {other:?}"),
        };
        follow_local.reply(request, "/work/sub", &[]);
        follow_views.pump();
        assert!(follow_views.back_in(follow_session, FileSource::Local));
        let request = match follow_local.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/work");
                *request
            }
            other => panic!("local back asked for /work, got {other:?}"),
        };
        follow_local.reply(request, "/work", &[("project", FileKind::Directory)]);
        follow_views.pump();
        assert!(
            follow_views.follows(follow_session),
            "local history navigation leaves remote following on"
        );
        follow_views.note_terminal_directory(follow_session, "/var/log", true);
        let request = match follow_remote.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/var/log");
                *request
            }
            other => panic!("following asked for /var/log, got {other:?}"),
        };
        follow_remote.reply(request, "/var/log", &[("syslog", FileKind::File)]);
        follow_views.pump();
        assert!(follow_views.follows(follow_session));
        assert!(follow_views.back_in(follow_session, FileSource::Remote));
        let request = match follow_remote.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/home/deploy");
                *request
            }
            other => panic!("remote back asked for /home/deploy, got {other:?}"),
        };
        follow_remote.reply(request, "/home/deploy", &[("docs", FileKind::Directory)]);
        follow_views.pump();
        assert!(
            !follow_views.follows(follow_session),
            "remote back is hand navigation and stops following"
        );
        follow_views.note_terminal_directory(follow_session, "/home/deploy", true);
        follow_views.set_follow(follow_session, true);
        assert!(follow_views.follows(follow_session));
        assert!(follow_views.can_forward_in(follow_session, FileSource::Remote));
        assert!(follow_views.forward_in(follow_session, FileSource::Remote));
        let request = match follow_remote.requests().last() {
            Some(BrowseRequest::List { request, path, .. }) => {
                assert_eq!(path, "/var/log");
                *request
            }
            other => panic!("remote forward asked for /var/log, got {other:?}"),
        };
        follow_remote.reply(request, "/var/log", &[("syslog", FileKind::File)]);
        follow_views.pump();
        assert!(
            !follow_views.follows(follow_session),
            "remote forward is hand navigation and stops following"
        );
    }
}
