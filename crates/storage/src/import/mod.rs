//! Importing the saved sessions of other clients (R4).
//!
//! Every reader turns one client's files into the same [`SourcePreview`]: a list
//! of [`ImportCandidate`]s (name, address, port, user, group, private key path and
//! protocol), the sessions it [skipped](SkippedSession) with the reason, and the
//! settings it saw and did not carry over. The readers are:
//!
//! * [`putty`] — the `Sessions` key of the registry (Windows) or a `.reg` export
//!   of it (any platform);
//! * [`xshell`] — one `.xsh` file or a session directory, whose folders become
//!   groups;
//! * [`mobaxterm`] — a `.mxtsessions` export or `MobaXterm.ini`, whose `SubRep`
//!   folders become groups;
//! * [`securecrt`] — a session directory of `.ini` files, one such file, or an XML
//!   export;
//! * [`csv`] — a spreadsheet with the columns of [`csv::CSV_TEMPLATE`].
//!
//! Nothing a reader produces carries a password: a field whose name says it holds
//! a password, a passphrase or another secret is never read, and the candidate only
//! records that one was left behind. A file that is damaged, not in an encoding
//! this module reads, or not the format it claims to be is refused as a whole with
//! a [`SourceError`] naming the client, the file and the line; a refused file
//! yields no candidates. The error never repeats the text of the line, which
//! could be a saved password, and names a setting only when its name is not a
//! secret's.
//!
//! An [`ImportReview`] lays a preview over the saved hosts: it marks the candidates
//! that repeat a saved name or a saved address, port and user, lets each row be
//! chosen or left out, and plans the records the chosen rows become. The
//! [`ImportTransaction`] writes that plan, or an SSH configuration's
//! [`ImportPlan`](crate::ImportPlan), into the hosts, the groups and the forwarding
//! rules as one change: every file it touched is put back when any write fails.

pub mod csv;
pub mod mobaxterm;
pub mod putty;
mod review;
pub mod securecrt;
mod text;
mod transaction;
mod walk;
pub mod xshell;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use shellune_core::{
    ConnectionRecord, GroupPath, HostConfig, ProtocolKind, RdpConfig, SerialConfig, TelnetConfig,
    VncConfig,
};

pub use review::{ClientImportPlan, Duplicate, ImportReview, ReviewRow};
pub use transaction::{ImportTransaction, SshImportApplied, TransactionError, TransactionOutcome};

use crate::ImportOutcome;

/// The client a preview was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ImportClient {
    /// PuTTY: the registry or a `.reg` export.
    Putty,
    /// Xshell: `.xsh` session files.
    Xshell,
    /// MobaXterm: `.mxtsessions` or `MobaXterm.ini`.
    MobaXterm,
    /// SecureCRT: session `.ini` files or an XML export.
    SecureCrt,
    /// A CSV file in Shellune's own column layout.
    Csv,
}

impl ImportClient {
    /// Every client, in the order a chooser lists them.
    pub const ALL: [Self; 5] = [
        Self::Putty,
        Self::Xshell,
        Self::MobaXterm,
        Self::SecureCrt,
        Self::Csv,
    ];

    /// The product name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Putty => "PuTTY",
            Self::Xshell => "Xshell",
            Self::MobaXterm => "MobaXterm",
            Self::SecureCrt => "SecureCRT",
            Self::Csv => "CSV",
        }
    }
}

impl fmt::Display for ImportClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Where in a source a problem is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceLocation {
    /// A one-based line of a text file.
    Line(usize),
    /// A one-based line and a one-based column (a CSV field).
    Field {
        /// The line the record starts on.
        line: usize,
        /// The column, counting from one.
        column: usize,
    },
    /// A section, key or session named in the file.
    Section(String),
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line(line) => write!(formatter, "line {line}"),
            Self::Field { line, column } => write!(formatter, "line {line}, column {column}"),
            Self::Section(name) => write!(formatter, "[{name}]"),
        }
    }
}

/// Why a source could not be previewed at all.
///
/// It names the client, the file (or registry key) and, when it is about one
/// place, where in it. No candidate is produced when this is returned.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{client} import from {origin}{}: {reason}", .location.as_ref().map(|location| format!(" ({location})")).unwrap_or_default())]
pub struct SourceError {
    client: ImportClient,
    origin: String,
    location: Option<SourceLocation>,
    reason: String,
}

impl SourceError {
    pub(crate) fn new(
        client: ImportClient,
        origin: impl Into<String>,
        location: Option<SourceLocation>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            client,
            origin: origin.into(),
            location,
            reason: reason.into(),
        }
    }

    /// The client whose file failed.
    #[must_use]
    pub fn client(&self) -> ImportClient {
        self.client
    }

    /// The file or registry key that failed.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Where in it, when the failure is about one place.
    #[must_use]
    pub fn location(&self) -> Option<&SourceLocation> {
        self.location.as_ref()
    }

    /// The reason, without the location prefix.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// One session read from another client.
///
/// A candidate is what the source said, not yet a saved record: it can lack the
/// user an SSH host needs, in which case [`Self::problem`] says so and the row is
/// shown but not offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportCandidate {
    pub(crate) name: String,
    pub(crate) protocol: ProtocolKind,
    /// The host to dial, or the device of a serial session.
    pub(crate) address: Option<String>,
    pub(crate) port: Option<u16>,
    pub(crate) user: Option<String>,
    pub(crate) group: Option<GroupPath>,
    pub(crate) identity_file: Option<String>,
    pub(crate) baud: Option<u32>,
    pub(crate) tags: Vec<String>,
    /// Where the session was found: a file, a section or a line.
    pub(crate) origin: String,
    pub(crate) credential_dropped: bool,
    pub(crate) notes: Vec<String>,
}

impl ImportCandidate {
    pub(crate) fn new(
        name: impl Into<String>,
        protocol: ProtocolKind,
        origin: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into().trim().to_owned(),
            protocol,
            address: None,
            port: None,
            user: None,
            group: None,
            identity_file: None,
            baud: None,
            tags: Vec::new(),
            origin: origin.into(),
            credential_dropped: false,
            notes: Vec::new(),
        }
    }

    pub(crate) fn set_address(&mut self, address: Option<&str>) {
        self.address = non_empty(address);
    }

    pub(crate) fn set_user(&mut self, user: Option<&str>) {
        self.user = non_empty(user);
    }

    pub(crate) fn set_identity_file(&mut self, path: Option<&str>) {
        self.identity_file = non_empty(path);
    }

    /// Files the candidate under the given folder names, outermost first.
    ///
    /// A folder structure the group tree cannot hold (too deep, a name too long)
    /// leaves the candidate ungrouped with a note, rather than failing the file.
    pub(crate) fn set_group_segments(&mut self, segments: &[String]) {
        let segments: Vec<String> = segments
            .iter()
            .map(|segment| segment.trim().to_owned())
            .filter(|segment| !segment.is_empty())
            .collect();
        if segments.is_empty() {
            self.group = None;
            return;
        }
        match GroupPath::from_segments(segments.clone()) {
            Ok(path) => self.group = Some(path),
            Err(error) => {
                self.group = None;
                self.notes.push(format!(
                    "the folder {} cannot be a group ({error}); the session is imported ungrouped",
                    segments.join("/")
                ));
            }
        }
    }

    pub(crate) fn note(&mut self, note: impl Into<String>) {
        self.notes.push(note.into());
    }

    /// The name the saved record would have.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The protocol the session speaks.
    #[must_use]
    pub fn protocol(&self) -> ProtocolKind {
        self.protocol
    }

    /// The host to dial, or the device of a serial session.
    #[must_use]
    pub fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }

    /// The port the source named, if it named one.
    #[must_use]
    pub fn explicit_port(&self) -> Option<u16> {
        self.port
    }

    /// The port a connection would dial: the source's, else the protocol default.
    /// A serial session has none.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.port
            .or_else(|| self.protocol.default_port().map(|port| port.get()))
            .filter(|_| self.protocol != ProtocolKind::Serial)
    }

    /// The login user, when the source set one.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The group the session was filed under.
    #[must_use]
    pub fn group(&self) -> Option<&GroupPath> {
        self.group.as_ref()
    }

    /// The private key path, as the source spelled it (`~` stands for the home
    /// directory).
    #[must_use]
    pub fn identity_file(&self) -> Option<&str> {
        self.identity_file.as_deref()
    }

    /// Whether the key path names a file that does not exist on this machine.
    ///
    /// The only check in this type that reads the file system.
    #[must_use]
    pub fn identity_file_missing(&self) -> bool {
        self.identity_file
            .as_deref()
            .is_some_and(|path| !crate::resolve_path(path).is_file())
    }

    /// The line speed of a serial session, when the source set one.
    #[must_use]
    pub fn baud(&self) -> Option<u32> {
        self.baud
    }

    /// Tags the source gave the session (CSV only). Saved hosts have no tags, so
    /// these are shown and not written.
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Where in the source the session is.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Whether the source held a password or another secret for this session that
    /// was left out. The imported record will ask for its credential.
    #[must_use]
    pub fn credential_dropped(&self) -> bool {
        self.credential_dropped
    }

    /// What the reader could not carry over for this session, in its words.
    #[must_use]
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// Why the session cannot become a saved record, when it cannot.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        self.record().err()
    }

    /// Whether the session can be imported.
    #[must_use]
    pub fn is_importable(&self) -> bool {
        self.problem().is_none()
    }

    /// How the row is shown: ready, worth a look, or not importable.
    #[must_use]
    pub fn outcome(&self) -> ImportOutcome {
        if !self.is_importable() {
            ImportOutcome::Blocked
        } else if self.notes.is_empty() {
            ImportOutcome::Ready
        } else {
            ImportOutcome::NeedsReview
        }
    }

    /// The target as the list shows it.
    #[must_use]
    pub fn target(&self) -> String {
        let address = self.address.as_deref().unwrap_or("?");
        let endpoint = match self.port() {
            Some(port) => format!("{address}:{port}"),
            None => address.to_owned(),
        };
        match &self.user {
            Some(user) => format!("{user}@{endpoint}"),
            None => endpoint,
        }
    }

    /// The saved record this session becomes, with a fresh identifier.
    ///
    /// # Errors
    ///
    /// Returns the reason when a field the record needs is missing or unusable.
    pub fn record(&self) -> Result<ConnectionRecord, String> {
        let Some(address) = self.address.as_deref() else {
            return Err(match self.protocol {
                ProtocolKind::Serial => "the session names no serial device".to_owned(),
                _ => "the session names no host address".to_owned(),
            });
        };
        let port = self.port().map(u32::from);
        let record = match self.protocol {
            ProtocolKind::Ssh => {
                let Some(user) = self.user.as_deref() else {
                    return Err("the session names no user, and an SSH host needs one".to_owned());
                };
                let port = self.port().unwrap_or(shellune_core::DEFAULT_SSH_PORT);
                let mut host = HostConfig::new(&self.name, address, port, user)
                    .map_err(|error| error.to_string())?;
                host.set_identity_file(self.identity_file.as_deref());
                ConnectionRecord::Ssh(host)
            }
            ProtocolKind::Rdp => {
                let mut config = RdpConfig::new(&self.name, address, self.user.as_deref())
                    .map_err(|error| error.to_string())?;
                if let Some(port) = port {
                    config.set_port(port).map_err(|error| error.to_string())?;
                }
                ConnectionRecord::Rdp(config)
            }
            ProtocolKind::Vnc => {
                let mut config =
                    VncConfig::new(&self.name, address).map_err(|error| error.to_string())?;
                if let Some(port) = port {
                    config.set_port(port).map_err(|error| error.to_string())?;
                }
                config
                    .set_user(self.user.as_deref())
                    .map_err(|error| error.to_string())?;
                ConnectionRecord::Vnc(config)
            }
            ProtocolKind::Telnet => {
                let mut config =
                    TelnetConfig::new(&self.name, address).map_err(|error| error.to_string())?;
                if let Some(port) = port {
                    config.set_port(port).map_err(|error| error.to_string())?;
                }
                config
                    .set_user(self.user.as_deref())
                    .map_err(|error| error.to_string())?;
                ConnectionRecord::Telnet(config)
            }
            ProtocolKind::Serial => {
                let mut config =
                    SerialConfig::new(&self.name, address).map_err(|error| error.to_string())?;
                if let Some(baud) = self.baud {
                    config.set_baud(baud).map_err(|error| error.to_string())?;
                }
                ConnectionRecord::Serial(config)
            }
        };
        Ok(record.with_group_path(self.group.clone()))
    }
}

/// One session the source holds that will not be imported, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedSession {
    name: String,
    origin: String,
    reason: String,
}

impl SkippedSession {
    pub(crate) fn new(
        name: impl Into<String>,
        origin: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            origin: origin.into(),
            reason: reason.into(),
        }
    }

    /// The session's name in the source.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Where in the source it is.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Why it is not imported.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// What one source would contribute, before anything is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePreview {
    client: ImportClient,
    origin: String,
    candidates: Vec<ImportCandidate>,
    skipped: Vec<SkippedSession>,
    ignored: BTreeMap<String, usize>,
}

impl SourcePreview {
    pub(crate) fn new(client: ImportClient, origin: impl Into<String>) -> Self {
        Self {
            client,
            origin: origin.into(),
            candidates: Vec::new(),
            skipped: Vec::new(),
            ignored: BTreeMap::new(),
        }
    }

    pub(crate) fn push(&mut self, candidate: ImportCandidate) {
        self.candidates.push(candidate);
    }

    pub(crate) fn skip(&mut self, skipped: SkippedSession) {
        self.skipped.push(skipped);
    }

    /// Counts one session that set a field this import does not carry over.
    pub(crate) fn ignore(&mut self, field: impl Into<String>) {
        *self.ignored.entry(field.into()).or_insert(0) += 1;
    }

    pub(crate) fn absorb(&mut self, other: Self) {
        self.candidates.extend(other.candidates);
        self.skipped.extend(other.skipped);
        for (field, count) in other.ignored {
            *self.ignored.entry(field).or_insert(0) += count;
        }
    }

    /// Reads a file or directory exported by `client`.
    ///
    /// PuTTY takes a `.reg` file (see [`putty::from_registry`] for the live
    /// registry), Xshell and SecureCRT a file or a session directory, MobaXterm and
    /// CSV a file.
    ///
    /// # Errors
    ///
    /// Returns the source error of the first file that could not be read.
    pub fn read(client: ImportClient, path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = crate::resolve_path(&path.as_ref().to_string_lossy());
        match client {
            ImportClient::Putty => putty::from_reg_file(&path),
            ImportClient::Xshell => xshell::from_path(&path),
            ImportClient::MobaXterm => mobaxterm::from_file(&path),
            ImportClient::SecureCrt => securecrt::from_path(&path),
            ImportClient::Csv => csv::from_file(&path),
        }
    }

    /// The client the sessions came from.
    #[must_use]
    pub fn client(&self) -> ImportClient {
        self.client
    }

    /// The file, directory or registry key that was read.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Every session that could be read, in source order.
    #[must_use]
    pub fn candidates(&self) -> &[ImportCandidate] {
        &self.candidates
    }

    /// Sessions of a kind this build does not import, with the reason.
    #[must_use]
    pub fn skipped(&self) -> &[SkippedSession] {
        &self.skipped
    }

    /// Settings the source set and this import does not carry over, with how many
    /// sessions set each.
    #[must_use]
    pub fn ignored_fields(&self) -> &BTreeMap<String, usize> {
        &self.ignored
    }

    /// How many sessions could be imported.
    #[must_use]
    pub fn importable_count(&self) -> usize {
        self.candidates
            .iter()
            .filter(|candidate| candidate.is_importable())
            .count()
    }
}

/// Reads a file the way every reader does: whole, with the failure named.
pub(crate) fn read_file(client: ImportClient, path: &Path) -> Result<Vec<u8>, SourceError> {
    if path.is_dir() {
        return Err(SourceError::new(
            client,
            path.display().to_string(),
            None,
            "it is a directory, not a file",
        ));
    }
    std::fs::read(path).map_err(|error| {
        SourceError::new(client, path.display().to_string(), None, error.to_string())
    })
}

/// Decodes a file, turning an encoding failure into a source error.
pub(crate) fn decode(
    client: ImportClient,
    origin: &str,
    bytes: &[u8],
) -> Result<String, SourceError> {
    text::decode_text(bytes)
        .map_err(|error| SourceError::new(client, origin, Some(error.location), error.reason))
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Parses a port the source spelled as decimal text.
pub(crate) fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|port| *port != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ssh_candidate_without_a_user_is_shown_and_not_offered() {
        let mut candidate = ImportCandidate::new("box", ProtocolKind::Ssh, "test");
        candidate.set_address(Some("10.0.0.1"));
        assert_eq!(candidate.outcome(), ImportOutcome::Blocked);
        assert!(
            candidate
                .problem()
                .is_some_and(|reason| reason.contains("user"))
        );
        candidate.set_user(Some("root"));
        assert_eq!(candidate.outcome(), ImportOutcome::Ready);
        assert_eq!(candidate.target(), "root@10.0.0.1:22");
    }

    #[test]
    fn a_candidate_keeps_its_group_and_key_in_the_record() {
        let mut candidate = ImportCandidate::new("web", ProtocolKind::Ssh, "test");
        candidate.set_address(Some("web.example"));
        candidate.set_user(Some("deploy"));
        candidate.port = Some(2222);
        candidate.set_identity_file(Some("~/.ssh/id_ed25519"));
        candidate.set_group_segments(&["Prod".to_owned(), "Web".to_owned()]);
        let Ok(ConnectionRecord::Ssh(host)) = candidate.record() else {
            panic!("an SSH record is expected");
        };
        assert_eq!(host.port().get(), 2222);
        assert_eq!(host.identity_file(), Some("~/.ssh/id_ed25519"));
        assert_eq!(
            host.group_path().map(|path| path.to_string()),
            Some("Prod/Web".to_owned())
        );
    }

    #[test]
    fn a_folder_too_deep_for_the_tree_leaves_the_session_ungrouped_with_a_note() {
        let mut candidate = ImportCandidate::new("deep", ProtocolKind::Telnet, "test");
        candidate.set_address(Some("10.0.0.1"));
        let segments: Vec<String> = (0..20).map(|index| format!("f{index}")).collect();
        candidate.set_group_segments(&segments);
        assert!(candidate.group().is_none());
        assert_eq!(candidate.outcome(), ImportOutcome::NeedsReview);
    }

    #[test]
    fn a_serial_candidate_has_no_port() {
        let mut candidate = ImportCandidate::new("console", ProtocolKind::Serial, "test");
        candidate.set_address(Some("COM3"));
        candidate.baud = Some(115_200);
        assert_eq!(candidate.port(), None);
        let Ok(ConnectionRecord::Serial(config)) = candidate.record() else {
            panic!("a serial record is expected");
        };
        assert_eq!(config.baud(), 115_200);
        assert_eq!(config.device(), "COM3");
    }

    #[test]
    fn a_source_error_names_the_client_the_file_and_the_line() {
        let error = SourceError::new(
            ImportClient::Csv,
            "hosts.csv",
            Some(SourceLocation::Line(4)),
            "bad",
        );
        assert_eq!(error.to_string(), "CSV import from hosts.csv (line 4): bad");
    }
}
