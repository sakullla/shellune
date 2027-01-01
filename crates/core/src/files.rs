//! Browsing a remote directory (R9, R12).
//!
//! The model here is a small state machine with one job: it may only report a
//! directory listing that a server really returned for the request it is waiting
//! for. Three rules follow from that, and each of them is what keeps the file view
//! honest:
//!
//! * a browser belongs to one session ([SessionId]) and carries the host it was
//!   opened for, so two hosts can be browsed at once and neither can show the
//!   other's entries;
//! * every request has its own number, and a response for any other number is
//!   ignored - a late answer from a directory the user already left cannot replace
//!   what is on screen;
//! * a failure keeps the path it happened at instead of silently moving elsewhere,
//!   so "not found" and "permission denied" describe the path the user asked for.
//!
//! Paths are POSIX paths and travel as the exact strings the user and the server
//! use: nothing here decodes, escapes or upper-cases them, which is why a name with
//! Chinese characters or spaces keeps its meaning all the way from the directory
//! entry into the next request.
//!
//! Mutations follow the same three rules (R11). A name is checked against the listing
//! that is on screen before anything is sent, so a name that would mean another path
//! never reaches the server; a mutation answer carries a step per path the server
//! really reached, so a recursive delete reports each item it removed and each one it
//! could not; and after the answer the browser lists the directory again, because
//! the only trustworthy statement about the result is the server's own next listing.

use crate::ids::SessionId;

/// What one entry in a directory is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A directory, which can be opened.
    Directory,
    /// A regular file.
    File,
    /// A symbolic link, whose target the browser has not resolved.
    Symlink,
    /// Anything else the server reported: a socket, a device, a fifo.
    Other,
}

impl FileKind {
    /// Short label the view prints beside the name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Directory => "Directory",
            Self::File => "File",
            Self::Symlink => "Link",
            Self::Other => "Other",
        }
    }

    /// Whether the entry is a directory the user can open.
    #[must_use]
    pub fn is_directory(self) -> bool {
        matches!(self, Self::Directory)
    }
}

/// One entry of a directory, exactly as the server named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    name: String,
    kind: FileKind,
    size: Option<u64>,
    modified: Option<u64>,
    permissions: Option<u32>,
    owner: Option<String>,
    group: Option<String>,
    link_target: Option<String>,
}

impl DirEntry {
    /// What the views draw where a directory entry has no reported value.
    pub const UNAVAILABLE: &'static str = "—";

    /// An entry, or None when the name cannot be one.
    ///
    /// A directory listing never contains "." or ".." as entries of its own - those
    /// are the browser's own navigation - and a name with a separator in it would
    /// turn "open this entry" into "open some other path", so both are refused
    /// instead of being shown.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: FileKind, size: Option<u64>) -> Option<Self> {
        let name = name.into();
        if !is_single_name(&name) {
            return None;
        }
        Some(Self {
            name,
            kind,
            size,
            modified: None,
            permissions: None,
            owner: None,
            group: None,
            link_target: None,
        })
    }

    /// The entry with the time it was last modified, in seconds since the Unix epoch,
    /// when the server or the file system reported one.
    #[must_use]
    pub fn with_modified(mut self, modified: Option<u64>) -> Self {
        self.modified = modified;
        self
    }

    /// The entry with its POSIX permission bits (`mode & 0o7777`), when reported.
    #[must_use]
    pub fn with_permissions(mut self, permissions: Option<u32>) -> Self {
        self.permissions = permissions.map(|mode| mode & 0o7777);
        self
    }

    /// The entry with its owning user and group, when the server or file system reported them.
    ///
    /// Empty strings are dropped so the view can draw [`Self::UNAVAILABLE`] instead of a
    /// blank cell. A server that reports neither leaves both as `None`.
    #[must_use]
    pub fn with_owner_group(mut self, owner: Option<String>, group: Option<String>) -> Self {
        self.owner = owner.filter(|owner| !owner.is_empty());
        self.group = group.filter(|group| !group.is_empty());
        self
    }

    /// The entry with its target of a symbolic link, when resolved.
    #[must_use]
    pub fn with_link_target(mut self, link_target: Option<String>) -> Self {
        self.link_target = link_target.filter(|target| !target.is_empty());
        self
    }

    /// The owning user reported for the entry, when known.
    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    /// The owning group reported for the entry, when known.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The owning user to draw, using [`Self::UNAVAILABLE`] when none was reported.
    #[must_use]
    pub fn owner_display(&self) -> &str {
        self.owner.as_deref().unwrap_or(Self::UNAVAILABLE)
    }

    /// The owning group to draw, using [`Self::UNAVAILABLE`] when none was reported.
    #[must_use]
    pub fn group_display(&self) -> &str {
        self.group.as_deref().unwrap_or(Self::UNAVAILABLE)
    }

    /// The permission string to draw, using [`Self::UNAVAILABLE`] when none was reported.
    #[must_use]
    pub fn permissions_display(&self) -> String {
        self.symbolic_permissions()
            .unwrap_or_else(|| Self::UNAVAILABLE.to_owned())
    }

    /// Parses the owning user and group out of a POSIX `ls -l` style longname.
    ///
    /// A longname looks like `-rw-r--r-- 1 alice staff 4096 Jan 1 12:00 notes.txt`.
    /// Only the shape that carries the mode, link count, owner, group, size and date is
    /// read, so an arbitrary name containing spaces is never mistaken for two accounts.
    /// Returns `(None, None)` when the string is not that form.
    #[must_use]
    pub fn parse_longname_owner_group(longname: &str) -> (Option<String>, Option<String>) {
        let fields: Vec<&str> = longname.split_whitespace().collect();
        if fields.len() < 9 {
            return (None, None);
        }
        let mode = fields[0];
        let valid_mode = mode.len() >= 10
            && mode
                .chars()
                .next()
                .is_some_and(|kind| matches!(kind, 'd' | '-' | 'l' | 'b' | 'c' | 'p' | 's'));
        let links_numeric = !fields[1].is_empty() && fields[1].bytes().all(|b| b.is_ascii_digit());
        let size_numeric = !fields[4].is_empty() && fields[4].bytes().all(|b| b.is_ascii_digit());
        let month = matches!(
            fields[5],
            "Jan"
                | "Feb"
                | "Mar"
                | "Apr"
                | "May"
                | "Jun"
                | "Jul"
                | "Aug"
                | "Sep"
                | "Oct"
                | "Nov"
                | "Dec"
        );
        let day_numeric = !fields[6].is_empty() && fields[6].bytes().all(|b| b.is_ascii_digit());
        let clock = (fields[7].contains(':')
            && fields[7].bytes().all(|b| b.is_ascii_digit() || b == b':'))
            || (fields[7].len() == 4 && fields[7].bytes().all(|b| b.is_ascii_digit()));
        if !(valid_mode && links_numeric && size_numeric && month && day_numeric && clock) {
            return (None, None);
        }
        let owner = (!fields[2].is_empty()).then(|| fields[2].to_owned());
        let group = (!fields[3].is_empty()).then(|| fields[3].to_owned());
        (owner, group)
    }

    /// When the entry was last modified, in seconds since the Unix epoch.
    #[must_use]
    pub fn modified(&self) -> Option<u64> {
        self.modified
    }

    /// POSIX permission bits (`0o0000..=0o7777`), when the server or file system reported them.
    #[must_use]
    pub fn permissions(&self) -> Option<u32> {
        self.permissions
    }

    /// Symbolic POSIX permission string (e.g. `rwxr-xr-x`), when permissions were reported.
    #[must_use]
    pub fn symbolic_permissions(&self) -> Option<String> {
        self.permissions.map(Self::format_permissions_symbolic)
    }

    /// Octal POSIX permission string (e.g. `0755`), when permissions were reported.
    #[must_use]
    pub fn octal_permissions(&self) -> Option<String> {
        self.permissions.map(Self::format_permissions_octal)
    }

    /// Target path of a symbolic link, when known.
    #[must_use]
    pub fn link_target(&self) -> Option<&str> {
        self.link_target.as_deref()
    }

    /// Formats POSIX permission bits (`mode & 0o7777`) as a 9-character `rwxr-xr-x` string,
    /// including setuid (`s`/`S`), setgid (`s`/`S`) and sticky (`t`/`T`) bits.
    #[must_use]
    pub fn format_permissions_symbolic(mode: u32) -> String {
        let mode = mode & 0o7777;
        let mut out = String::with_capacity(9);
        out.push(if mode & 0o400 != 0 { 'r' } else { '-' });
        out.push(if mode & 0o200 != 0 { 'w' } else { '-' });
        out.push(match (mode & 0o100 != 0, mode & 0o4000 != 0) {
            (true, true) => 's',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
        out.push(if mode & 0o040 != 0 { 'r' } else { '-' });
        out.push(if mode & 0o020 != 0 { 'w' } else { '-' });
        out.push(match (mode & 0o010 != 0, mode & 0o2000 != 0) {
            (true, true) => 's',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
        out.push(if mode & 0o004 != 0 { 'r' } else { '-' });
        out.push(if mode & 0o002 != 0 { 'w' } else { '-' });
        out.push(match (mode & 0o001 != 0, mode & 0o1000 != 0) {
            (true, true) => 't',
            (false, true) => 'T',
            (true, false) => 'x',
            (false, false) => '-',
        });
        out
    }

    /// Formats POSIX permission bits (`mode & 0o7777`) as a 4-digit octal string (e.g. `0755`).
    #[must_use]
    pub fn format_permissions_octal(mode: u32) -> String {
        format!("{:04o}", mode & 0o7777)
    }

    /// Parses an octal POSIX mode string (`0000..=07777`: 1 to 4 octal digits, or a single
    /// leading `'0'` followed by 4 octal digits such as `04755` or `07777`).
    ///
    /// # Errors
    ///
    /// Returns [`NameProblem::InvalidPermissions`] when the input is empty, exceeds the
    /// allowed octal format/range, or contains any non-octal character.
    pub fn parse_permissions_octal(input: &str) -> Result<u32, NameProblem> {
        let trimmed = input.trim();
        let valid_len = !trimmed.is_empty()
            && (trimmed.len() <= 4 || (trimmed.len() == 5 && trimmed.starts_with('0')));
        if !valid_len || !trimmed.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
            return Err(NameProblem::InvalidPermissions);
        }
        u32::from_str_radix(trimmed, 8)
            .ok()
            .filter(|mode| *mode <= 0o7777)
            .ok_or(NameProblem::InvalidPermissions)
    }

    /// The name the server reported, unchanged.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the entry is.
    #[must_use]
    pub fn kind(&self) -> FileKind {
        self.kind
    }

    /// Size in bytes, when the server reported one.
    #[must_use]
    pub fn size(&self) -> Option<u64> {
        self.size
    }

    /// Whether opening this entry lists another directory.
    #[must_use]
    pub fn is_directory(&self) -> bool {
        self.kind.is_directory()
    }
}

/// The entries of one directory, in the order the view lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryListing {
    path: String,
    entries: Vec<DirEntry>,
}

impl DirectoryListing {
    /// A listing of one path.
    ///
    /// The order is decided here and not by the server: directories first, then
    /// names without regard to case, then the exact name. A server orders entries
    /// differently on different file systems, and a list that reshuffles itself
    /// between two reads of the same directory is hard to use.
    #[must_use]
    pub fn new(path: impl AsRef<str>, entries: Vec<DirEntry>) -> Self {
        let mut entries = entries;
        entries.sort_by(|left, right| {
            right
                .is_directory()
                .cmp(&left.is_directory())
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.name.cmp(&right.name))
        });
        Self {
            path: normalize_path(path.as_ref()),
            entries,
        }
    }

    /// The absolute path this listing belongs to.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The entries, in view order.
    #[must_use]
    pub fn entries(&self) -> &[DirEntry] {
        &self.entries
    }

    /// Whether the directory really is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Why a directory could not be listed.
///
/// The variants are the situations the user can tell apart and act on differently:
/// a server without SFTP needs an administrator, a wrong path needs another path, a
/// refused directory needs different permissions, and a lost connection needs the
/// session to be looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseFailure {
    /// SFTP cannot be used on this connection at all.
    Unavailable {
        /// What the server or the protocol said, so the reason is specific.
        reason: String,
    },
    /// The path does not exist.
    NotFound {
        /// The path that was asked for.
        path: String,
    },
    /// The path is not a directory, so it has no listing.
    NotADirectory {
        /// The path that was asked for.
        path: String,
    },
    /// The server refused to let this user read the directory.
    PermissionDenied {
        /// The path that was asked for.
        path: String,
    },
    /// The path already exists, so the change that needed a free name cannot happen.
    AlreadyExists {
        /// The path that is already taken.
        path: String,
    },
    /// The connection ended, or was never usable for this request.
    ConnectionLost {
        /// What the transport reported.
        reason: String,
    },
    /// The server refused the request for a reason of its own.
    Refused {
        /// The reason the server gave.
        reason: String,
    },
}

impl BrowseFailure {
    /// Whether the failure says the connection is gone rather than the path.
    #[must_use]
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::ConnectionLost { .. })
    }

    /// The path the failure is about, when it is about one.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::NotFound { path }
            | Self::NotADirectory { path }
            | Self::PermissionDenied { path }
            | Self::AlreadyExists { path } => Some(path),
            _ => None,
        }
    }
}

impl std::fmt::Display for BrowseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable { reason } => write!(
                formatter,
                "SFTP is not available on this server, so its files cannot be browsed: {reason}"
            ),
            Self::NotFound { path } => write!(formatter, "{path} does not exist on the server"),
            Self::NotADirectory { path } => write!(formatter, "{path} is not a directory"),
            // The same variant is returned by listings, creates, renames and deletes,
            // so the sentence must not claim one of them: "read" here would describe a
            // delete as something it never was.
            Self::PermissionDenied { path } => {
                write!(formatter, "the server refused access to {path}")
            }
            Self::AlreadyExists { path } => {
                write!(formatter, "{path} already exists on the server")
            }
            Self::ConnectionLost { reason } => {
                write!(formatter, "the connection was lost: {reason}")
            }
            Self::Refused { reason } => {
                write!(formatter, "the server refused the request: {reason}")
            }
        }
    }
}

/// What the browser currently knows about the directory it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseState {
    /// A request is in flight and nothing is known about its answer yet.
    Loading,
    /// A real listing.
    Ready(DirectoryListing),
    /// The last request failed.
    Failed(BrowseFailure),
}

impl BrowseState {
    /// Whether a request is in flight.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// The listing, when the last request succeeded.
    #[must_use]
    pub fn listing(&self) -> Option<&DirectoryListing> {
        match self {
            Self::Ready(listing) => Some(listing),
            _ => None,
        }
    }

    /// The failure, when the last request failed.
    #[must_use]
    pub fn failure(&self) -> Option<&BrowseFailure> {
        match self {
            Self::Failed(failure) => Some(failure),
            _ => None,
        }
    }
}

/// What the browser asks the connection to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseRequest {
    /// List the directory the login starts in.
    Home {
        /// Request number the answer must carry.
        request: u64,
    },
    /// List one absolute path.
    List {
        /// Request number the answer must carry.
        request: u64,
        /// The absolute path to list.
        path: String,
    },
    /// Create one directory inside the directory on screen.
    CreateDirectory {
        /// Request number the answer must carry.
        request: u64,
        /// The directory the new one goes into.
        directory: String,
        /// The single name the new directory gets.
        name: String,
    },
    /// Rename one entry of the directory on screen, without moving it elsewhere.
    Rename {
        /// Request number the answer must carry.
        request: u64,
        /// The full path that is renamed.
        from: String,
        /// The full path it becomes; same directory, new name.
        to: String,
    },
    /// Delete one entry of the directory on screen, with everything inside it.
    Delete {
        /// Request number the answer must carry.
        request: u64,
        /// The full path that is deleted.
        path: String,
        /// What the entry is, as the listing reported it.
        kind: FileKind,
    },
    /// Change POSIX permissions of entries of the directory on screen.
    SetPermissions {
        /// Request number the answer must carry.
        request: u64,
        /// The full paths whose permissions are changed.
        paths: Vec<String>,
        /// POSIX permission bits (`0o0000..=0o7777`).
        mode: u32,
        /// Whether a directory's entries are changed with it.
        recursive: bool,
    },
}

impl BrowseRequest {
    /// The number the answer must carry.
    #[must_use]
    pub fn request(&self) -> u64 {
        match self {
            Self::Home { request }
            | Self::List { request, .. }
            | Self::CreateDirectory { request, .. }
            | Self::Rename { request, .. }
            | Self::Delete { request, .. }
            | Self::SetPermissions { request, .. } => *request,
        }
    }

    /// The path that was asked for, when one was named.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Home { .. } => None,
            Self::List { path, .. } => Some(path),
            // A mutation names a directory and a name separately, so there is no one
            // path this request is "about" until the server answers; the action
            // carries the target.
            Self::CreateDirectory { .. }
            | Self::Rename { .. }
            | Self::Delete { .. }
            | Self::SetPermissions { .. } => None,
        }
    }

    /// Whether this request asks for a listing rather than a change.
    #[must_use]
    pub fn is_listing(&self) -> bool {
        matches!(self, Self::Home { .. } | Self::List { .. })
    }
}

/// What a change asked the server to do.
///
/// The action names the exact target - the full path of a new directory, both names
/// of a rename, the full path and kind of a delete - so a confirmation, a report and a
/// test all talk about the same object instead of about "the entry".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutationAction {
    /// Create one directory at this full path.
    CreateDirectory {
        /// The path the new directory gets.
        path: String,
    },
    /// Rename one entry, keeping it in the same directory.
    Rename {
        /// The full path that is renamed.
        from: String,
        /// The full path it becomes.
        to: String,
    },
    /// Delete one entry, and everything inside it when it is a directory.
    Delete {
        /// The full path that is deleted.
        path: String,
        /// What the entry was, as the listing reported it.
        kind: FileKind,
    },
    /// Change POSIX permissions of one or more entries.
    SetPermissions {
        /// The full paths whose permissions are changed.
        paths: Vec<String>,
        /// POSIX permission bits (`0o0000..=0o7777`).
        mode: u32,
        /// Whether a directory's entries are changed with it.
        recursive: bool,
    },
}

impl MutationAction {
    /// The path the change is about: what is created, renamed, deleted or modified.
    ///
    /// A batch permissions change names several paths; its first path is returned here
    /// and [`MutationOutcome`] carries the full list in its steps.
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            Self::CreateDirectory { path } | Self::Delete { path, .. } => path,
            Self::SetPermissions { paths, .. } => paths.first().map_or("", String::as_str),
            Self::Rename { from, .. } => from,
        }
    }

    /// Whether the action may reach more than the one path it names.
    #[must_use]
    pub fn is_recursive(&self) -> bool {
        matches!(
            self,
            Self::Delete {
                kind: FileKind::Directory,
                ..
            } | Self::SetPermissions {
                recursive: true,
                ..
            }
        )
    }
}

/// One path a change really reached, and what the server did with it.
///
/// A mutation that failed entirely still reports one step, so "nothing happened" and
/// "everything happened" never look the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationStep {
    path: String,
    kind: Option<FileKind>,
    failure: Option<BrowseFailure>,
}

impl MutationStep {
    /// A path the server changed.
    #[must_use]
    pub fn done(path: impl Into<String>, kind: Option<FileKind>) -> Self {
        Self {
            path: path.into(),
            kind,
            failure: None,
        }
    }

    /// A path the server refused, with the reason it gave.
    #[must_use]
    pub fn failed(path: impl Into<String>, kind: Option<FileKind>, failure: BrowseFailure) -> Self {
        Self {
            path: path.into(),
            kind,
            failure: Some(failure),
        }
    }

    /// The path this step is about.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// What the path was, when the change knew.
    #[must_use]
    pub fn kind(&self) -> Option<FileKind> {
        self.kind
    }

    /// Why this path was not changed, when it was not.
    #[must_use]
    pub fn failure(&self) -> Option<&BrowseFailure> {
        self.failure.as_ref()
    }

    /// Whether the server really changed this path.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.failure.is_none()
    }
}

/// What one change really did: every path it reached, in the order it reached them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationOutcome {
    action: MutationAction,
    steps: Vec<MutationStep>,
}

impl MutationOutcome {
    /// The result of a change, from the steps the server reported.
    #[must_use]
    pub fn new(action: MutationAction, steps: Vec<MutationStep>) -> Self {
        Self { action, steps }
    }

    /// A change that never reached the path it names.
    #[must_use]
    pub fn refused(action: MutationAction, failure: BrowseFailure) -> Self {
        let path = action.target().to_owned();
        let kind = match &action {
            MutationAction::CreateDirectory { .. } => Some(FileKind::Directory),
            MutationAction::Delete { kind, .. } => Some(*kind),
            MutationAction::Rename { .. } | MutationAction::SetPermissions { .. } => None,
        };
        Self {
            action,
            steps: vec![MutationStep::failed(path, kind, failure)],
        }
    }

    /// What was asked.
    #[must_use]
    pub fn action(&self) -> &MutationAction {
        &self.action
    }

    /// Every path the change reached, removed first for a recursive delete.
    #[must_use]
    pub fn steps(&self) -> &[MutationStep] {
        &self.steps
    }

    /// Whether the server changed everything the change asked for.
    ///
    /// A change that reached nothing at all is not a success: "no path was touched" is
    /// exactly what an answer to a request nobody served looks like.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        !self.steps.is_empty() && self.steps.iter().all(MutationStep::is_done)
    }

    /// How many paths the server changed.
    #[must_use]
    pub fn changed(&self) -> usize {
        self.steps.iter().filter(|step| step.is_done()).count()
    }

    /// How many paths the server refused.
    #[must_use]
    pub fn refused_paths(&self) -> usize {
        self.steps.len() - self.changed()
    }

    /// The paths the server did not change, with the reason for each.
    pub fn failures(&self) -> impl Iterator<Item = &MutationStep> {
        self.steps.iter().filter(|step| step.failure.is_some())
    }

    /// The first reason the server gave, when it refused anything.
    #[must_use]
    pub fn first_failure(&self) -> Option<&BrowseFailure> {
        self.steps.iter().find_map(|step| step.failure.as_ref())
    }
}

impl std::fmt::Display for MutationOutcome {
    /// One line about the whole change; the steps carry the details.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let target = match &self.action {
            MutationAction::SetPermissions { paths, .. } if paths.len() > 1 => {
                format!("{} paths", paths.len())
            }
            other => other.target().to_owned(),
        };
        if self.succeeded() {
            return write!(
                formatter,
                "{target} changed {} path(s) on the server",
                self.steps.len()
            );
        }
        write!(
            formatter,
            "{} of {} path(s) under {target} were not changed",
            self.refused_paths(),
            self.steps.len()
        )?;
        if let Some(failure) = self.first_failure() {
            write!(formatter, ": {failure}")?;
        }
        Ok(())
    }
}

/// Why a name cannot be used for a change, decided before anything is sent.
///
/// Each of these would otherwise turn into a request about a different path than the
/// one the user sees, or a request the server would only answer with a bare failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameProblem {
    /// Nothing is on screen to change, so there is no directory to change it in.
    NoDirectory,
    /// The name is empty.
    Empty,
    /// The name is "." or "..", which are navigation rather than names.
    Navigation,
    /// The name holds a separator, so it would mean another path entirely.
    Separator,
    /// An entry with that name is already in the listing on screen.
    Taken,
    /// The entry being changed is not in the listing on screen.
    Missing,
    /// A rename to the same name changes nothing.
    Unchanged,
    /// The octal POSIX permission value is not between `0000` and `07777`.
    InvalidPermissions,
}

impl std::fmt::Display for NameProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDirectory => write!(formatter, "no directory is open to change"),
            Self::Empty => write!(formatter, "a name cannot be empty"),
            Self::Navigation => write!(formatter, "the names \".\" and \"..\" are navigation"),
            Self::Separator => write!(
                formatter,
                "a name cannot contain a separator; use one directory at a time"
            ),
            Self::Taken => write!(formatter, "an entry with that name already exists here"),
            Self::Missing => write!(formatter, "that entry is not in this directory"),
            Self::Unchanged => write!(formatter, "the name did not change"),
            Self::InvalidPermissions => {
                write!(
                    formatter,
                    "permissions must be an octal mode from 0000 to 07777"
                )
            }
        }
    }
}

/// What the connection answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseResponse {
    /// A directory was read.
    Listed {
        /// The request this answers.
        request: u64,
        /// The absolute path that was read.
        path: String,
        /// Its entries.
        entries: Vec<DirEntry>,
    },
    /// The request failed.
    Failed {
        /// The request this answers.
        request: u64,
        /// Why it failed.
        failure: BrowseFailure,
    },
    /// A change was attempted, and this is every path it reached.
    ///
    /// It is an answer even when the change failed: the report names the paths and the
    /// reasons, so the view can say what really happened instead of only that
    /// something did not work.
    Changed {
        /// The request this answers.
        request: u64,
        /// What the change really did.
        outcome: MutationOutcome,
    },
}

impl BrowseResponse {
    /// The request this answers.
    #[must_use]
    pub fn request(&self) -> u64 {
        match self {
            Self::Listed { request, .. }
            | Self::Failed { request, .. }
            | Self::Changed { request, .. } => *request,
        }
    }

    /// The change this answer reports, when it reports one.
    #[must_use]
    pub fn outcome(&self) -> Option<&MutationOutcome> {
        match self {
            Self::Changed { outcome, .. } => Some(outcome),
            _ => None,
        }
    }
}

/// The directory view of one session.
#[derive(Debug)]
pub struct FileBrowser {
    owner: SessionId,
    host: String,
    target: String,
    path: Option<String>,
    state: BrowseState,
    outstanding: Option<u64>,
    next_request: u64,
    /// What the last change really did, until another one is attempted.
    outcome: Option<MutationOutcome>,
    /// Whether the request being waited for is a change rather than a listing.
    changing: bool,
}

impl FileBrowser {
    /// A browser for one session, before anything was listed.
    ///
    /// The host and the target are kept with the browser so a view cannot show a
    /// path without saying which machine it belongs to.
    #[must_use]
    pub fn new(owner: SessionId, host: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            owner,
            host: host.into(),
            target: target.into(),
            path: None,
            state: BrowseState::Loading,
            outstanding: None,
            next_request: 1,
            outcome: None,
            changing: false,
        }
    }

    /// The session this browser belongs to.
    #[must_use]
    pub fn owner(&self) -> SessionId {
        self.owner
    }

    /// The host the browser shows, as the user sees it.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The address the session talks to.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The path the current state belongs to, once one is known.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// What is known about that path.
    #[must_use]
    pub fn state(&self) -> &BrowseState {
        &self.state
    }

    /// Whether the browser is waiting for an answer.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.outstanding.is_some()
    }

    /// Whether the answer being waited for is a change, not a listing.
    ///
    /// It is what the view says while a rename or a delete is with the server: the
    /// entries are still there to read, so silence would look like nothing happened.
    #[must_use]
    pub fn is_changing(&self) -> bool {
        self.changing
    }

    /// Discards the visible contents and any pending operation, retaining the
    /// channel's sequence so a late reply cannot populate a reopened panel.
    pub fn clear_view(&mut self) {
        self.path = None;
        self.state = BrowseState::Loading;
        self.outstanding = None;
        self.outcome = None;
        self.changing = false;
    }

    /// Shares this channel's request numbers with a background reader. The
    /// caller handles this response independently of the visible directory.
    pub fn background_list(&mut self, path: String) -> BrowseRequest {
        let request = self.next_request;
        self.next_request += 1;
        BrowseRequest::List { request, path }
    }

    /// Asks for the directory the login starts in.
    pub fn begin_home(&mut self) -> BrowseRequest {
        let request = self.begin();
        BrowseRequest::Home { request }
    }

    /// Asks again for the directory currently shown, or the login directory.
    pub fn refresh(&mut self) -> BrowseRequest {
        match self.path.clone() {
            Some(path) => self.begin_list(path),
            None => self.begin_home(),
        }
    }

    /// Asks for one path.
    pub fn begin_list(&mut self, path: impl Into<String>) -> BrowseRequest {
        let path = normalize_path(&path.into());
        let request = self.begin();
        self.path = Some(path.clone());
        BrowseRequest::List { request, path }
    }

    /// Opens one entry of the current listing.
    ///
    /// Returns None when the entry is not a directory or is not in the listing on
    /// screen: a view can only open what the server really reported, and a name is
    /// never joined into a path unless the listing carried it.
    pub fn open(&mut self, name: &str) -> Option<BrowseRequest> {
        let path = self.path.clone()?;
        let BrowseState::Ready(listing) = &self.state else {
            return None;
        };
        let entry = listing
            .entries()
            .iter()
            .find(|entry| entry.name() == name)?;
        if !entry.is_directory() {
            return None;
        }
        Some(self.begin_list(join_path(&path, entry.name())))
    }

    /// Goes to the parent of the directory shown.
    ///
    /// None at the root, and while no path is known: there is nowhere above
    /// either, and guessing one would list a directory the user did not ask for.
    pub fn up(&mut self) -> Option<BrowseRequest> {
        let path = self.path.clone()?;
        let parent = parent_path(&path)?;
        Some(self.begin_list(parent))
    }

    /// What the last change really did, until another attempt replaces it.
    #[must_use]
    pub fn last_outcome(&self) -> Option<&MutationOutcome> {
        self.outcome.as_ref()
    }

    /// The directory the listing on screen belongs to, when there is one.
    ///
    /// A change is only ever asked for inside a directory the server really listed:
    /// before that answer there is no path to put a new entry into.
    #[must_use]
    pub fn current_directory(&self) -> Option<&str> {
        match &self.state {
            BrowseState::Ready(listing) => Some(listing.path()),
            _ => None,
        }
    }

    /// The entry with this name, as the listing on screen reported it.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<&DirEntry> {
        match &self.state {
            BrowseState::Ready(listing) => {
                listing.entries().iter().find(|entry| entry.name() == name)
            }
            _ => None,
        }
    }

    /// Asks for a new directory called name inside the directory on screen.
    ///
    /// The name is checked here, before the request exists: a name with a separator
    /// would create a path the user did not name, and a name that is already there
    /// would be a request the server can only refuse. Nothing is sent in either case,
    /// which is why the caller can show the reason without a round trip.
    pub fn create_directory(&mut self, name: &str) -> Result<BrowseRequest, NameProblem> {
        let directory = self
            .current_directory()
            .ok_or(NameProblem::NoDirectory)?
            .to_owned();
        self.check_free_name(name)?;
        let request = self.take_number();
        self.outcome = None;
        self.changing = true;
        Ok(BrowseRequest::CreateDirectory {
            request,
            directory,
            name: name.to_owned(),
        })
    }

    /// Asks to rename the entry called name to new_name, in place.
    pub fn rename(&mut self, name: &str, new_name: &str) -> Result<BrowseRequest, NameProblem> {
        let directory = self
            .current_directory()
            .ok_or(NameProblem::NoDirectory)?
            .to_owned();
        if self.entry(name).is_none() {
            return Err(NameProblem::Missing);
        }
        if name == new_name {
            return Err(NameProblem::Unchanged);
        }
        self.check_free_name(new_name)?;
        let from = join_path(&directory, name);
        let to = join_path(&directory, new_name);
        let request = self.take_number();
        self.outcome = None;
        self.changing = true;
        Ok(BrowseRequest::Rename { request, from, to })
    }

    /// Asks to delete the entry called name, with everything inside it.
    ///
    /// The kind travels with the request because the confirmation has to say what is
    /// being deleted - a directory takes its contents with it, a file does not - and
    /// because a second read of the name could be about a different entry.
    pub fn delete(&mut self, name: &str) -> Result<BrowseRequest, NameProblem> {
        let directory = self
            .current_directory()
            .ok_or(NameProblem::NoDirectory)?
            .to_owned();
        let entry = self.entry(name).ok_or(NameProblem::Missing)?;
        let path = join_path(&directory, entry.name());
        let kind = entry.kind();
        let request = self.take_number();
        self.outcome = None;
        self.changing = true;
        Ok(BrowseRequest::Delete {
            request,
            path,
            kind,
        })
    }

    /// Asks to change POSIX permissions of one entry in the directory on screen.
    pub fn set_permissions(&mut self, name: &str, mode: u32) -> Result<BrowseRequest, NameProblem> {
        self.set_permissions_recursive(name, mode, false)
    }

    /// Asks to change POSIX permissions of one entry, and of a directory's contents too
    /// when `recursive` is set.
    pub fn set_permissions_recursive(
        &mut self,
        name: &str,
        mode: u32,
        recursive: bool,
    ) -> Result<BrowseRequest, NameProblem> {
        self.set_permissions_many(&[name.to_owned()], mode, recursive)
    }

    /// Asks to change POSIX permissions of several entries of the directory on screen in
    /// one request, and of each directory's contents too when `recursive` is set.
    ///
    /// Every name is checked against the listing on screen before anything is sent, so
    /// the request can only name entries the user really saw.
    pub fn set_permissions_many(
        &mut self,
        names: &[String],
        mode: u32,
        recursive: bool,
    ) -> Result<BrowseRequest, NameProblem> {
        let directory = self
            .current_directory()
            .ok_or(NameProblem::NoDirectory)?
            .to_owned();
        if mode > 0o7777 {
            return Err(NameProblem::InvalidPermissions);
        }
        if names.is_empty() {
            return Err(NameProblem::Missing);
        }
        let mut paths = Vec::with_capacity(names.len());
        for name in names {
            let entry = self.entry(name).ok_or(NameProblem::Missing)?;
            paths.push(join_path(&directory, entry.name()));
        }
        let request = self.take_number();
        self.outcome = None;
        self.changing = true;
        Ok(BrowseRequest::SetPermissions {
            request,
            paths,
            mode,
            recursive,
        })
    }

    /// Checks that a name can become one new entry of the directory on screen.
    fn check_free_name(&self, name: &str) -> Result<(), NameProblem> {
        check_name(name)?;
        if self.entry(name).is_some() {
            return Err(NameProblem::Taken);
        }
        Ok(())
    }

    /// Applies an answer, returning whether it belonged to the open request.
    ///
    /// An answer for another request is dropped: it belongs to a directory the user
    /// has already left, to a request this browser never made, or to a change that was
    /// replaced by a newer one. That single check is what keeps a late answer from
    /// overwriting the listing on screen.
    pub fn apply(&mut self, response: BrowseResponse) -> bool {
        if self.outstanding != Some(response.request()) {
            return false;
        }
        self.outstanding = None;
        self.changing = false;
        match response {
            BrowseResponse::Listed { path, entries, .. } => {
                let listing = DirectoryListing::new(path, entries);
                self.path = Some(listing.path().to_owned());
                self.state = BrowseState::Ready(listing);
            }
            BrowseResponse::Failed { failure, .. } => {
                // The failure names the path it is about, so the view keeps pointing
                // at the directory that could not be read instead of pretending the
                // user is somewhere else.
                if let Some(path) = failure.path() {
                    self.path = Some(normalize_path(path));
                }
                self.state = BrowseState::Failed(failure);
            }
            BrowseResponse::Changed { outcome, .. } => {
                // The listing on screen stays until the server's next listing arrives:
                // the report is what the change did, not what the directory now holds.
                self.outcome = Some(outcome);
            }
        }
        true
    }

    /// Numbers the next request and marks the browser as waiting for a listing.
    fn begin(&mut self) -> u64 {
        let request = self.take_number();
        self.state = BrowseState::Loading;
        request
    }

    /// Numbers a request that leaves the listing on screen alone.
    ///
    /// A change does not un-list the directory it happens in: the entries keep their
    /// places while the answer is missing, so a click cannot open a row that vanished.
    fn take_number(&mut self) -> u64 {
        let request = self.next_request;
        self.next_request += 1;
        self.outstanding = Some(request);
        request
    }
}

/// Whether a string can be one entry name.
///
/// A name with a separator would turn "open this entry" into "open another path",
/// and "." or ".." are the browser's navigation rather than entries of a listing.
#[must_use]
pub fn is_single_name(name: &str) -> bool {
    check_name(name).is_ok()
}

/// Checks a name that is about to become one entry of a directory.
///
/// The reason is a value rather than a bool because the view shows it: a user who
/// typed a name with a slash in it needs to read why nothing was sent, and "that is
/// not a valid name" is not a reason.
pub fn check_name(name: &str) -> Result<(), NameProblem> {
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameProblem::Navigation);
    }
    if name.contains('/') || name.contains('\0') {
        return Err(NameProblem::Separator);
    }
    Ok(())
}

/// An absolute POSIX path with dots resolved and repeated separators folded.
///
/// Nothing else is touched: a name keeps its exact characters, so a directory
/// called 文档 与 空格 is requested and compared as that string.
#[must_use]
pub fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return "/".to_owned();
    }
    let mut normalized = String::with_capacity(path.len() + 1);
    for part in parts {
        normalized.push('/');
        normalized.push_str(part);
    }
    normalized
}

/// The path of one entry inside a directory.
#[must_use]
pub fn join_path(directory: &str, name: &str) -> String {
    if directory == "/" {
        return format!("/{name}");
    }
    format!("{}/{}", directory.trim_end_matches('/'), name)
}

/// The directory above one path, or None at the root.
#[must_use]
pub fn parent_path(path: &str) -> Option<String> {
    let path = normalize_path(path);
    if path == "/" {
        return None;
    }
    let index = path.rfind('/')?;
    if index == 0 {
        Some("/".to_owned())
    } else {
        Some(path[..index].to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: FileKind) -> DirEntry {
        DirEntry::new(name, kind, None).expect("a valid entry name")
    }

    fn browser() -> FileBrowser {
        FileBrowser::new(SessionId::new(), "web", "deploy@10.0.0.7:22")
    }

    fn listed(request: u64, path: &str, entries: Vec<DirEntry>) -> BrowseResponse {
        BrowseResponse::Listed {
            request,
            path: path.to_owned(),
            entries,
        }
    }

    #[test]
    fn a_response_for_another_request_never_replaces_the_listing() {
        let mut browser = browser();
        browser.begin_home();
        browser.apply(listed(1, "/home/deploy", vec![entry("a", FileKind::File)]));
        browser.begin_list("/home/deploy/文档");

        assert!(!browser.apply(listed(
            1,
            "/elsewhere",
            vec![entry("stale", FileKind::File)]
        )));
        assert!(browser.state().is_loading());
        assert_eq!(browser.path(), Some("/home/deploy/文档"));

        assert!(browser.apply(BrowseResponse::Failed {
            request: 2,
            failure: BrowseFailure::NotFound {
                path: "/home/deploy/文档".to_owned(),
            },
        }));
        assert_eq!(
            browser.state().failure(),
            Some(&BrowseFailure::NotFound {
                path: "/home/deploy/文档".to_owned(),
            })
        );
    }

    /// A browser that really listed a directory with a few entries.
    fn listed_browser() -> FileBrowser {
        let mut browser = browser();
        browser.begin_home();
        browser.apply(listed(
            1,
            "/home/deploy",
            vec![
                entry("docs", FileKind::Directory),
                entry("notes.txt", FileKind::File),
            ],
        ));
        browser
    }

    #[test]
    fn names_that_would_mean_another_path_are_refused_before_anything_is_sent() {
        let mut browser = listed_browser();
        assert_eq!(browser.create_directory(""), Err(NameProblem::Empty));
        assert_eq!(browser.create_directory("."), Err(NameProblem::Navigation));
        assert_eq!(browser.create_directory(".."), Err(NameProblem::Navigation));
        assert_eq!(browser.create_directory("a/b"), Err(NameProblem::Separator));
        assert_eq!(
            browser.create_directory("docs"),
            Err(NameProblem::Taken),
            "a name that is already in the listing is a conflict, not a request"
        );
        assert_eq!(
            browser.delete("not-listed"),
            Err(NameProblem::Missing),
            "only an entry the server reported can be deleted"
        );
        assert_eq!(
            browser.rename("notes.txt", "notes.txt"),
            Err(NameProblem::Unchanged)
        );
        // None of the refused names took a request number, so the next real request
        // is still the one after the listing.
        let sent = browser.create_directory("logs").expect("a free name");
        assert_eq!(sent.request(), 2);
        assert!(browser.last_outcome().is_none(), "nothing was changed");
        // A recursive permissions change carries the explicit choice with the request,
        // and a batch names every checked entry in one request.
        assert_eq!(
            browser.set_permissions_recursive("docs", 0o750, true),
            Ok(BrowseRequest::SetPermissions {
                request: 3,
                paths: vec!["/home/deploy/docs".to_owned()],
                mode: 0o750,
                recursive: true,
            })
        );
        assert_eq!(
            browser
                .set_permissions_many(&["docs".to_owned(), "notes.txt".to_owned()], 0o640, true,),
            Ok(BrowseRequest::SetPermissions {
                request: 4,
                paths: vec![
                    "/home/deploy/docs".to_owned(),
                    "/home/deploy/notes.txt".to_owned()
                ],
                mode: 0o640,
                recursive: true,
            })
        );
        assert_eq!(
            browser.set_permissions_many(&["missing".to_owned()], 0o640, false),
            Err(NameProblem::Missing),
            "a batch cannot name an entry the listing does not have"
        );
        assert!(
            MutationAction::SetPermissions {
                paths: vec!["/home/deploy/docs".to_owned()],
                mode: 0o750,
                recursive: true,
            }
            .is_recursive(),
            "a recursive chmod reaches the directory's contents"
        );
        assert!(
            !MutationAction::SetPermissions {
                paths: vec!["/home/deploy/docs".to_owned()],
                mode: 0o750,
                recursive: false,
            }
            .is_recursive()
        );
    }

    #[test]
    fn a_remote_path_is_normalized_without_touching_its_characters() {
        let cases = [
            ("/a//b/./c/../d/", "/a/b/d", Some("/a/b")),
            ("", "/", None),
            ("../../..", "/", None),
            ("/a b/./", "/a b", Some("/")),
            (
                "/home/deploy/文档 与 空格",
                "/home/deploy/文档 与 空格",
                Some("/home/deploy"),
            ),
        ];
        for (raw, expected, parent) in cases {
            let path = normalize_path(raw);
            assert_eq!(path, expected, "normalizing {raw:?}");
            assert_eq!(parent_path(&path).as_deref(), parent, "parent of {raw:?}");
        }
        for (name, usable) in [
            ("文档 与 空格", true),
            (".", false),
            ("..", false),
            ("a/b", false),
            ("", false),
        ] {
            assert_eq!(
                DirEntry::new(name, FileKind::File, None).is_some(),
                usable,
                "a server entry called {name:?}"
            );
        }
        // Old entries carry no owner or group and draw as unavailable rather than blank.
        let plain = DirEntry::new("notes.txt", FileKind::File, Some(12)).expect("a valid name");
        assert_eq!(plain.owner(), None);
        assert_eq!(plain.group(), None);
        assert_eq!(plain.owner_display(), "—");
        assert_eq!(plain.group_display(), "—");
        assert_eq!(DirEntry::UNAVAILABLE, "—");
        let owned = plain
            .clone()
            .with_owner_group(Some("alice".to_owned()), Some("staff".to_owned()));
        assert_eq!(owned.owner(), Some("alice"));
        assert_eq!(owned.group(), Some("staff"));
        assert_eq!(owned.owner_display(), "alice");
        assert_eq!(owned.group_display(), "staff");
        assert_eq!(
            DirEntry::new("x", FileKind::File, None)
                .expect("a valid name")
                .with_owner_group(Some(String::new()), None)
                .owner(),
            None,
            "an empty owner is no owner at all"
        );
        // A POSIX `ls -l` longname names the owner and group; arbitrary text does not.
        assert_eq!(
            DirEntry::parse_longname_owner_group(
                "-rw-r--r-- 1 alice staff 4096 Jan 1 12:00 notes.txt"
            ),
            (Some("alice".to_owned()), Some("staff".to_owned()))
        );
        assert_eq!(
            DirEntry::parse_longname_owner_group("drwxr-xr-x 2 deploy deploy 4096 Jan 1 2026 docs"),
            (Some("deploy".to_owned()), Some("deploy".to_owned()))
        );
        assert_eq!(
            DirEntry::parse_longname_owner_group("a name with spaces"),
            (None, None)
        );
        assert_eq!(
            DirEntry::parse_longname_owner_group("-rw-r--r-- 1 alice staff"),
            (None, None)
        );
    }
}
