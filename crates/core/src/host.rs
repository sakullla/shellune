//! Validated SSH host configuration (R3, R10).
//!
//! A [`HostConfig`] can only exist with a non-empty name, address and user plus a
//! port in `1..=65535`, whether it was built in code, edited later or read back from
//! storage. Saving a host never implies a connection was made.
//!
//! A host may name an ordered jump chain and a ProxyCommand. Both are configuration:
//! the chain is a list of saved host ids, and the command is text. Neither is
//! dialed or executed by this module. A password still has nowhere to live.

use std::collections::HashMap;

use crate::auth::AuthMethodKind;
use serde::{Deserialize, Serialize};

use crate::automation::{
    AutomationProblem, LoginStep, Trigger, check_login_script, check_triggers,
};
use crate::connection::{ConnectionDefaults, ConnectionPolicy, HostConnection};
use crate::group::{GroupBook, GroupDefaults, GroupPath};
use crate::ids::{CredentialId, HostId, KeyId};
use crate::proxy::ProxyConfig;
use crate::session::SessionCapabilities;
use crate::snippet::{MAX_SNIPPET_TAG_CHARS, MAX_SNIPPET_TAGS, SnippetProblem, normalize_tags};
use crate::task::TransferProtocol;
use crate::workspace::TabAccent;

/// Port used when the user does not specify one.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// Maximum number of tags one host can carry (shared with snippets and notes).
pub const MAX_HOST_TAGS: usize = MAX_SNIPPET_TAGS;

/// Maximum length of a single host tag, in characters (shared with snippets and notes).
pub const MAX_HOST_TAG_CHARS: usize = MAX_SNIPPET_TAG_CHARS;

/// Maximum length of a host's free-form notes, in characters (R1).
pub const MAX_HOST_NOTES_CHARS: usize = 4_000;

/// How much an SSH session may forward X11 to the local display (R11).
///
/// The three values are the ones OpenSSH names on its command line: `-X` is
/// [`Self::Restricted`], `-Y` is [`Self::Trusted`], and no flag is [`Self::Off`].
/// They are not three spellings of "on": the trusted mode lets the server reach the
/// local display without the X11 SECURITY extension restrictions, so a remote program
/// can read the keystrokes of other windows of that display. That is why the default
/// is off and why a trusted connection asks again every time.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum X11Forwarding {
    /// No forwarding. No request is sent and no remote `DISPLAY` is set.
    #[default]
    Off,
    /// Forwarding limited by the X11 SECURITY extension, like `ssh -X`.
    Restricted,
    /// Forwarding without those limits, like `ssh -Y`.
    Trusted,
}

impl X11Forwarding {
    /// Every mode, in the order a chooser shows them.
    pub const ALL: [Self; 3] = [Self::Off, Self::Restricted, Self::Trusted];

    /// Whether this mode asks the server for a channel at all.
    #[must_use]
    pub fn is_enabled(self) -> bool {
        self != Self::Off
    }

    /// Whether this mode needs the per-connection risk confirmation.
    ///
    /// Only the trusted mode does: it is the one that lifts the SECURITY extension
    /// limits on what the remote programs may do with the local display.
    #[must_use]
    pub fn needs_risk_confirmation(self) -> bool {
        self == Self::Trusted
    }
}

impl std::fmt::Display for X11Forwarding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Off => "off",
            Self::Restricted => "restricted",
            Self::Trusted => "trusted",
        })
    }
}

/// Transport-layer SSH security profile controlling preferred KEX, ciphers, MACs,
/// and host key algorithms (R2).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SshSecurityProfile {
    /// Modern security (default): prefers post-quantum hybrid KEX
    /// (`mlkem768x25519-sha256`) and modern AEAD ciphers while staying compatible
    /// with mainstream servers.
    #[default]
    Modern,
    /// Strict post-quantum: requires post-quantum hybrid KEX and modern AEAD ciphers,
    /// refusing downgrade to classical-only KEX or SHA-1 signatures.
    StrictPostQuantum,
    /// Legacy compatibility: appends classical DH/CBC/HMAC algorithms for older devices.
    LegacyCompat,
}

impl SshSecurityProfile {
    /// Every profile, in the order a selector presents them.
    pub const ALL: [Self; 3] = [Self::Modern, Self::StrictPostQuantum, Self::LegacyCompat];

    /// Stable wire/config identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Modern => "modern",
            Self::StrictPostQuantum => "strict_post_quantum",
            Self::LegacyCompat => "legacy_compat",
        }
    }

    /// Parses a wire/config identifier.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "modern" => Some(Self::Modern),
            "strict_post_quantum" => Some(Self::StrictPostQuantum),
            "legacy_compat" => Some(Self::LegacyCompat),
            _ => None,
        }
    }
}

impl std::fmt::Display for SshSecurityProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Default maximum automatic reconnect attempts.
pub const DEFAULT_AUTO_RECONNECT_MAX_ATTEMPTS: u8 = 5;
/// Maximum allowed automatic reconnect attempts.
pub const MAX_AUTO_RECONNECT_MAX_ATTEMPTS: u8 = 20;
/// Default initial backoff delay in seconds.
pub const DEFAULT_AUTO_RECONNECT_INITIAL_DELAY_SECS: u16 = 2;
/// Maximum allowed initial backoff delay in seconds.
pub const MAX_AUTO_RECONNECT_INITIAL_DELAY_SECS: u16 = 60;
/// Default maximum backoff delay in seconds.
pub const DEFAULT_AUTO_RECONNECT_MAX_DELAY_SECS: u16 = 30;
/// Maximum allowed cap for exponential backoff delay in seconds.
pub const MAX_AUTO_RECONNECT_MAX_DELAY_SECS: u16 = 300;

/// Optional exponential-backoff automatic reconnect policy for SSH sessions (R10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoReconnectConfig {
    /// Whether automatic reconnect is enabled. Defaults to `false`.
    pub enabled: bool,
    /// Maximum number of consecutive automatic retries (`1..=20`).
    pub max_attempts: u8,
    /// Initial backoff delay before the first retry, in seconds (`1..=60`).
    pub initial_delay_secs: u16,
    /// Cap on exponential backoff delay, in seconds (`initial_delay_secs..=300`).
    pub max_delay_secs: u16,
}

impl Default for AutoReconnectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: DEFAULT_AUTO_RECONNECT_MAX_ATTEMPTS,
            initial_delay_secs: DEFAULT_AUTO_RECONNECT_INITIAL_DELAY_SECS,
            max_delay_secs: DEFAULT_AUTO_RECONNECT_MAX_DELAY_SECS,
        }
    }
}

impl AutoReconnectConfig {
    /// Returns a copy with all numeric bounds clamped to valid ranges.
    #[must_use]
    pub fn normalized(self) -> Self {
        let max_attempts = self.max_attempts.clamp(1, MAX_AUTO_RECONNECT_MAX_ATTEMPTS);
        let initial_delay_secs = self
            .initial_delay_secs
            .clamp(1, MAX_AUTO_RECONNECT_INITIAL_DELAY_SECS);
        let max_delay_secs = self
            .max_delay_secs
            .clamp(initial_delay_secs, MAX_AUTO_RECONNECT_MAX_DELAY_SECS);
        Self {
            enabled: self.enabled,
            max_attempts,
            initial_delay_secs,
            max_delay_secs,
        }
    }

    /// Computes the backoff delay in seconds for 1-based `attempt`.
    #[must_use]
    pub fn delay_for_attempt(self, attempt: u8) -> u16 {
        let cfg = self.normalized();
        let shift = u32::from(attempt.saturating_sub(1)).min(15);
        let factor = 1_u32 << shift;
        let scaled = u32::from(cfg.initial_delay_secs).saturating_mul(factor);
        u16::try_from(scaled.min(u32::from(cfg.max_delay_secs))).unwrap_or(cfg.max_delay_secs)
    }

    /// Whether this configuration equals the documented default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A TCP port that is known to be usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Port(u16);

impl Port {
    /// The SSH default port.
    pub const DEFAULT: Self = Self(DEFAULT_SSH_PORT);

    /// Validates a user supplied port value.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::PortOutOfRange`] for `0` and for anything
    /// above `65535`.
    pub fn new(raw: u32) -> Result<Self, HostValidationError> {
        match u16::try_from(raw) {
            Ok(value) if value > 0 => Ok(Self(value)),
            _ => Err(HostValidationError::PortOutOfRange { value: raw }),
        }
    }

    /// Returns the numeric port.
    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }
}

impl Default for Port {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl std::fmt::Display for Port {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

/// Why a host configuration was rejected.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostValidationError {
    /// The display name is empty or only whitespace.
    #[error("host name cannot be empty")]
    EmptyName,
    /// The address is empty or only whitespace.
    #[error("host address cannot be empty")]
    EmptyAddress,
    /// The address contains whitespace and cannot be resolved.
    #[error("host address cannot contain whitespace")]
    AddressContainsWhitespace,
    /// The user name is empty or only whitespace.
    #[error("user name cannot be empty")]
    EmptyUser,
    /// The port falls outside `1..=65535`.
    #[error("port {value} is outside the valid range 1-65535")]
    PortOutOfRange {
        /// The rejected value, kept as an integer so the message is exact.
        value: u32,
    },
    /// A proxy and a ProxyCommand were both set (R5).
    ///
    /// Both decide how the first hop is reached, so a record with both would dial one
    /// and silently ignore the other. The host is refused instead.
    #[error("a host cannot use both a proxy and a ProxyCommand; remove one of them")]
    ProxyConflict,
    /// The login script or the trigger list is not usable (R3).
    #[error(transparent)]
    Automation(#[from] AutomationProblem),
    /// A host tag exceeds [`MAX_HOST_TAG_CHARS`] characters (R6).
    #[error("a tag is longer than {max} characters; shorten it and save again")]
    TagTooLong {
        /// Maximum tag length in characters.
        max: usize,
    },
    /// A host tag contains a control character (R6).
    #[error("a tag cannot contain control characters")]
    InvalidTag,
    /// More than [`MAX_HOST_TAGS`] tags were attached to one host (R6).
    #[error("a host can carry at most {max} tags")]
    TooManyTags {
        /// Maximum number of tags per host.
        max: usize,
    },
    /// The notes of a host are longer than [`MAX_HOST_NOTES_CHARS`] (R1).
    #[error("host notes are longer than {max} characters; shorten them and save again")]
    NotesTooLong {
        /// Maximum notes length in characters.
        max: usize,
    },
}

/// Trims, de-duplicates (case-insensitively), and validates host tags using
/// the shared 16-tag / 32-character / no-control-character rules (R6).
///
/// # Errors
///
/// Returns [`HostValidationError::TagTooLong`], [`HostValidationError::InvalidTag`],
/// or [`HostValidationError::TooManyTags`].
pub fn normalize_host_tags(
    tags: impl IntoIterator<Item = impl Into<String>>,
) -> Result<Vec<String>, HostValidationError> {
    normalize_tags(tags).map_err(|problem| match problem {
        SnippetProblem::TagTooLong { max } => HostValidationError::TagTooLong { max },
        SnippetProblem::InvalidTag => HostValidationError::InvalidTag,
        SnippetProblem::TooManyTags { max } => HostValidationError::TooManyTags { max },
        _ => HostValidationError::InvalidTag,
    })
}

/// Validates and normalizes connection tags for non-SSH protocols using the same
/// rules as [`normalize_host_tags`].
fn normalize_connection_tags(
    tags: impl IntoIterator<Item = impl Into<String>>,
) -> Result<Vec<String>, ConnectionValidationError> {
    normalize_host_tags(tags).map_err(|problem| match problem {
        HostValidationError::TagTooLong { max } => ConnectionValidationError::TagTooLong { max },
        HostValidationError::InvalidTag => ConnectionValidationError::InvalidTag,
        HostValidationError::TooManyTags { max } => ConnectionValidationError::TooManyTags { max },
        _ => ConnectionValidationError::InvalidTag,
    })
}

/// A stored terminal encoding choice (R2), kept small inside every host record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HostCharsetChoice {
    #[serde(rename = "gb18030")]
    Gb18030,
    #[serde(rename = "gbk")]
    Gbk,
    #[serde(rename = "big5")]
    Big5,
    #[serde(rename = "shift_jis")]
    ShiftJis,
    #[serde(rename = "latin1")]
    Latin1,
}

/// A stored Backspace mapping choice (R2); DEL is the absent default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HostBackspaceChoice {
    #[serde(rename = "bs")]
    Bs,
}

/// A stored Delete mapping choice (R2); `ESC [ 3 ~` is the absent default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HostDeleteChoice {
    #[serde(rename = "del")]
    Del,
    #[serde(rename = "bs")]
    Bs,
}

/// A stored Enter mapping choice (R2); CR is the absent default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HostEnterChoice {
    #[serde(rename = "crlf")]
    CrLf,
}

/// A saved SSH host.
///
/// Fields are private so every mutation goes through a validating constructor or
/// setter; [`serde::Deserialize`] re-uses the same checks via `try_from`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "HostConfigWire")]
pub struct HostConfig {
    id: HostId,
    name: String,
    address: String,
    port: Port,
    user: String,
    group: Option<String>,
    /// The hierarchy path of the group this host is in (R18), when the user chose one.
    ///
    /// A record carries at most one of this and [`Self::group`]: `group` is the single
    /// label an earlier build wrote, `group_path` is the hierarchy this build assigns.
    /// Keeping them apart is what lets the label stay byte-identical on disk and read as
    /// a path of one segment even when the label itself contains the separator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_path: Option<GroupPath>,
    /// The *path* of a private key file, never its contents.
    ///
    /// An imported SSH configuration sets `IdentityFile`; keeping the path lets a
    /// later connection use the key the user already chose, while the record still
    /// has nowhere to store key material or a passphrase. A host without one omits
    /// the field entirely, so a record saved by a build that had no such field
    /// stays byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_file: Option<String>,
    /// How the next connection signs in, when the user chose it in the host form.
    ///
    /// A kind, never a secret. Absent for a host saved before the choice existed, which
    /// keeps asking at connect time as it always did.
    #[serde(skip_serializing_if = "Option::is_none")]
    auth: Option<AuthMethodKind>,
    /// The managed key this host signs in with, when the chosen method is the
    /// application key.
    ///
    /// A stable identifier and nothing else: the key's public metadata lives in
    /// the vault catalog and its body never leaves the encrypted vault, so a host
    /// record has no key material to leak. Absent on records written before the
    /// vault existed, which keeps an older file byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed_key_id: Option<KeyId>,
    /// The shared credential this host signs in with, when its method reads one.
    ///
    /// Like a jump, this is a reference and not a copy: every host that names the
    /// same credential shares one record, so editing the credential reaches all of
    /// them at once. Absent on records written before the vault existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<CredentialId>,
    /// Whether the password or key passphrase of this host is kept in the system
    /// credential store.
    ///
    /// Only the fact is recorded here; the secret itself never enters this record or
    /// its file. Knowing it without asking the credential store means a host that has
    /// nothing saved never makes the system store prompt.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    remember_secret: bool,
    /// A command typed into the remote shell once each connection is live.
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_command: Option<String>,
    /// Ordered jump hosts visited before this one.
    ///
    /// Each entry is the id of a saved host, not a copy of that host and not a
    /// secret. Absent on records written before jump chains existed, which is a
    /// direct connection. The list is not dialed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    jumps: Vec<HostId>,
    /// ProxyCommand text for this host.
    ///
    /// The text is what a later, confirmed connection would run. Persisting or
    /// restoring the host does not run it, and the field is not a place to put a
    /// password: there is still no secret field beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy_command: Option<String>,
    /// Which file-copy protocol this host's transfers use by default (R10).
    ///
    /// Absent means the SFTP default a record written before the choice existed meant,
    /// so an older file stays byte-identical. The choice is a preference, not a
    /// fallback: a transfer started over SCP reports an SCP failure and never silently
    /// becomes an SFTP one, and the reverse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_protocol: Option<TransferProtocol>,
    /// How an SSH session to this host may forward X11, when the user chose (R11).
    ///
    /// Absent means [`X11Forwarding::Off`], which is also what a record written before
    /// the choice existed means, so an older file stays byte-identical and no session
    /// starts asking a server for a display channel without the user saying so. A
    /// single connection may choose another mode from this host's default; that choice
    /// belongs to the attempt and does not change this record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x11: Option<X11Forwarding>,
    /// Whether a session to this host forwards the local SSH agent (R1).
    ///
    /// Off by default so a server never gains access to local agent keys unless
    /// explicitly enabled for that host. Omitted when false so older records stay
    /// byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    forward_agent: bool,
    /// What this host chose for its own connection behaviour (R20).
    ///
    /// Absent means every field inherits the global default, which is also what a
    /// record written before the choice existed means, so an older file stays
    /// byte-identical. The record is kept as one value because the three fields are
    /// read from and written to the same form: a host answers "inherit", "keepalive
    /// off" or "these numbers" as one decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<HostConnection>,
    /// Per-host SSH transport security profile override (R2).
    ///
    /// Absent means the host inherits the global security profile preference, keeping
    /// older host records byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    security_profile: Option<SshSecurityProfile>,
    /// Per-host automatic reconnect override (R10).
    ///
    /// Absent means the host inherits the global automatic reconnect preference,
    /// keeping older host records byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_reconnect: Option<AutoReconnectConfig>,
    /// The proxy the first hop of a connection to this host is dialled through (R5).
    ///
    /// Never set together with [`Self::proxy_command`]. Absent on every record that
    /// does not use one, so a file without proxies stays byte-identical; a record that
    /// names one makes the host file a format 2 document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<ProxyConfig>,
    /// Text to wait for and answers to send once the session is live (R3).
    ///
    /// A secret answer names a vault credential; the record never holds a password.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    login_script: Vec<LoginStep>,
    /// Output patterns watched in sessions to this host only (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    triggers: Vec<Trigger>,
    /// Whether an SSH session to this host types the shell integration bootstrap
    /// once the remote shell is ready (R1).
    ///
    /// Off by default because it types a command into the remote shell; omitted
    /// when false so older host records stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shell_integration: bool,
    /// Free-form tags for multi-tag filtering on the Hosts page (R6).
    ///
    /// Absent when empty so older records stay byte-identical; a record that
    /// carries tags makes the host book a format 3 document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Optional free-form multi-line notes, shown on hover (R1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    /// Optional accent colour chosen for the host in the lists and tabs (R1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<TabAccent>,
    /// Optional terminal character encoding for sessions to this host (R2).
    ///
    /// Absent means UTF-8, which is what files written before the choice keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    charset: Option<HostCharsetChoice>,
    /// Which byte Backspace sends: absent means DEL (`0x7f`) (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backspace_mode: Option<HostBackspaceChoice>,
    /// Which byte Delete sends: absent means the usual `ESC [ 3 ~` (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete_mode: Option<HostDeleteChoice>,
    /// Which line break Enter sends: absent means CR (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enter_mode: Option<HostEnterChoice>,
    /// Optional remote directory the SFTP file view starts in for this host (R4).
    ///
    /// Tried when this host has no last remembered remote directory yet; once a folder
    /// has been browsed for the host, the remembered folder wins on later opens and
    /// reconnects. Absent (or when no remembered folder exists) means the login
    /// directory. Kept with the host record so it follows backups and sync; older files
    /// stay byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sftp_remote_dir: Option<String>,
    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    ///
    /// Off by default and omitted when false so records written before the choice
    /// existed stay byte-identical; enabling it makes the host file a format 3
    /// document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_mcp: bool,
}

/// The stored shape of a host.
///
/// Unknown fields are rejected rather than ignored: a file that carries a
/// password, a passphrase or any other field this build does not write is not a
/// host record this build wrote, and loading it would silently accept a credential
/// into a model that promises to hold none.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostConfigWire {
    id: HostId,
    name: String,
    address: String,
    port: Port,
    user: String,
    group: Option<String>,
    /// Absent in files written before groups could nest.
    #[serde(default)]
    group_path: Option<GroupPath>,
    /// Absent in files written before an imported key path was stored.
    #[serde(default)]
    identity_file: Option<String>,
    /// Absent in files written before the sign-in choice was stored.
    #[serde(default)]
    auth: Option<AuthMethodKind>,
    /// Absent in files written before the vault existed.
    #[serde(default)]
    managed_key_id: Option<KeyId>,
    /// Absent in files written before the vault existed.
    #[serde(default)]
    credential_id: Option<CredentialId>,
    #[serde(default)]
    remember_secret: bool,
    #[serde(default)]
    startup_command: Option<String>,
    /// Absent in files written before jump chains existed.
    #[serde(default)]
    jumps: Vec<HostId>,
    /// Absent in files written before ProxyCommand was stored.
    #[serde(default)]
    proxy_command: Option<String>,
    /// Absent in files written before the default copy protocol was stored.
    #[serde(default)]
    transfer_protocol: Option<TransferProtocol>,
    /// Absent in files written before an X11 mode was stored.
    #[serde(default)]
    x11: Option<X11Forwarding>,
    /// Absent in files written before SSH agent forwarding was stored.
    #[serde(default)]
    forward_agent: bool,
    /// Absent in files written before connection overrides were stored.
    #[serde(default)]
    connection: Option<HostConnection>,
    /// Absent in files written before per-host SSH security profiles were stored.
    #[serde(default)]
    security_profile: Option<SshSecurityProfile>,
    /// Absent in files written before per-host auto-reconnect overrides were stored.
    #[serde(default)]
    auto_reconnect: Option<AutoReconnectConfig>,
    /// Absent in format 1 files.
    #[serde(default)]
    proxy: Option<ProxyConfig>,
    /// Absent in format 1 files.
    #[serde(default)]
    login_script: Vec<LoginStep>,
    /// Absent in format 1 files.
    #[serde(default)]
    triggers: Vec<Trigger>,
    /// Absent in files written before remote shell integration was stored.
    #[serde(default)]
    shell_integration: bool,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    tags: Vec<String>,
    /// Absent in files written before host notes existed.
    #[serde(default)]
    notes: Option<String>,
    /// Absent in files written before host colours existed.
    #[serde(default)]
    color: Option<TabAccent>,
    /// Absent in files written before a host could choose an encoding.
    #[serde(default)]
    charset: Option<String>,
    /// Absent in files written before a host could remap Backspace.
    #[serde(default)]
    backspace_mode: Option<String>,
    /// Absent in files written before a host could remap Delete.
    #[serde(default)]
    delete_mode: Option<String>,
    /// Absent in files written before a host could remap Enter.
    #[serde(default)]
    enter_mode: Option<String>,
    /// Absent in files written before a host could name an SFTP start folder.
    #[serde(default)]
    sftp_remote_dir: Option<String>,
    /// Absent in files written before host-level MCP authorization existed.
    #[serde(default)]
    allow_mcp: bool,
}

impl TryFrom<HostConfigWire> for HostConfig {
    type Error = HostValidationError;

    fn try_from(wire: HostConfigWire) -> Result<Self, Self::Error> {
        let name = validate_name(wire.name)?;
        let address = validate_address(wire.address)?;
        // One place, never two: a stored hierarchy wins, and the label is the
        // one-segment path an earlier build wrote. Reading does not guess a
        // hierarchy out of a label that contains the separator.
        let (group, group_path) = match wire.group_path {
            Some(path) => (None, Some(path)),
            None => (
                wire.group
                    .map(|group| group.trim().to_owned())
                    .filter(|group| !group.is_empty()),
                None,
            ),
        };
        // A host inside a group may leave its own user blank so it inherits the
        // group's default user (R5); an ungrouped host still requires a user.
        let user = if wire.user.trim().is_empty() && (group_path.is_some() || group.is_some()) {
            String::new()
        } else {
            validate_user(wire.user)?
        };
        // The port deserializes as a bare integer, so the range check has to be
        // repeated here; otherwise a stored `port: 0` would become a connectable host.
        let port = Port::new(u32::from(wire.port.get()))?;
        let proxy_command = normalize_proxy_command(wire.proxy_command);
        if wire.proxy.is_some() && proxy_command.is_some() {
            return Err(HostValidationError::ProxyConflict);
        }
        check_login_script(&wire.login_script)?;
        check_triggers(&wire.triggers)?;
        let tags = normalize_host_tags(wire.tags)?;
        let notes = normalize_notes(wire.notes)?;
        Ok(Self {
            id: wire.id,
            name,
            address,
            port,
            user,
            group_path,
            group,
            identity_file: normalize_identity_file(wire.identity_file),
            auth: wire.auth,
            managed_key_id: wire.managed_key_id,
            credential_id: wire.credential_id,
            remember_secret: wire.remember_secret,
            startup_command: normalize_command(wire.startup_command),
            jumps: wire.jumps,
            proxy_command,
            transfer_protocol: wire
                .transfer_protocol
                .filter(|protocol| *protocol != TransferProtocol::Sftp),
            // The off default is stored as no choice at all, so a record that never
            // asked for X11 keeps the shape an older build wrote.
            x11: wire.x11.filter(|mode| *mode != X11Forwarding::Off),
            forward_agent: wire.forward_agent,
            // A record that states nothing is inheritance, and inheritance is stored
            // as no field at all, so an untouched host keeps the shape it had.
            connection: wire.connection.filter(|connection| !connection.is_empty()),
            security_profile: wire.security_profile,
            auto_reconnect: wire.auto_reconnect.map(AutoReconnectConfig::normalized),
            proxy: wire.proxy,
            login_script: wire.login_script,
            triggers: wire.triggers,
            shell_integration: wire.shell_integration,
            tags,
            notes,
            color: wire.color,
            charset: normalize_host_charset(wire.charset),
            backspace_mode: normalize_backspace_mode(wire.backspace_mode),
            delete_mode: normalize_delete_mode(wire.delete_mode),
            enter_mode: normalize_enter_mode(wire.enter_mode),
            sftp_remote_dir: normalize_sftp_remote_dir(wire.sftp_remote_dir),
            allow_mcp: wire.allow_mcp,
        })
    }
}

fn normalize_host_charset(value: Option<String>) -> Option<HostCharsetChoice> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "gb18030" => Some(HostCharsetChoice::Gb18030),
        "gbk" => Some(HostCharsetChoice::Gbk),
        "big5" => Some(HostCharsetChoice::Big5),
        "shift_jis" | "shiftjis" | "sjis" => Some(HostCharsetChoice::ShiftJis),
        "latin1" | "latin-1" | "iso-8859-1" => Some(HostCharsetChoice::Latin1),
        _ => None,
    }
}

fn normalize_backspace_mode(value: Option<String>) -> Option<HostBackspaceChoice> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "bs" => Some(HostBackspaceChoice::Bs),
        _ => None,
    }
}

fn normalize_delete_mode(value: Option<String>) -> Option<HostDeleteChoice> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "del" => Some(HostDeleteChoice::Del),
        "bs" => Some(HostDeleteChoice::Bs),
        _ => None,
    }
}

fn normalize_enter_mode(value: Option<String>) -> Option<HostEnterChoice> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "crlf" => Some(HostEnterChoice::CrLf),
        _ => None,
    }
}

fn normalize_sftp_remote_dir(value: Option<String>) -> Option<String> {
    let dir = value?.trim().to_owned();
    if dir.is_empty() || dir.chars().any(char::is_control) {
        None
    } else {
        Some(dir)
    }
}

fn validate_name(name: String) -> Result<String, HostValidationError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(HostValidationError::EmptyName);
    }
    Ok(trimmed.to_owned())
}

fn validate_address(address: String) -> Result<String, HostValidationError> {
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return Err(HostValidationError::EmptyAddress);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(HostValidationError::AddressContainsWhitespace);
    }
    Ok(trimmed.to_owned())
}

fn validate_user(user: String) -> Result<String, HostValidationError> {
    let trimmed = user.trim();
    if trimmed.is_empty() {
        return Err(HostValidationError::EmptyUser);
    }
    Ok(trimmed.to_owned())
}

impl HostConfig {
    /// Creates a host configuration.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError`] when a required field is empty, the address
    /// contains whitespace, or the port is invalid.
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
        port: u16,
        user: impl Into<String>,
    ) -> Result<Self, HostValidationError> {
        Ok(Self {
            id: HostId::new(),
            name: validate_name(name.into())?,
            address: validate_address(address.into())?,
            port: Port::new(u32::from(port))?,
            user: validate_user(user.into())?,
            group: None,
            group_path: None,
            identity_file: None,
            auth: None,
            managed_key_id: None,
            credential_id: None,
            remember_secret: false,
            startup_command: None,
            jumps: Vec::new(),
            proxy_command: None,
            transfer_protocol: None,
            x11: None,
            forward_agent: false,
            connection: None,
            security_profile: None,
            auto_reconnect: None,
            proxy: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
            shell_integration: false,
            tags: Vec::new(),
            notes: None,
            color: None,
            charset: None,
            backspace_mode: None,
            delete_mode: None,
            enter_mode: None,
            sftp_remote_dir: None,
            allow_mcp: false,
        })
    }

    /// Creates a host configuration placed inside `group_path`, allowing `user` to be
    /// omitted so the host inherits its login user from the group hierarchy (R5).
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError`] when name, address, or port is invalid.
    pub fn new_in_group(
        name: impl Into<String>,
        address: impl Into<String>,
        port: u16,
        user: Option<impl Into<String>>,
        group_path: GroupPath,
    ) -> Result<Self, HostValidationError> {
        let user = match user.map(Into::into) {
            Some(raw) if !raw.trim().is_empty() => validate_user(raw)?,
            _ => String::new(),
        };
        Ok(Self {
            id: HostId::new(),
            name: validate_name(name.into())?,
            address: validate_address(address.into())?,
            port: Port::new(u32::from(port))?,
            user,
            group: None,
            group_path: Some(group_path),
            identity_file: None,
            auth: None,
            managed_key_id: None,
            credential_id: None,
            remember_secret: false,
            startup_command: None,
            jumps: Vec::new(),
            proxy_command: None,
            transfer_protocol: None,
            x11: None,
            forward_agent: false,
            connection: None,
            security_profile: None,
            auto_reconnect: None,
            proxy: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
            shell_integration: false,
            tags: Vec::new(),
            notes: None,
            color: None,
            charset: None,
            backspace_mode: None,
            delete_mode: None,
            enter_mode: None,
            sftp_remote_dir: None,
            allow_mcp: false,
        })
    }

    /// Whether this host defines its own login user rather than inheriting one from
    /// its group (R5).
    #[must_use]
    pub fn has_explicit_user(&self) -> bool {
        !self.user.trim().is_empty()
    }

    /// The explicit login user on this host, or `None` when it inherits from its group.
    #[must_use]
    pub fn explicit_user(&self) -> Option<&str> {
        self.has_explicit_user().then_some(self.user.as_str())
    }

    /// Stable identifier used by sessions and storage.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.id
    }

    /// User visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host name or IP address.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// TCP port.
    #[must_use]
    pub fn port(&self) -> Port {
        self.port
    }

    /// Login user.
    #[must_use]
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The single grouping label an earlier build wrote, when the record has one.
    ///
    /// A host in a hierarchy returns `None` here and its path from
    /// [`Self::group_path`]; use [`Self::group_text`] where one string is needed.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The group this host is in, as a path, when it is grouped at all.
    ///
    /// A record written before groups could nest answers with its label as a path of
    /// one segment, which is what that label meant. A label that has no path form (it
    /// carries a control character) answers `None` and stays visible as a label.
    #[must_use]
    pub fn group_path(&self) -> Option<GroupPath> {
        match (&self.group_path, &self.group) {
            (Some(path), _) => Some(path.clone()),
            (None, Some(label)) => GroupPath::from_label(label).ok(),
            (None, None) => None,
        }
    }

    /// The legacy label this host still carries although it has no path form.
    ///
    /// A label with a control character or one longer than a group name is not a
    /// group this build can draw, so [`Self::group_path`] answers `None` for it. It
    /// stays a label on purpose — rewriting it would lose what the user saved — which
    /// is why the host book lists these records instead of counting them as
    /// ungrouped and saying nothing.
    #[must_use]
    pub fn group_label_without_path(&self) -> Option<&str> {
        match (&self.group_path, &self.group) {
            (None, Some(label)) if GroupPath::from_label(label).is_err() => Some(label.as_str()),
            _ => None,
        }
    }

    /// The group as one string, for search and the flat label view.
    ///
    /// A hierarchy is written in its canonical form, so searching `Prod/Web` finds the
    /// hosts inside it.
    #[must_use]
    pub fn group_text(&self) -> Option<String> {
        match (&self.group_path, &self.group) {
            (Some(path), _) => Some(path.to_canonical()),
            (None, Some(label)) => Some(label.clone()),
            (None, None) => None,
        }
    }

    /// The private key file the next connection should offer, when one was
    /// recorded (an imported `IdentityFile`).
    ///
    /// Only the path is kept: the key material and any passphrase stay out of the
    /// record, of the document and of the logs.
    #[must_use]
    pub fn identity_file(&self) -> Option<&str> {
        self.identity_file.as_deref()
    }

    /// How the next connection signs in, when the user chose it.
    #[must_use]
    pub fn auth(&self) -> Option<AuthMethodKind> {
        self.auth
    }

    /// The managed key this host signs in with, when its method is the
    /// application key.
    ///
    /// A reference into the vault catalog; resolving it against the records this
    /// device holds is the caller's job, which is what keeps a deleted key a
    /// reportable dangling reference instead of a silent sign-in failure.
    #[must_use]
    pub fn managed_key_id(&self) -> Option<KeyId> {
        self.managed_key_id
    }

    /// The shared credential this host signs in with, when its method reads one.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential_id
    }

    /// Whether this host's password or passphrase is kept in the system credential
    /// store.
    #[must_use]
    pub fn remembers_secret(&self) -> bool {
        self.remember_secret
    }

    /// The command typed into the remote shell once a connection is live.
    #[must_use]
    pub fn startup_command(&self) -> Option<&str> {
        self.startup_command.as_deref()
    }

    /// Jump hosts visited before this one, in order.
    ///
    /// Empty means a direct connection. The ids are references; a missing or
    /// cyclic reference is reported by [`jump_faults`] and is not dialed here.
    #[must_use]
    pub fn jumps(&self) -> &[HostId] {
        &self.jumps
    }

    /// ProxyCommand text, when the user configured one.
    ///
    /// This is the command that would need an explicit confirmation before it
    /// could run. Reading the host does not run it.
    #[must_use]
    pub fn proxy_command(&self) -> Option<&str> {
        self.proxy_command.as_deref()
    }

    /// The file-copy protocol this host's transfers start with (R10).
    ///
    /// SFTP unless the user chose otherwise, so a host saved before the choice existed
    /// answers the same thing it always did. A single transfer may still choose the
    /// other protocol, which is a choice for that task and not a change to this host.
    #[must_use]
    pub fn transfer_protocol(&self) -> TransferProtocol {
        self.transfer_protocol.unwrap_or_default()
    }

    /// How a session to this host forwards X11 unless the connection form says
    /// otherwise (R11).
    ///
    /// [`X11Forwarding::Off`] unless the user chose a mode, so a host saved before the
    /// choice existed never asks a server for a display channel. The value is a
    /// default for new connections; it does not change a session that is already live.
    #[must_use]
    pub fn x11(&self) -> X11Forwarding {
        self.x11.unwrap_or_default()
    }

    /// Whether new sessions to this host forward the local SSH agent (R1).
    ///
    /// Off unless the user explicitly enabled it on this host, so older host
    /// records never forward the local SSH agent implicitly.
    #[must_use]
    pub fn forward_agent(&self) -> bool {
        self.forward_agent
    }

    /// Whether SSH sessions to this host inject the shell integration bootstrap (R1).
    ///
    /// Off unless the user enabled it on this host.
    #[must_use]
    pub fn shell_integration(&self) -> bool {
        self.shell_integration
    }

    /// What this host chose for its own keepalive and connect timeout (R20).
    ///
    /// `None` means the host states nothing and every value inherits the global
    /// default. A value states at least one field: an interval of `0` is keepalive
    /// switched off for this host, and an absent field inside the record is that one
    /// field inheriting.
    #[must_use]
    pub fn connection(&self) -> Option<HostConnection> {
        self.connection
    }

    /// The policy this host is dialled with, given the global defaults (R20).
    ///
    /// This is the only place the two are combined, so a direct session and a jump
    /// chain cannot resolve the same host differently.
    #[must_use]
    pub fn connection_policy(&self, defaults: ConnectionDefaults) -> ConnectionPolicy {
        defaults.policy_for(self.connection)
    }

    /// Per-host SSH transport security profile override, or `None` to inherit global.
    #[must_use]
    pub fn security_profile(&self) -> Option<SshSecurityProfile> {
        self.security_profile
    }

    /// Effective SSH transport security profile combining host override with `global`.
    #[must_use]
    pub fn effective_security_profile(&self, global: SshSecurityProfile) -> SshSecurityProfile {
        self.security_profile.unwrap_or(global)
    }

    /// Per-host automatic reconnect override, or `None` to inherit global.
    #[must_use]
    pub fn auto_reconnect(&self) -> Option<AutoReconnectConfig> {
        self.auto_reconnect
    }

    /// Effective automatic reconnect configuration combining host override with `global`.
    #[must_use]
    pub fn effective_auto_reconnect(&self, global: AutoReconnectConfig) -> AutoReconnectConfig {
        self.auto_reconnect.unwrap_or(global).normalized()
    }

    /// `user@address:port`, or `address:port` when the login user is inherited from
    /// a group, the form used in confirmation prompts and lists.
    #[must_use]
    pub fn target(&self) -> String {
        if self.user.is_empty() {
            format!("{}:{}", self.address, self.port)
        } else {
            format!("{}@{}:{}", self.user, self.address, self.port)
        }
    }

    /// Renames the host.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::EmptyName`] when the name is blank.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), HostValidationError> {
        self.name = validate_name(name.into())?;
        Ok(())
    }

    /// Changes the address used by the next connection attempt.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError`] for a blank or whitespace containing address.
    pub fn set_address(&mut self, address: impl Into<String>) -> Result<(), HostValidationError> {
        self.address = validate_address(address.into())?;
        Ok(())
    }

    /// Changes the port used by the next connection attempt.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::PortOutOfRange`] for `0` or values above `65535`.
    pub fn set_port(&mut self, port: u32) -> Result<(), HostValidationError> {
        self.port = Port::new(port)?;
        Ok(())
    }

    /// Changes the login user.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::EmptyUser`] when the user is blank.
    pub fn set_user(&mut self, user: impl Into<String>) -> Result<(), HostValidationError> {
        self.user = validate_user(user.into())?;
        Ok(())
    }

    /// Sets an explicit login user, or clears it to inherit from the host's group (R5).
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::EmptyUser`] when clearing the user on a host
    /// that does not belong to any group.
    pub fn set_user_override(
        &mut self,
        user: Option<impl Into<String>>,
    ) -> Result<(), HostValidationError> {
        match user.map(Into::into) {
            Some(raw) if !raw.trim().is_empty() => {
                self.user = validate_user(raw)?;
                Ok(())
            }
            _ => {
                if self.group_path.is_some() || self.group.is_some() {
                    self.user.clear();
                    Ok(())
                } else {
                    Err(HostValidationError::EmptyUser)
                }
            }
        }
    }

    /// Assigns or clears the single grouping label.
    ///
    /// A label that is actually set replaces any hierarchy this host was in: a host
    /// belongs to one place, and two fields that could disagree would make the group
    /// counts wrong. A blank label leaves the hierarchy alone, because a blank is what
    /// an editor submits for a host whose grouping this field cannot express - a nested
    /// group, which has a path and no label. Reading that blank as "leave every group"
    /// would ungroup such a host on every save of any other field of it. Moving a host
    /// out of every group is the job of [`Self::set_group_path`] with `None`, which
    /// clears the label as well.
    pub fn set_group(&mut self, group: Option<impl Into<String>>) {
        let group = group
            .map(Into::into)
            .map(|group: String| group.trim().to_owned())
            .filter(|group| !group.is_empty());
        // Only an actual label replaces the hierarchy; a blank one leaves the path
        // untouched, so editing an unrelated field cannot silently ungroup the host.
        if group.is_some() {
            self.group_path = None;
        }
        self.group = group;
    }

    /// Moves this host into a group path, or out of every group.
    ///
    /// The path was validated when it was built, so this cannot fail. The label is
    /// always cleared, including when the destination is `None`: a host moved out of
    /// its group has to leave it for real, and keeping the old label would leave it
    /// filed under the group the user just removed it from.
    pub fn set_group_path(&mut self, path: Option<GroupPath>) {
        self.group = None;
        self.group_path = path;
    }

    /// Assigns or clears the private key path.
    ///
    /// A blank path clears the field, so an editor that submits an empty text box
    /// removes the reference instead of storing nothing that looks like a key.
    pub fn set_identity_file(&mut self, path: Option<impl Into<String>>) {
        self.identity_file = normalize_identity_file(path.map(Into::into));
    }

    /// Chooses how the next connection signs in, or leaves it to be asked.
    pub fn set_auth(&mut self, auth: Option<AuthMethodKind>) {
        self.auth = auth;
        // A method that reads no secret has nothing to remember.
        if !auth.is_some_and(AuthMethodKind::supports_remembered_secret) {
            self.remember_secret = false;
        }
        // A vault reference only means something to the method that reads it: an
        // application key with no method to use it, or a shared credential with no
        // method that reads one, would be a secret reference nothing can honor, so
        // switching the method drops what the new method cannot use.
        if !auth.is_some_and(AuthMethodKind::supports_managed_key) {
            self.managed_key_id = None;
        }
        if !auth.is_some_and(|kind| kind.needs_password()) {
            self.credential_id = None;
        }
    }

    /// Assigns or clears the managed key this host signs in with.
    ///
    /// Only the identifier is kept; the key body is the vault's to guard.
    pub fn set_managed_key_id(&mut self, id: Option<KeyId>) {
        self.managed_key_id = id;
    }

    /// Assigns or clears the shared credential this host signs in with.
    ///
    /// Only the identifier is kept, which is what makes the credential shared:
    /// every host naming the same id sees the one record.
    pub fn set_credential_id(&mut self, id: Option<CredentialId>) {
        self.credential_id = id;
    }

    /// Records whether the secret of this host is in the system credential store.
    ///
    /// Only a method that reads a secret can remember one.
    pub fn set_remember_secret(&mut self, remember: bool) {
        self.remember_secret = remember
            && self
                .auth
                .is_some_and(AuthMethodKind::supports_remembered_secret);
    }

    /// Sets or clears the command run after connecting. A blank command clears it.
    pub fn set_startup_command(&mut self, command: Option<impl Into<String>>) {
        self.startup_command = normalize_command(command.map(Into::into));
    }

    /// Replaces the jump chain. Order is kept, including entries that do not
    /// resolve yet, so an edit can be saved and repaired instead of discarded.
    pub fn set_jumps(&mut self, jumps: impl IntoIterator<Item = HostId>) {
        self.jumps = jumps.into_iter().collect();
    }

    /// Sets or clears the ProxyCommand. A blank command clears it and nothing is run.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::ProxyConflict`] when a non-blank command is set
    /// while the host has a proxy (R5); the host is left as it was.
    pub fn set_proxy_command(
        &mut self,
        command: Option<impl Into<String>>,
    ) -> Result<(), HostValidationError> {
        let command = normalize_proxy_command(command.map(Into::into));
        if command.is_some() && self.proxy.is_some() {
            return Err(HostValidationError::ProxyConflict);
        }
        self.proxy_command = command;
        Ok(())
    }

    /// The proxy the first hop is dialled through, when one is set (R5).
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Sets or clears the proxy.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::ProxyConflict`] when a proxy is set while the host
    /// has a ProxyCommand; the host is left as it was.
    pub fn set_proxy(&mut self, proxy: Option<ProxyConfig>) -> Result<(), HostValidationError> {
        if proxy.is_some() && self.proxy_command.is_some() {
            return Err(HostValidationError::ProxyConflict);
        }
        self.proxy = proxy;
        Ok(())
    }

    /// The login script run once a session to this host is live (R3).
    #[must_use]
    pub fn login_script(&self) -> &[LoginStep] {
        &self.login_script
    }

    /// Replaces the login script.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for a script that is too long; nothing changes.
    pub fn set_login_script(&mut self, steps: Vec<LoginStep>) -> Result<(), AutomationProblem> {
        check_login_script(&steps)?;
        self.login_script = steps;
        Ok(())
    }

    /// The triggers watched in sessions to this host only (R3).
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// Replaces this host's own triggers.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for too many triggers or a repeated id.
    pub fn set_triggers(&mut self, triggers: Vec<Trigger>) -> Result<(), AutomationProblem> {
        check_triggers(&triggers)?;
        self.triggers = triggers;
        Ok(())
    }

    /// Every vault credential this host reads, in sign-in order: its own credential,
    /// the proxy's and the login script's.
    ///
    /// The list is what a connection checks against a locked vault and what a
    /// credential deletion checks for users.
    #[must_use]
    pub fn vault_credentials(&self) -> Vec<CredentialId> {
        let mut ids: Vec<CredentialId> = Vec::new();
        let extra = self
            .proxy
            .as_ref()
            .and_then(ProxyConfig::credential_id)
            .into_iter()
            .chain(
                self.login_script
                    .iter()
                    .filter_map(|step| step.send().credential_id()),
            );
        for id in self.credential_id().into_iter().chain(extra) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    /// Whether the record uses anything only a format 2 host file can hold.
    #[must_use]
    pub fn needs_format_v2(&self) -> bool {
        self.proxy.is_some() || !self.login_script.is_empty() || !self.triggers.is_empty()
    }

    /// Whether the record uses anything only a format 3 host file can hold (R6).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        !self.tags.is_empty()
            || self.notes.is_some()
            || self.color.is_some()
            || self.charset.is_some()
            || self.backspace_mode.is_some()
            || self.delete_mode.is_some()
            || self.enter_mode.is_some()
            || self.sftp_remote_dir.is_some()
            || self.allow_mcp
    }

    /// Optional free-form multi-line notes, shown on hover (R1).
    #[must_use]
    pub fn notes(&self) -> Option<&str> {
        self.notes.as_deref()
    }

    /// Sets or clears this host's free-form notes (R1).
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::NotesTooLong`] when the trimmed notes exceed
    /// [`MAX_HOST_NOTES_CHARS`]; the host is left unchanged.
    pub fn set_notes(
        &mut self,
        notes: Option<impl Into<String>>,
    ) -> Result<(), HostValidationError> {
        self.notes = normalize_notes(notes.map(Into::into))?;
        Ok(())
    }

    /// Optional accent colour chosen for this host (R1).
    #[must_use]
    pub fn color(&self) -> Option<TabAccent> {
        self.color
    }

    /// Sets or clears this host's accent colour (R1).
    pub fn set_color(&mut self, color: Option<TabAccent>) {
        self.color = color;
    }

    /// The terminal encoding chosen for this host, or `None` for UTF-8 (R2).
    #[must_use]
    pub fn charset(&self) -> Option<&'static str> {
        self.charset.map(|choice| match choice {
            HostCharsetChoice::Gb18030 => "gb18030",
            HostCharsetChoice::Gbk => "gbk",
            HostCharsetChoice::Big5 => "big5",
            HostCharsetChoice::ShiftJis => "shift_jis",
            HostCharsetChoice::Latin1 => "latin1",
        })
    }

    /// Sets or clears the terminal encoding. UTF-8 and unknown names clear it, so
    /// records written before the field existed stay byte-identical (R2).
    pub fn set_charset(&mut self, charset: Option<&str>) {
        self.charset = normalize_host_charset(charset.map(str::to_owned));
    }

    /// Which byte Backspace sends, or `None` for DEL (`0x7f`) (R2).
    #[must_use]
    pub fn backspace_mode(&self) -> Option<&'static str> {
        self.backspace_mode.map(|_| "bs")
    }

    /// Chooses which byte Backspace sends (R2).
    pub fn set_backspace_mode(&mut self, mode: Option<&str>) {
        self.backspace_mode = normalize_backspace_mode(mode.map(str::to_owned));
    }

    /// Which byte Delete sends, or `None` for the usual `ESC [ 3 ~` (R2).
    #[must_use]
    pub fn delete_mode(&self) -> Option<&'static str> {
        self.delete_mode.map(|choice| match choice {
            HostDeleteChoice::Del => "del",
            HostDeleteChoice::Bs => "bs",
        })
    }

    /// Chooses which byte Delete sends (R2).
    pub fn set_delete_mode(&mut self, mode: Option<&str>) {
        self.delete_mode = normalize_delete_mode(mode.map(str::to_owned));
    }

    /// Which line break Enter sends, or `None` for CR (R2).
    #[must_use]
    pub fn enter_mode(&self) -> Option<&'static str> {
        self.enter_mode.map(|_| "crlf")
    }

    /// Chooses which line break Enter sends (R2).
    pub fn set_enter_mode(&mut self, mode: Option<&str>) {
        self.enter_mode = normalize_enter_mode(mode.map(str::to_owned));
    }

    /// The remote directory the SFTP file view starts in, when one is configured (R4).
    #[must_use]
    pub fn sftp_remote_dir(&self) -> Option<&str> {
        self.sftp_remote_dir.as_deref()
    }

    /// Sets or clears the host's SFTP starting directory (R4).
    ///
    /// It is used when the host has no remembered remote folder yet; a later open returns
    /// to the last remembered folder. A blank value or control characters clear it, so
    /// older records stay unchanged.
    pub fn set_sftp_remote_dir(&mut self, dir: Option<&str>) {
        self.sftp_remote_dir = normalize_sftp_remote_dir(dir.map(str::to_owned));
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    ///
    /// Off unless the user explicitly enables it. Off records omit the field so an
    /// older host file stays byte-identical.
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Enables or disables MCP/AI agent access to this host (R6).
    pub fn set_allow_mcp(&mut self, allow: bool) {
        self.allow_mcp = allow;
    }

    /// The tags attached to this host, in saved order (R6).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Replaces this host's tags after trimming, de-duplicating, and validating
    /// against [`MAX_HOST_TAGS`] and [`MAX_HOST_TAG_CHARS`] (R6).
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError`] without modifying the host when any tag
    /// is invalid or the tag count exceeds the limit.
    pub fn set_tags(
        &mut self,
        tags: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), HostValidationError> {
        self.tags = normalize_host_tags(tags)?;
        Ok(())
    }

    /// Chooses the protocol this host's transfers start with.
    ///
    /// The SFTP default is stored as "nothing", so choosing it again leaves a record
    /// written by an older build byte-identical instead of growing a field that says
    /// the same thing.
    pub fn set_transfer_protocol(&mut self, protocol: TransferProtocol) {
        self.transfer_protocol = (protocol != TransferProtocol::Sftp).then_some(protocol);
    }

    /// Chooses how new sessions to this host forward X11.
    ///
    /// The off default is stored as "nothing", so choosing it again leaves a record
    /// written by an older build byte-identical instead of growing a field that says
    /// the same thing. A live session is not changed by this: the mode belongs to the
    /// connection it was dialled with.
    pub fn set_x11(&mut self, mode: X11Forwarding) {
        self.x11 = (mode != X11Forwarding::Off).then_some(mode);
    }

    /// Enables or disables SSH agent forwarding for new sessions to this host (R1).
    ///
    /// Turning it off again omits the field on disk so records stay compact and
    /// match older files.
    pub fn set_forward_agent(&mut self, forward: bool) {
        self.forward_agent = forward;
    }

    /// Enables or disables the remote shell integration bootstrap for this host (R1).
    ///
    /// Turning it off again omits the field on disk so records match older files.
    pub fn set_shell_integration(&mut self, enabled: bool) {
        self.shell_integration = enabled;
    }

    /// Records or clears this host's own connection values (R20).
    ///
    /// A record that states nothing clears the field, so a host whose last override was
    /// removed returns to inheriting and its file shrinks back to what a build without
    /// the choice wrote. Choosing a value that would mean "inherit" is not stored,
    /// because a second spelling of the same thing would make an edit look changed.
    pub fn set_connection(&mut self, connection: Option<HostConnection>) {
        self.connection = connection.filter(|connection| !connection.is_empty());
    }

    /// Sets or clears this host's SSH transport security profile override (R2).
    pub fn set_security_profile(&mut self, profile: Option<SshSecurityProfile>) {
        self.security_profile = profile;
    }

    /// Sets or clears this host's automatic reconnect override (R10).
    pub fn set_auto_reconnect(&mut self, config: Option<AutoReconnectConfig>) {
        self.auto_reconnect = config.map(AutoReconnectConfig::normalized);
    }
}

/// Trims host notes, keeps their line breaks, and turns a blank value into `None`.
fn normalize_notes(notes: Option<String>) -> Result<Option<String>, HostValidationError> {
    let Some(raw) = notes else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_HOST_NOTES_CHARS {
        return Err(HostValidationError::NotesTooLong {
            max: MAX_HOST_NOTES_CHARS,
        });
    }
    Ok(Some(trimmed.to_owned()))
}

/// Trims a startup command, joins its lines, and turns a blank one into `None`.
///
/// The command is typed into the shell as one line followed by Enter, so a line break
/// inside it would run half of it early; lines are joined with "; " instead.
fn normalize_command(command: Option<String>) -> Option<String> {
    command
        .map(|command| {
            command
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|command| !command.is_empty())
}

/// Trims a ProxyCommand and turns a blank one into `None`.
///
/// The text is stored unchanged apart from surrounding whitespace. Newlines stay
/// in the value so a round trip does not invent a different command, and nothing
/// in this path invokes a shell.
fn normalize_proxy_command(command: Option<String>) -> Option<String> {
    command
        .map(|command| command.trim().to_owned())
        .filter(|command| !command.is_empty())
}

/// Trims a key path and turns a blank one into `None`.
fn normalize_identity_file(path: Option<String>) -> Option<String> {
    path.map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty())
}

// ---------------------------------------------------------------------------
// Protocol identity and the configuration each protocol keeps (R2, R9, R18)
// ---------------------------------------------------------------------------
//
// A saved connection is one of four kinds, and every kind keeps its own
// configuration instead of sharing one record full of optional SSH fields. A record
// written before this choice existed carries no protocol tag at all, and that is
// exactly what an SSH connection means, so an older file keeps its meaning.

/// What a saved connection speaks.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    /// Secure Shell: a character session with files, batch, forwarding and X11.
    #[default]
    Ssh,
    /// Remote Desktop Protocol: a desktop session.
    Rdp,
    /// RFB/VNC: a desktop session.
    Vnc,
    /// A serial device: a character session over a local port (R21).
    Serial,
    /// Telnet: an unencrypted character session over TCP (R6).
    Telnet,
}

impl ProtocolKind {
    /// Every protocol, in the order a chooser shows them.
    pub const ALL: [Self; 5] = [Self::Ssh, Self::Rdp, Self::Vnc, Self::Serial, Self::Telnet];

    /// What the tag says in a stored record.
    ///
    /// The same string the serde representation uses, so a file, a log line and a
    /// test all name the protocol identically.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Rdp => "rdp",
            Self::Vnc => "vnc",
            Self::Serial => "serial",
            Self::Telnet => "telnet",
        }
    }

    /// Short label used beside a connection name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Rdp => "RDP",
            Self::Vnc => "VNC",
            Self::Serial => "Serial",
            Self::Telnet => "Telnet",
        }
    }

    /// The port this protocol uses when the user does not choose one.
    ///
    /// A serial port has no network port, which is why the answer is optional
    /// rather than a number every protocol has to invent.
    #[must_use]
    pub fn default_port(self) -> Option<Port> {
        match self {
            Self::Ssh => Some(Port(DEFAULT_SSH_PORT)),
            Self::Rdp => Some(Port(DEFAULT_RDP_PORT)),
            Self::Vnc => Some(Port(DEFAULT_VNC_PORT)),
            Self::Serial => None,
            Self::Telnet => Some(Port(DEFAULT_TELNET_PORT)),
        }
    }

    /// Whether this protocol is the one that carries files, batch, forwarding and X11.
    ///
    /// Named for what the code decides with it: only an SSH connection may be a
    /// batch target, a forwarding host or an X11 client.
    #[must_use]
    pub fn is_ssh(self) -> bool {
        matches!(self, Self::Ssh)
    }

    /// Whether the connection is reached over the network.
    #[must_use]
    pub fn is_network(self) -> bool {
        matches!(self, Self::Ssh | Self::Rdp | Self::Vnc | Self::Telnet)
    }

    /// Whether the session is drawn as a character grid.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Ssh | Self::Serial | Self::Telnet)
    }

    /// Whether the session is drawn as a framebuffer.
    #[must_use]
    pub fn is_desktop(self) -> bool {
        matches!(self, Self::Rdp | Self::Vnc)
    }

    /// The protocol a stored tag names, or `None` for a word this build does not know.
    ///
    /// A caller that meets an unknown word keeps it as an unknown protocol rather
    /// than turning it into a connection it could dial.
    #[must_use]
    pub fn from_wire_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ssh" => Some(Self::Ssh),
            "rdp" => Some(Self::Rdp),
            "vnc" => Some(Self::Vnc),
            "serial" => Some(Self::Serial),
            "telnet" => Some(Self::Telnet),
            _ => None,
        }
    }
}

impl std::fmt::Display for ProtocolKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.label(), formatter)
    }
}

/// Port an RDP connection uses when the user does not choose one.
pub const DEFAULT_RDP_PORT: u16 = 3389;

/// Port a VNC connection uses when the user does not choose one.
pub const DEFAULT_VNC_PORT: u16 = 5900;

/// Port a Telnet connection uses when the user does not choose one (R6).
pub const DEFAULT_TELNET_PORT: u16 = 23;

/// Line speed a serial connection starts with when the user does not choose one.
pub const DEFAULT_SERIAL_BAUD: u32 = 115_200;

/// Slowest line speed this build accepts.
pub const MIN_SERIAL_BAUD: u32 = 1;

/// Fastest line speed this build accepts.
pub const MAX_SERIAL_BAUD: u32 = 4_000_000;

/// Data bits a serial frame can carry.
pub const MIN_SERIAL_DATA_BITS: u8 = 5;

/// Widest serial frame this build accepts.
pub const MAX_SERIAL_DATA_BITS: u8 = 8;

/// How a serial frame carries parity.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialParity {
    /// No parity bit.
    #[default]
    None,
    /// Even parity.
    Even,
    /// Odd parity.
    Odd,
    /// Mark (always one) parity.
    Mark,
    /// Space (always zero) parity.
    Space,
}

impl SerialParity {
    /// Every parity, in the order a chooser shows them.
    pub const ALL: [Self; 5] = [Self::None, Self::Even, Self::Odd, Self::Mark, Self::Space];

    /// Short label used in the form.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Even => "Even",
            Self::Odd => "Odd",
            Self::Mark => "Mark",
            Self::Space => "Space",
        }
    }
}

/// How many stop bits a serial frame ends with.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialStopBits {
    /// One stop bit.
    #[default]
    One,
    /// Two stop bits.
    Two,
}

impl SerialStopBits {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::One, Self::Two];

    /// Short label used in the form.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
        }
    }
}

/// How the serial port paces the bytes it carries.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialFlow {
    /// No pacing.
    #[default]
    None,
    /// XON/XOFF characters.
    Software,
    /// RTS/CTS lines.
    Hardware,
}

impl SerialFlow {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 3] = [Self::None, Self::Software, Self::Hardware];

    /// Short label used in the form.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Software => "XON/XOFF",
            Self::Hardware => "RTS/CTS",
        }
    }
}

/// How line breaks typed or pasted by the user are sent to a serial device.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SerialNewline {
    /// Send exactly what was typed without rewriting line breaks.
    #[default]
    AsTyped,
    /// Rewrite every line break to CR (`\r`).
    Cr,
    /// Rewrite every line break to LF (`\n`).
    Lf,
    /// Rewrite every line break to CRLF (`\r\n`).
    Crlf,
}

impl SerialNewline {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 4] = [Self::AsTyped, Self::Cr, Self::Lf, Self::Crlf];

    /// Short label used in the form and status bar.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::AsTyped => "as typed",
            Self::Cr => "CR",
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }
}

/// Why a non-SSH connection configuration was rejected.
///
/// Kept apart from `HostValidationError` so that the SSH rules a caller already
/// matches on do not grow variants that mean something else.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionValidationError {
    /// The display name is empty or only whitespace.
    #[error("connection name cannot be empty")]
    EmptyName,
    /// The address is empty or only whitespace.
    #[error("host address cannot be empty")]
    EmptyAddress,
    /// The address contains whitespace and cannot be resolved.
    #[error("host address cannot contain whitespace")]
    AddressContainsWhitespace,
    /// The port falls outside `1..=65535`.
    #[error("port {value} is outside the valid range 1-65535")]
    PortOutOfRange {
        /// The rejected value, kept as an integer so the message is exact.
        value: u32,
    },
    /// The user name is empty or only whitespace.
    #[error("user name cannot be empty")]
    EmptyUser,
    /// The user name is present but contains whitespace.
    #[error("user name cannot contain whitespace")]
    UserContainsWhitespace,
    /// The device name is empty or only whitespace.
    #[error("device name cannot be empty")]
    EmptyDevice,
    /// The device name contains a control character.
    #[error("device name cannot contain control characters")]
    DeviceContainsControlCharacter,
    /// The folder shared with a remote desktop contains a control character.
    #[error("folder path cannot contain control characters")]
    DriveFolderContainsControlCharacter,
    /// The line speed is outside the range this build accepts.
    #[error("baud rate {value} is outside the range {MIN_SERIAL_BAUD}-{MAX_SERIAL_BAUD}")]
    BaudOutOfRange {
        /// The rejected value, kept as an integer so the message is exact.
        value: u32,
    },
    /// The frame width is not one a serial port can use.
    #[error("data bits {value} is outside the range {MIN_SERIAL_DATA_BITS}-{MAX_SERIAL_DATA_BITS}")]
    DataBitsOutOfRange {
        /// The rejected value, kept as a number so the message is exact.
        value: u8,
    },
    /// Five data bits cannot be combined with two stop bits.
    #[error("five data bits cannot be paired with two stop bits")]
    InvalidSerialFraming,
    /// A proxy and a ProxyCommand were both set (R5).
    #[error("a connection cannot use both a proxy and a ProxyCommand; remove one of them")]
    ProxyConflict,
    /// The login script or the trigger list is not usable (R3).
    #[error(transparent)]
    Automation(#[from] AutomationProblem),
    /// A tag exceeds [`MAX_HOST_TAG_CHARS`] characters (R6).
    #[error("a tag is longer than {max} characters; shorten it and save again")]
    TagTooLong {
        /// Maximum tag length in characters.
        max: usize,
    },
    /// A tag contains a control character (R6).
    #[error("a tag cannot contain control characters")]
    InvalidTag,
    /// More than [`MAX_HOST_TAGS`] tags were attached to one connection (R6).
    #[error("a host can carry at most {max} tags")]
    TooManyTags {
        /// Maximum number of tags per host.
        max: usize,
    },
    /// The notes of a connection are longer than [`MAX_HOST_NOTES_CHARS`] (R1).
    #[error("host notes are longer than {max} characters; shorten them and save again")]
    NotesTooLong {
        /// Maximum notes length in characters.
        max: usize,
    },
}

/// How much a VNC connection insists on encryption (R18, R20 in the wider sense).
///
/// This is a policy the connection will follow, not a claim about the server: the
/// session reports the security type it actually negotiated, and an
/// `EncryptedOnly` connection that cannot reach an encrypted type fails instead of
/// silently using a weaker one.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum VncSecurity {
    /// Accept whatever security type the server offers and report what it was.
    #[default]
    Automatic,
    /// Refuse a connection whose negotiated security type is not encrypted.
    EncryptedOnly,
}

impl VncSecurity {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::Automatic, Self::EncryptedOnly];

    /// Short label used in the form.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Server default",
            Self::EncryptedOnly => "Encrypted only",
        }
    }
}

/// What a RDP connection does with a server certificate it has not been told to trust.
///
/// The fingerprint is still shown before a decision is taken; this policy decides
/// whether the user is asked at all or the attempt ends. It never means "accept
/// anything silently".
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RdpCertificatePolicy {
    /// Show the certificate and let the user decide, every time.
    #[default]
    Ask,
    /// End the attempt when the certificate is not trusted, without asking.
    Reject,
}

impl RdpCertificatePolicy {
    /// Every choice, in the order a chooser shows them.
    pub const ALL: [Self; 2] = [Self::Ask, Self::Reject];

    /// Short label used in the form.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask every time",
            Self::Reject => "Reject untrusted",
        }
    }
}

/// Whether a policy is the default one, so a file can leave it out.
fn certificate_is_default(policy: &RdpCertificatePolicy) -> bool {
    *policy == RdpCertificatePolicy::Ask
}

/// Whether a security choice is the default one, so a file can leave it out.
fn security_is_default(security: &VncSecurity) -> bool {
    *security == VncSecurity::Automatic
}

/// The clipboard of a desktop connection is shared unless the user turned it off.
const fn clipboard_default() -> bool {
    true
}

/// Whether the clipboard choice is the default one, so a file can leave it out.
///
/// Only a connection that turned the clipboard off carries the key, which keeps
/// every other record in the shape an older build reads.
fn clipboard_is_default(clipboard: &bool) -> bool {
    *clipboard
}

/// Trims a folder path, turns a blank one into `None` and refuses a control
/// character, which no folder a person can choose contains.
fn connection_drive_folder(
    folder: Option<String>,
) -> Result<Option<String>, ConnectionValidationError> {
    let folder = folder
        .map(|folder| folder.trim().to_owned())
        .filter(|folder| !folder.is_empty());
    if folder
        .as_deref()
        .is_some_and(|folder| folder.chars().any(char::is_control))
    {
        return Err(ConnectionValidationError::DriveFolderContainsControlCharacter);
    }
    Ok(folder)
}

/// A saved RDP connection (R18).
///
/// The record holds what the next connection needs to find and sign in to a
/// desktop: address, port, an optional user and an optional domain. A password has
/// nowhere to live here; `remember_secret` only records that the system credential
/// store may hold one for this identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RdpConfigWire")]
pub struct RdpConfig {
    id: HostId,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_path: Option<GroupPath>,
    address: String,
    port: Port,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    /// The Windows domain or realm the user belongs to, when the server needs it.
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<String>,
    /// What the connection does with a certificate it has not been told to trust.
    #[serde(default, skip_serializing_if = "certificate_is_default")]
    certificate: RdpCertificatePolicy,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    remember_secret: bool,
    /// The shared credential this connection signs in with, when it names one.
    ///
    /// Like a host's reference, this is an identifier and not a copy: every
    /// connection that names the same credential shares one vault record, so
    /// editing the password reaches all of them at once. A desktop record has no
    /// sign-in method to pair it with - RDP and VNC always sign in with a
    /// password - and no managed key to name. Absent on records written before
    /// desktop connections could join the vault, which keeps an older file
    /// byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<CredentialId>,
    /// Whether text and pictures copied on either side can be pasted on the other.
    #[serde(
        default = "clipboard_default",
        skip_serializing_if = "clipboard_is_default"
    )]
    clipboard: bool,
    /// A folder on this machine the remote desktop sees as a drive, when one was
    /// chosen.
    ///
    /// The path only means something on this machine: a portable document keeps it
    /// in the section of the platform that chose it, never in the shared record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drive_folder: Option<String>,
    /// The proxy the connection is dialled through, when one is set (R5).
    ///
    /// Only the dialled address changes: the certificate, the sign-in and the name
    /// shown still use [`Self::address`]. A record that names one makes the host file
    /// a format 2 document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<ProxyConfig>,
    /// Whether remote desktop audio playback (RDPSND) is enabled (R8).
    ///
    /// Off by default and omitted when false so older records stay byte-identical;
    /// enabling it makes the host book a format 3 document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    audio: bool,
    /// Optional tags for filtering and organization (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_mcp: bool,
}

/// The stored shape of an RDP connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RdpConfigWire {
    id: HostId,
    name: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    group_path: Option<GroupPath>,
    address: String,
    port: Port,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    certificate: RdpCertificatePolicy,
    #[serde(default)]
    remember_secret: bool,
    /// Absent in files written before desktop connections joined the vault.
    #[serde(default)]
    credential_id: Option<CredentialId>,
    #[serde(default = "clipboard_default")]
    clipboard: bool,
    #[serde(default)]
    drive_folder: Option<String>,
    /// Absent in format 1 files.
    #[serde(default)]
    proxy: Option<ProxyConfig>,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    audio: bool,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    tags: Vec<String>,
    /// Absent in files written before host-level MCP authorization existed.
    #[serde(default)]
    allow_mcp: bool,
}

impl TryFrom<RdpConfigWire> for RdpConfig {
    type Error = ConnectionValidationError;

    fn try_from(wire: RdpConfigWire) -> Result<Self, Self::Error> {
        let (group, group_path) = split_group(wire.group, wire.group_path);
        Ok(Self {
            id: wire.id,
            name: connection_name(wire.name)?,
            group,
            group_path,
            address: connection_address(wire.address)?,
            // The range check is repeated here: a stored `port: 0` would otherwise
            // become a connection that dials nothing.
            port: connection_port(u32::from(wire.port.get()))?,
            user: connection_user(wire.user)?,
            domain: normalize_optional_text(wire.domain),
            certificate: wire.certificate,
            remember_secret: wire.remember_secret,
            credential_id: wire.credential_id,
            clipboard: wire.clipboard,
            drive_folder: connection_drive_folder(wire.drive_folder)?,
            proxy: wire.proxy,
            audio: wire.audio,
            tags: normalize_connection_tags(wire.tags)?,
            allow_mcp: wire.allow_mcp,
        })
    }
}

impl RdpConfig {
    /// A new RDP connection on the protocol's default port.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError` when the name or address is empty, the
    /// address contains whitespace or the optional user is unusable.
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
        user: Option<impl Into<String>>,
    ) -> Result<Self, ConnectionValidationError> {
        Ok(Self {
            id: HostId::new(),
            name: connection_name(name.into())?,
            group: None,
            group_path: None,
            address: connection_address(address.into())?,
            port: Port(DEFAULT_RDP_PORT),
            user: connection_user(user.map(Into::into))?,
            domain: None,
            certificate: RdpCertificatePolicy::default(),
            remember_secret: false,
            credential_id: None,
            clipboard: true,
            drive_folder: None,
            proxy: None,
            audio: false,
            tags: Vec::new(),
            allow_mcp: false,
        })
    }

    /// Stable identifier, shared with the secret store key and the workspace.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.id
    }

    /// User-visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host name or address.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// TCP port.
    #[must_use]
    pub fn port(&self) -> Port {
        self.port
    }

    /// The user the next connection signs in as, when one was chosen.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The domain the user belongs to, when one was chosen.
    #[must_use]
    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    /// The single grouping label an earlier build would have written.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The hierarchy path of the group this connection is in.
    #[must_use]
    pub fn group_path(&self) -> Option<&GroupPath> {
        self.group_path.as_ref()
    }

    /// What the connection does with a certificate it does not already trust.
    #[must_use]
    pub fn certificate(&self) -> RdpCertificatePolicy {
        self.certificate
    }

    /// Whether the clipboard is shared with the remote desktop.
    #[must_use]
    pub fn clipboard(&self) -> bool {
        self.clipboard
    }

    /// The folder on this machine the remote desktop sees as a drive, if any.
    #[must_use]
    pub fn drive_folder(&self) -> Option<&str> {
        self.drive_folder.as_deref()
    }

    /// Whether a credential for this identifier may be in the system store.
    #[must_use]
    pub fn remembers_secret(&self) -> bool {
        self.remember_secret
    }

    /// What the connection would dial, as one line for the list.
    #[must_use]
    pub fn target(&self) -> String {
        match self.user() {
            Some(user) => format!("{user}@{}:{}", self.address, self.port),
            None => format!("{}:{}", self.address, self.port),
        }
    }

    /// Renames the connection.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyName` for a blank name.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), ConnectionValidationError> {
        self.name = connection_name(name.into())?;
        Ok(())
    }

    /// Changes the address.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyAddress` or
    /// `ConnectionValidationError::AddressContainsWhitespace`.
    pub fn set_address(
        &mut self,
        address: impl Into<String>,
    ) -> Result<(), ConnectionValidationError> {
        self.address = connection_address(address.into())?;
        Ok(())
    }

    /// Changes the port.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::PortOutOfRange` outside `1..=65535`.
    pub fn set_port(&mut self, port: u32) -> Result<(), ConnectionValidationError> {
        self.port = connection_port(port)?;
        Ok(())
    }

    /// Sets or clears the user.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::UserContainsWhitespace` for a user with
    /// whitespace in it.
    pub fn set_user(
        &mut self,
        user: Option<impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.user = connection_user(user.map(Into::into))?;
        Ok(())
    }

    /// Sets or clears the domain.
    pub fn set_domain(&mut self, domain: Option<impl Into<String>>) {
        self.domain = normalize_optional_text(domain.map(Into::into));
    }

    /// Chooses what an untrusted certificate means for this connection.
    pub fn set_certificate(&mut self, policy: RdpCertificatePolicy) {
        self.certificate = policy;
    }

    /// Turns clipboard sharing with the remote desktop on or off.
    pub fn set_clipboard(&mut self, clipboard: bool) {
        self.clipboard = clipboard;
    }

    /// Chooses the folder the remote desktop sees as a drive; a blank path turns
    /// the mapping off.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::DriveFolderContainsControlCharacter`
    /// for a path with a control character, leaving the previous folder in place.
    pub fn set_drive_folder(
        &mut self,
        folder: Option<impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.drive_folder = connection_drive_folder(folder.map(Into::into))?;
        Ok(())
    }

    /// Sets or clears the grouping label.
    pub fn set_group(&mut self, group: Option<impl Into<String>>) {
        self.group = normalize_optional_text(group.map(Into::into));
        if self.group.is_some() {
            self.group_path = None;
        }
    }

    /// Moves this connection into a group path, or out of every group.
    ///
    /// Always clears any legacy grouping label as well so passing `None` does not
    /// leave the previous label behind.
    pub fn set_group_path(&mut self, path: Option<GroupPath>) {
        self.group = None;
        self.group_path = path;
    }

    /// Records or clears whether the system store may hold a credential for this id.
    pub fn set_remember_secret(&mut self, remember: bool) {
        self.remember_secret = remember;
    }

    /// The shared credential this connection signs in with, when it names one.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential_id
    }

    /// Assigns or clears the shared credential this connection signs in with.
    ///
    /// Only the identifier is kept, which is what makes the credential shared:
    /// every connection naming the same id sees the one record, so an edit to it
    /// reaches them all at once. Clearing with `None` unbinds the connection,
    /// which then asks for a password of its own again.
    pub fn set_credential_id(&mut self, id: Option<CredentialId>) {
        self.credential_id = id;
    }

    /// The proxy the connection is dialled through, when one is set (R5).
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Sets or clears the proxy. Only the dialled address changes; the certificate,
    /// the sign-in and the name still use the saved address.
    pub fn set_proxy(&mut self, proxy: Option<ProxyConfig>) {
        self.proxy = proxy;
    }

    /// Whether remote audio playback (RDPSND) is enabled for this RDP connection (R8).
    #[must_use]
    pub fn audio(&self) -> bool {
        self.audio
    }

    /// Enables or disables remote audio playback (RDPSND) for this RDP connection (R8).
    pub fn set_audio(&mut self, audio: bool) {
        self.audio = audio;
    }

    /// Tags attached to this RDP connection, in saved order (R3).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Replaces this RDP connection's tags after trimming, de-duplicating, and
    /// validating against [`MAX_HOST_TAGS`] and [`MAX_HOST_TAG_CHARS`] (R3).
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError`] without modifying the record when any
    /// tag is invalid or the tag count exceeds the limit.
    pub fn set_tags(
        &mut self,
        tags: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.tags = normalize_connection_tags(tags)?;
        Ok(())
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Enables or disables MCP/AI agent access to this host (R6).
    pub fn set_allow_mcp(&mut self, allow: bool) {
        self.allow_mcp = allow;
    }

    /// Whether this record uses a field only a format 3 host book can hold (R3, R8).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        self.audio || !self.tags.is_empty() || self.allow_mcp
    }
}

/// A saved VNC connection (R18).
///
/// VNC authentication is a password, so the user is optional: only servers that sign
/// in with a user name and password (VeNCrypt's plain form) read it. There is no
/// domain field, which no VNC server asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "VncConfigWire")]
pub struct VncConfig {
    id: HostId,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_path: Option<GroupPath>,
    address: String,
    port: Port,
    /// The user name for servers that ask for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    /// How much this connection insists on encryption.
    #[serde(default, skip_serializing_if = "security_is_default")]
    security: VncSecurity,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    remember_secret: bool,
    /// The shared credential this connection signs in with, when it names one.
    ///
    /// The same reference a host or an RDP record keeps: an identifier, never a
    /// copy, so every connection that names it shares one vault record. Absent
    /// on records written before desktop connections could join the vault, which
    /// keeps an older file byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<CredentialId>,
    /// Whether text copied on either side can be pasted on the other.
    #[serde(
        default = "clipboard_default",
        skip_serializing_if = "clipboard_is_default"
    )]
    clipboard: bool,
    /// The proxy the connection is dialled through, when one is set (R5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<ProxyConfig>,
    /// Whether remote desktop audio playback (QEMU Audio `-259`) is enabled (R8).
    ///
    /// Off by default and omitted when false so older records stay byte-identical;
    /// enabling it makes the host book a format 3 document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    audio: bool,
    /// Optional tags for filtering and organization (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_mcp: bool,
}

/// The stored shape of a VNC connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VncConfigWire {
    id: HostId,
    name: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    group_path: Option<GroupPath>,
    address: String,
    port: Port,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    security: VncSecurity,
    #[serde(default)]
    remember_secret: bool,
    /// Absent in files written before desktop connections joined the vault.
    #[serde(default)]
    credential_id: Option<CredentialId>,
    #[serde(default = "clipboard_default")]
    clipboard: bool,
    /// Absent in format 1 files.
    #[serde(default)]
    proxy: Option<ProxyConfig>,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    audio: bool,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    tags: Vec<String>,
    /// Absent in files written before host-level MCP authorization existed.
    #[serde(default)]
    allow_mcp: bool,
}

impl TryFrom<VncConfigWire> for VncConfig {
    type Error = ConnectionValidationError;

    fn try_from(wire: VncConfigWire) -> Result<Self, Self::Error> {
        let (group, group_path) = split_group(wire.group, wire.group_path);
        Ok(Self {
            id: wire.id,
            name: connection_name(wire.name)?,
            group,
            group_path,
            address: connection_address(wire.address)?,
            port: connection_port(u32::from(wire.port.get()))?,
            user: connection_user(wire.user)?,
            security: wire.security,
            remember_secret: wire.remember_secret,
            credential_id: wire.credential_id,
            clipboard: wire.clipboard,
            proxy: wire.proxy,
            audio: wire.audio,
            tags: normalize_connection_tags(wire.tags)?,
            allow_mcp: wire.allow_mcp,
        })
    }
}

impl VncConfig {
    /// A new VNC connection on the protocol's default port.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError` when the name or address is empty or the
    /// address contains whitespace.
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
    ) -> Result<Self, ConnectionValidationError> {
        Ok(Self {
            id: HostId::new(),
            name: connection_name(name.into())?,
            group: None,
            group_path: None,
            address: connection_address(address.into())?,
            port: Port(DEFAULT_VNC_PORT),
            user: None,
            security: VncSecurity::default(),
            remember_secret: false,
            credential_id: None,
            clipboard: true,
            proxy: None,
            audio: false,
            tags: Vec::new(),
            allow_mcp: false,
        })
    }

    /// Stable identifier, shared with the secret store key and the workspace.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.id
    }

    /// User-visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host name or address.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// TCP port.
    #[must_use]
    pub fn port(&self) -> Port {
        self.port
    }

    /// The user name for servers that ask for one, when one was chosen.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The single grouping label an earlier build would have written.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The hierarchy path of the group this connection is in.
    #[must_use]
    pub fn group_path(&self) -> Option<&GroupPath> {
        self.group_path.as_ref()
    }

    /// How much this connection insists on encryption.
    #[must_use]
    pub fn security(&self) -> VncSecurity {
        self.security
    }

    /// Whether the clipboard is shared with the remote desktop.
    #[must_use]
    pub fn clipboard(&self) -> bool {
        self.clipboard
    }

    /// Turns clipboard sharing with the remote desktop on or off.
    pub fn set_clipboard(&mut self, clipboard: bool) {
        self.clipboard = clipboard;
    }

    /// Whether a credential for this identifier may be in the system store.
    #[must_use]
    pub fn remembers_secret(&self) -> bool {
        self.remember_secret
    }

    /// What the connection would dial, as one line for the list.
    #[must_use]
    pub fn target(&self) -> String {
        match self.user() {
            Some(user) => format!("{user}@{}:{}", self.address, self.port),
            None => format!("{}:{}", self.address, self.port),
        }
    }

    /// Renames the connection.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyName` for a blank name.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), ConnectionValidationError> {
        self.name = connection_name(name.into())?;
        Ok(())
    }

    /// Changes the address.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyAddress` or
    /// `ConnectionValidationError::AddressContainsWhitespace`.
    pub fn set_address(
        &mut self,
        address: impl Into<String>,
    ) -> Result<(), ConnectionValidationError> {
        self.address = connection_address(address.into())?;
        Ok(())
    }

    /// Changes the port.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::PortOutOfRange` outside `1..=65535`.
    pub fn set_port(&mut self, port: u32) -> Result<(), ConnectionValidationError> {
        self.port = connection_port(port)?;
        Ok(())
    }

    /// Sets or clears the user name.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::UserContainsWhitespace` for a user with
    /// whitespace in it.
    pub fn set_user(
        &mut self,
        user: Option<impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.user = connection_user(user.map(Into::into))?;
        Ok(())
    }

    /// Sets or clears the grouping label.
    pub fn set_group(&mut self, group: Option<impl Into<String>>) {
        self.group = normalize_optional_text(group.map(Into::into));
        if self.group.is_some() {
            self.group_path = None;
        }
    }

    /// Moves this connection into a group path, or out of every group.
    ///
    /// Always clears any legacy grouping label as well so passing `None` does not
    /// leave the previous label behind.
    pub fn set_group_path(&mut self, path: Option<GroupPath>) {
        self.group = None;
        self.group_path = path;
    }

    /// Chooses how much this connection insists on encryption.
    pub fn set_security(&mut self, security: VncSecurity) {
        self.security = security;
    }

    /// Records or clears whether the system store may hold a credential for this id.
    pub fn set_remember_secret(&mut self, remember: bool) {
        self.remember_secret = remember;
    }

    /// The shared credential this connection signs in with, when it names one.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential_id
    }

    /// Assigns or clears the shared credential this connection signs in with.
    ///
    /// Only the identifier is kept, which is what makes the credential shared;
    /// clearing with `None` unbinds the connection, which then asks for a
    /// password of its own again.
    pub fn set_credential_id(&mut self, id: Option<CredentialId>) {
        self.credential_id = id;
    }

    /// The proxy the connection is dialled through, when one is set (R5).
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Sets or clears the proxy. Only the dialled address changes.
    pub fn set_proxy(&mut self, proxy: Option<ProxyConfig>) {
        self.proxy = proxy;
    }

    /// Whether remote audio playback (QEMU Audio `-259`) is enabled for this VNC connection (R8).
    #[must_use]
    pub fn audio(&self) -> bool {
        self.audio
    }

    /// Enables or disables remote audio playback (QEMU Audio `-259`) for this VNC connection (R8).
    pub fn set_audio(&mut self, audio: bool) {
        self.audio = audio;
    }

    /// Tags attached to this VNC connection, in saved order (R3).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Replaces this VNC connection's tags after trimming, de-duplicating, and
    /// validating against [`MAX_HOST_TAGS`] and [`MAX_HOST_TAG_CHARS`] (R3).
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError`] without modifying the record when any
    /// tag is invalid or the tag count exceeds the limit.
    pub fn set_tags(
        &mut self,
        tags: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.tags = normalize_connection_tags(tags)?;
        Ok(())
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Enables or disables MCP/AI agent access to this host (R6).
    pub fn set_allow_mcp(&mut self, allow: bool) {
        self.allow_mcp = allow;
    }

    /// Whether this record uses a field only a format 3 host book can hold (R3, R8).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        self.audio || !self.tags.is_empty() || self.allow_mcp
    }
}

/// A saved serial connection (R18, R21).
///
/// The record names the device and the frame it speaks. It holds no credential:
/// a serial port authenticates nothing, so there is no field here that could carry
/// a secret and no `remember_secret` flag to mislead a reader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SerialConfigWire")]
pub struct SerialConfig {
    id: HostId,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_path: Option<GroupPath>,
    /// The device path or port name, exactly as the platform spells it.
    device: String,
    baud: u32,
    data_bits: u8,
    parity: SerialParity,
    stop_bits: SerialStopBits,
    flow: SerialFlow,
    /// Whether what the user types is echoed locally instead of by the device.
    ///
    /// A terminal device that does not echo would otherwise show nothing as it is
    /// typed; a device that does would show every character twice, so this is a
    /// per-connection decision and not a global one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_echo: bool,
    /// Preferred line-ending rewrite for bytes sent to the serial device.
    ///
    /// Absent means [`SerialNewline::AsTyped`], keeping records written by earlier
    /// builds byte-identical on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newline: Option<SerialNewline>,
    /// Text to wait for and answers to send once the port is open (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    login_script: Vec<LoginStep>,
    /// Output patterns watched in sessions on this port only (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    triggers: Vec<Trigger>,
    /// Optional tags for filtering and organization (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Whether received LF bytes are shown as CRLF (R2).
    ///
    /// Off by default so a binary protocol and an untouched record keep their bytes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    receive_lf_as_crlf: bool,
    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_mcp: bool,
}

/// The stored shape of a serial connection.
///
/// The frame parameters default to the values a new form starts with, so a record
/// that names only a device still means something specific instead of failing to
/// load.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SerialConfigWire {
    id: HostId,
    name: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    group_path: Option<GroupPath>,
    device: String,
    #[serde(default = "default_baud")]
    baud: u32,
    #[serde(default = "default_data_bits")]
    data_bits: u8,
    #[serde(default)]
    parity: SerialParity,
    #[serde(default)]
    stop_bits: SerialStopBits,
    #[serde(default)]
    flow: SerialFlow,
    #[serde(default)]
    local_echo: bool,
    #[serde(default)]
    newline: Option<SerialNewline>,
    /// Absent in format 1 files.
    #[serde(default)]
    login_script: Vec<LoginStep>,
    /// Absent in format 1 files.
    #[serde(default)]
    triggers: Vec<Trigger>,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    tags: Vec<String>,
    /// Absent in files written before received line feeds could be converted (R2).
    #[serde(default)]
    receive_lf_as_crlf: bool,
    /// Absent in files written before host-level MCP authorization existed.
    #[serde(default)]
    allow_mcp: bool,
}

fn default_baud() -> u32 {
    DEFAULT_SERIAL_BAUD
}

fn default_data_bits() -> u8 {
    MAX_SERIAL_DATA_BITS
}

impl TryFrom<SerialConfigWire> for SerialConfig {
    type Error = ConnectionValidationError;

    fn try_from(wire: SerialConfigWire) -> Result<Self, Self::Error> {
        let (group, group_path) = split_group(wire.group, wire.group_path);
        let data_bits = connection_data_bits(wire.data_bits)?;
        validate_serial_framing(data_bits, wire.stop_bits)?;
        check_login_script(&wire.login_script)?;
        check_triggers(&wire.triggers)?;
        Ok(Self {
            id: wire.id,
            name: connection_name(wire.name)?,
            group,
            group_path,
            device: connection_device(wire.device)?,
            baud: connection_baud(wire.baud)?,
            data_bits,
            parity: wire.parity,
            stop_bits: wire.stop_bits,
            flow: wire.flow,
            local_echo: wire.local_echo,
            newline: wire.newline.filter(|mode| *mode != SerialNewline::AsTyped),
            login_script: wire.login_script,
            triggers: wire.triggers,
            tags: normalize_connection_tags(wire.tags)?,
            receive_lf_as_crlf: wire.receive_lf_as_crlf,
            allow_mcp: wire.allow_mcp,
        })
    }
}

impl SerialConfig {
    /// A new serial connection on the default line speed and frame.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError` when the name is empty or the device is
    /// empty or carries control characters.
    pub fn new(
        name: impl Into<String>,
        device: impl Into<String>,
    ) -> Result<Self, ConnectionValidationError> {
        Ok(Self {
            id: HostId::new(),
            name: connection_name(name.into())?,
            group: None,
            group_path: None,
            device: connection_device(device.into())?,
            baud: DEFAULT_SERIAL_BAUD,
            data_bits: MAX_SERIAL_DATA_BITS,
            parity: SerialParity::None,
            stop_bits: SerialStopBits::One,
            flow: SerialFlow::None,
            local_echo: false,
            newline: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
            tags: Vec::new(),
            receive_lf_as_crlf: false,
            allow_mcp: false,
        })
    }

    /// Stable identifier, shared with the workspace.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.id
    }

    /// User-visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The device this connection opens, exactly as the platform spells it.
    #[must_use]
    pub fn device(&self) -> &str {
        &self.device
    }

    /// Line speed.
    #[must_use]
    pub fn baud(&self) -> u32 {
        self.baud
    }

    /// Bits per frame.
    #[must_use]
    pub fn data_bits(&self) -> u8 {
        self.data_bits
    }

    /// Parity.
    #[must_use]
    pub fn parity(&self) -> SerialParity {
        self.parity
    }

    /// Stop bits.
    #[must_use]
    pub fn stop_bits(&self) -> SerialStopBits {
        self.stop_bits
    }

    /// Flow control.
    #[must_use]
    pub fn flow(&self) -> SerialFlow {
        self.flow
    }

    /// Whether typed characters are echoed locally rather than by the device.
    #[must_use]
    pub fn local_echo(&self) -> bool {
        self.local_echo
    }

    /// How line breaks typed by the user are sent to the device.
    #[must_use]
    pub fn newline(&self) -> SerialNewline {
        self.newline.unwrap_or_default()
    }

    /// The single grouping label an earlier build would have written.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The hierarchy path of the group this connection is in.
    #[must_use]
    pub fn group_path(&self) -> Option<&GroupPath> {
        self.group_path.as_ref()
    }

    /// What the connection would open, as one line for the list.
    ///
    /// The device and its line speed are what a person recognises a port by; the frame
    /// follows it so the row still says how the bytes are shaped.
    #[must_use]
    pub fn target(&self) -> String {
        format!("{}@{} {}", self.device, self.baud, self.frame())
    }

    /// The frame parameters as the short form a serial tool prints.
    #[must_use]
    pub fn frame(&self) -> String {
        format!(
            "{}{}{}",
            self.data_bits,
            match self.parity {
                SerialParity::None => "N",
                SerialParity::Even => "E",
                SerialParity::Odd => "O",
                SerialParity::Mark => "M",
                SerialParity::Space => "S",
            },
            self.stop_bits.label()
        )
    }

    /// Renames the connection.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyName` for a blank name.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), ConnectionValidationError> {
        self.name = connection_name(name.into())?;
        Ok(())
    }

    /// Changes the device.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::EmptyDevice` or
    /// `ConnectionValidationError::DeviceContainsControlCharacter`.
    pub fn set_device(
        &mut self,
        device: impl Into<String>,
    ) -> Result<(), ConnectionValidationError> {
        self.device = connection_device(device.into())?;
        Ok(())
    }

    /// Changes the line speed.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::BaudOutOfRange` outside the supported range.
    pub fn set_baud(&mut self, baud: u32) -> Result<(), ConnectionValidationError> {
        self.baud = connection_baud(baud)?;
        Ok(())
    }

    /// Changes the frame width.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::DataBitsOutOfRange` outside `5..=8` or
    /// `ConnectionValidationError::InvalidSerialFraming` for 5 data bits with 2 stop bits.
    pub fn set_data_bits(&mut self, data_bits: u8) -> Result<(), ConnectionValidationError> {
        let data_bits = connection_data_bits(data_bits)?;
        validate_serial_framing(data_bits, self.stop_bits)?;
        self.data_bits = data_bits;
        Ok(())
    }

    /// Sets the parity.
    pub fn set_parity(&mut self, parity: SerialParity) {
        self.parity = parity;
    }

    /// Sets the number of stop bits.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError::InvalidSerialFraming` for 5 data bits
    /// paired with 2 stop bits.
    pub fn set_stop_bits(
        &mut self,
        stop_bits: SerialStopBits,
    ) -> Result<(), ConnectionValidationError> {
        validate_serial_framing(self.data_bits, stop_bits)?;
        self.stop_bits = stop_bits;
        Ok(())
    }

    /// Sets the flow control.
    pub fn set_flow(&mut self, flow: SerialFlow) {
        self.flow = flow;
    }

    /// Chooses whether typed characters are echoed locally.
    pub fn set_local_echo(&mut self, echo: bool) {
        self.local_echo = echo;
    }

    /// Chooses how line breaks typed by the user are rewritten on send.
    ///
    /// The default (`AsTyped`) is stored as `None` so untouched records stay
    /// byte-identical to files written by earlier builds.
    pub fn set_newline(&mut self, newline: SerialNewline) {
        self.newline = (newline != SerialNewline::AsTyped).then_some(newline);
    }

    /// Whether an LF received from the device is displayed as CRLF (R2).
    #[must_use]
    pub fn receive_lf_as_crlf(&self) -> bool {
        self.receive_lf_as_crlf
    }

    /// Chooses whether received LF bytes are converted to CRLF (R2).
    pub fn set_receive_lf_as_crlf(&mut self, receive: bool) {
        self.receive_lf_as_crlf = receive;
    }

    /// Sets or clears the grouping label.
    pub fn set_group(&mut self, group: Option<impl Into<String>>) {
        self.group = normalize_optional_text(group.map(Into::into));
        if self.group.is_some() {
            self.group_path = None;
        }
    }

    /// Moves this connection into a group path, or out of every group.
    ///
    /// Always clears any legacy grouping label as well so passing `None` does not
    /// leave the previous label behind.
    pub fn set_group_path(&mut self, path: Option<GroupPath>) {
        self.group = None;
        self.group_path = path;
    }

    /// The login script run once the port is open (R3).
    #[must_use]
    pub fn login_script(&self) -> &[LoginStep] {
        &self.login_script
    }

    /// Replaces the login script.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for a script that is too long; nothing changes.
    pub fn set_login_script(&mut self, steps: Vec<LoginStep>) -> Result<(), AutomationProblem> {
        check_login_script(&steps)?;
        self.login_script = steps;
        Ok(())
    }

    /// The triggers watched in sessions on this port only (R3).
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// Replaces this connection's own triggers.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for too many triggers or a repeated id.
    pub fn set_triggers(&mut self, triggers: Vec<Trigger>) -> Result<(), AutomationProblem> {
        check_triggers(&triggers)?;
        self.triggers = triggers;
        Ok(())
    }

    /// Tags attached to this serial connection, in saved order (R3).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Replaces this serial connection's tags after trimming, de-duplicating, and
    /// validating against [`MAX_HOST_TAGS`] and [`MAX_HOST_TAG_CHARS`] (R3).
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError`] without modifying the record when any
    /// tag is invalid or the tag count exceeds the limit.
    pub fn set_tags(
        &mut self,
        tags: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.tags = normalize_connection_tags(tags)?;
        Ok(())
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Enables or disables MCP/AI agent access to this host (R6).
    pub fn set_allow_mcp(&mut self, allow: bool) {
        self.allow_mcp = allow;
    }

    /// Whether this record uses a field only a format 3 host book can hold (R3).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        !self.tags.is_empty() || self.receive_lf_as_crlf || self.allow_mcp
    }
}

/// A saved Telnet connection (R6).
///
/// Telnet carries everything, including what the login script types, in clear text.
/// The record says so by what it holds: a password has nowhere to live here, a login
/// script names a vault credential instead, and [`Self::plaintext_confirmed`] only
/// records that the user acknowledged the clear-text warning once.
///
/// The jump list names saved SSH hosts, in the order they are visited. With jumps, the
/// Telnet stream is a `direct-tcpip` channel the last of them opens to the endpoint;
/// nothing listens on the local machine for it. This record's [`Self::proxy`] then
/// carries the first dial of the chain - proxy, then the first jump host, then the
/// endpoint - in place of the jump hosts' own proxies; without one, each jump host is
/// reached the way an SSH connection to it would be, its own proxy included. Without
/// jumps, the proxy carries the direct connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TelnetConfigWire")]
pub struct TelnetConfig {
    id: HostId,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_path: Option<GroupPath>,
    address: String,
    port: Port,
    /// The user a login script or the title shows, when one was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    /// Saved SSH hosts visited before the Telnet endpoint, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    jumps: Vec<HostId>,
    /// The proxy the first dial goes through: the endpoint itself, or the first jump
    /// host when there are jumps (R5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<ProxyConfig>,
    /// Text to wait for and answers to send once the session is live (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    login_script: Vec<LoginStep>,
    /// Output patterns watched in sessions to this endpoint only (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    triggers: Vec<Trigger>,
    /// Automatic reconnect override, or absent to inherit the global policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_reconnect: Option<AutoReconnectConfig>,
    /// Whether the user acknowledged the clear-text warning for this endpoint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    plaintext_confirmed: bool,
    /// Optional tags for filtering and organization (R3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_mcp: bool,
}

/// The stored shape of a Telnet connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TelnetConfigWire {
    id: HostId,
    name: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    group_path: Option<GroupPath>,
    address: String,
    #[serde(default = "default_telnet_port")]
    port: Port,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    jumps: Vec<HostId>,
    #[serde(default)]
    proxy: Option<ProxyConfig>,
    #[serde(default)]
    login_script: Vec<LoginStep>,
    #[serde(default)]
    triggers: Vec<Trigger>,
    #[serde(default)]
    auto_reconnect: Option<AutoReconnectConfig>,
    #[serde(default)]
    plaintext_confirmed: bool,
    /// Absent in format 1 and format 2 files.
    #[serde(default)]
    tags: Vec<String>,
    /// Absent in files written before host-level MCP authorization existed.
    #[serde(default)]
    allow_mcp: bool,
}

fn default_telnet_port() -> Port {
    Port(DEFAULT_TELNET_PORT)
}

impl TryFrom<TelnetConfigWire> for TelnetConfig {
    type Error = ConnectionValidationError;

    fn try_from(wire: TelnetConfigWire) -> Result<Self, Self::Error> {
        let (group, group_path) = split_group(wire.group, wire.group_path);
        check_login_script(&wire.login_script)?;
        check_triggers(&wire.triggers)?;
        Ok(Self {
            id: wire.id,
            name: connection_name(wire.name)?,
            group,
            group_path,
            address: connection_address(wire.address)?,
            port: connection_port(u32::from(wire.port.get()))?,
            user: connection_user(wire.user)?,
            jumps: wire.jumps,
            proxy: wire.proxy,
            login_script: wire.login_script,
            triggers: wire.triggers,
            auto_reconnect: wire.auto_reconnect.map(AutoReconnectConfig::normalized),
            plaintext_confirmed: wire.plaintext_confirmed,
            tags: normalize_connection_tags(wire.tags)?,
            allow_mcp: wire.allow_mcp,
        })
    }
}

impl TelnetConfig {
    /// A new Telnet connection on port 23.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError` when the name or address is empty or the
    /// address contains whitespace.
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
    ) -> Result<Self, ConnectionValidationError> {
        Ok(Self {
            id: HostId::new(),
            name: connection_name(name.into())?,
            group: None,
            group_path: None,
            address: connection_address(address.into())?,
            port: Port(DEFAULT_TELNET_PORT),
            user: None,
            jumps: Vec::new(),
            proxy: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
            auto_reconnect: None,
            plaintext_confirmed: false,
            tags: Vec::new(),
            allow_mcp: false,
        })
    }

    /// Stable identifier, shared with the workspace.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.id
    }

    /// User-visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host name or address.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// TCP port.
    #[must_use]
    pub fn port(&self) -> Port {
        self.port
    }

    /// The user, when one was chosen.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The single grouping label an earlier build would have written.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The hierarchy path of the group this connection is in.
    #[must_use]
    pub fn group_path(&self) -> Option<&GroupPath> {
        self.group_path.as_ref()
    }

    /// Saved SSH hosts visited before the endpoint, in order.
    #[must_use]
    pub fn jumps(&self) -> &[HostId] {
        &self.jumps
    }

    /// The proxy the first dial goes through, when one is set: the endpoint itself
    /// without jumps, the first jump host with them.
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// The login script run once the session is live.
    #[must_use]
    pub fn login_script(&self) -> &[LoginStep] {
        &self.login_script
    }

    /// The triggers watched in sessions to this endpoint only.
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// Automatic reconnect override, or `None` to inherit the global policy.
    #[must_use]
    pub fn auto_reconnect(&self) -> Option<AutoReconnectConfig> {
        self.auto_reconnect
    }

    /// Effective automatic reconnect policy combining the override with `global`.
    #[must_use]
    pub fn effective_auto_reconnect(&self, global: AutoReconnectConfig) -> AutoReconnectConfig {
        self.auto_reconnect.unwrap_or(global).normalized()
    }

    /// Whether the clear-text warning was acknowledged for this endpoint.
    #[must_use]
    pub fn plaintext_confirmed(&self) -> bool {
        self.plaintext_confirmed
    }

    /// What the connection would dial, as one line for the list.
    #[must_use]
    pub fn target(&self) -> String {
        let host = if self.address.contains(':') {
            format!("[{}]", self.address)
        } else {
            self.address.clone()
        };
        match &self.user {
            Some(user) => format!("{user}@{host}:{}", self.port),
            None => format!("{host}:{}", self.port),
        }
    }

    /// Renames the connection.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError::EmptyName`] for a blank name.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), ConnectionValidationError> {
        self.name = connection_name(name.into())?;
        Ok(())
    }

    /// Changes the address.
    ///
    /// # Errors
    ///
    /// Returns `ConnectionValidationError` for a blank or whitespace-containing address.
    pub fn set_address(
        &mut self,
        address: impl Into<String>,
    ) -> Result<(), ConnectionValidationError> {
        self.address = connection_address(address.into())?;
        Ok(())
    }

    /// Changes the port.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError::PortOutOfRange`] for `0` or above `65535`.
    pub fn set_port(&mut self, port: u32) -> Result<(), ConnectionValidationError> {
        self.port = connection_port(port)?;
        Ok(())
    }

    /// Sets or clears the user. A blank user clears it.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError::UserContainsWhitespace`].
    pub fn set_user(
        &mut self,
        user: Option<impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.user = connection_user(user.map(Into::into))?;
        Ok(())
    }

    /// Assigns or clears the single grouping label; see [`HostConfig::set_group`].
    pub fn set_group(&mut self, group: Option<impl Into<String>>) {
        let group = normalize_optional_text(group.map(Into::into));
        if group.is_some() {
            self.group_path = None;
        }
        self.group = group;
    }

    /// Moves this connection into a group path, or out of every group.
    pub fn set_group_path(&mut self, path: Option<GroupPath>) {
        self.group = None;
        self.group_path = path;
    }

    /// Replaces the jump list.
    pub fn set_jumps(&mut self, jumps: impl IntoIterator<Item = HostId>) {
        self.jumps = jumps.into_iter().collect();
    }

    /// Sets or clears the proxy.
    pub fn set_proxy(&mut self, proxy: Option<ProxyConfig>) {
        self.proxy = proxy;
    }

    /// Replaces the login script.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for a script that is too long; nothing changes.
    pub fn set_login_script(&mut self, steps: Vec<LoginStep>) -> Result<(), AutomationProblem> {
        check_login_script(&steps)?;
        self.login_script = steps;
        Ok(())
    }

    /// Replaces this endpoint's own triggers.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for too many triggers or a repeated id.
    pub fn set_triggers(&mut self, triggers: Vec<Trigger>) -> Result<(), AutomationProblem> {
        check_triggers(&triggers)?;
        self.triggers = triggers;
        Ok(())
    }

    /// Sets or clears the automatic reconnect override.
    pub fn set_auto_reconnect(&mut self, config: Option<AutoReconnectConfig>) {
        self.auto_reconnect = config.map(AutoReconnectConfig::normalized);
    }

    /// Records whether the clear-text warning was acknowledged.
    pub fn set_plaintext_confirmed(&mut self, confirmed: bool) {
        self.plaintext_confirmed = confirmed;
    }

    /// Tags attached to this Telnet connection, in saved order (R3).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Replaces this Telnet connection's tags after trimming, de-duplicating, and
    /// validating against [`MAX_HOST_TAGS`] and [`MAX_HOST_TAG_CHARS`] (R3).
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionValidationError`] without modifying the record when any
    /// tag is invalid or the tag count exceeds the limit.
    pub fn set_tags(
        &mut self,
        tags: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), ConnectionValidationError> {
        self.tags = normalize_connection_tags(tags)?;
        Ok(())
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp
    }

    /// Enables or disables MCP/AI agent access to this host (R6).
    pub fn set_allow_mcp(&mut self, allow: bool) {
        self.allow_mcp = allow;
    }

    /// Whether this record uses a field only a format 3 host book can hold (R3).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        !self.tags.is_empty() || self.allow_mcp
    }
}

/// One saved connection of any protocol (R2, R18).
///
/// The SSH variant holds the record this build already wrote, so an SSH connection
/// keeps every field it had; the other variants hold only their own protocol's
/// configuration. Nothing here is a live session, and nothing here dials, opens a
/// device or runs a command.
///
/// The stored form carries the protocol as a tag, except for SSH, which is written
/// exactly as before so an older file stays byte-identical.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case")]
pub enum ConnectionRecord {
    /// A saved SSH host, with the fields this build already had.
    Ssh(HostConfig),
    /// A saved RDP endpoint.
    Rdp(RdpConfig),
    /// A saved VNC endpoint.
    Vnc(VncConfig),
    /// A saved serial device.
    Serial(SerialConfig),
    /// A saved Telnet endpoint (R6).
    Telnet(TelnetConfig),
}

impl ConnectionRecord {
    /// Stable identifier, shared by the list, the secret store and the workspace.
    #[must_use]
    pub fn id(&self) -> HostId {
        match self {
            Self::Ssh(host) => host.id(),
            Self::Rdp(config) => config.id(),
            Self::Vnc(config) => config.id(),
            Self::Serial(config) => config.id(),
            Self::Telnet(config) => config.id(),
        }
    }

    /// User-visible name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Ssh(host) => host.name(),
            Self::Rdp(config) => config.name(),
            Self::Vnc(config) => config.name(),
            Self::Serial(config) => config.name(),
            Self::Telnet(config) => config.name(),
        }
    }

    /// Which protocol this connection speaks.
    #[must_use]
    pub fn protocol(&self) -> ProtocolKind {
        match self {
            Self::Ssh(_) => ProtocolKind::Ssh,
            Self::Rdp(_) => ProtocolKind::Rdp,
            Self::Vnc(_) => ProtocolKind::Vnc,
            Self::Serial(_) => ProtocolKind::Serial,
            Self::Telnet(_) => ProtocolKind::Telnet,
        }
    }

    /// The single grouping label an earlier build would have written.
    #[must_use]
    pub fn group(&self) -> Option<&str> {
        match self {
            Self::Ssh(host) => host.group(),
            Self::Rdp(config) => config.group(),
            Self::Vnc(config) => config.group(),
            Self::Serial(config) => config.group(),
            Self::Telnet(config) => config.group(),
        }
    }

    /// The hierarchy path of the group this connection is in.
    ///
    /// Returned by value because the SSH record already answers with its own copy;
    /// a caller that needs one string should ask [`Self::group_text`].
    #[must_use]
    pub fn group_path(&self) -> Option<GroupPath> {
        match self {
            Self::Ssh(host) => host.group_path(),
            Self::Rdp(config) => config.group_path().cloned(),
            Self::Vnc(config) => config.group_path().cloned(),
            Self::Serial(config) => config.group_path().cloned(),
            Self::Telnet(config) => config.group_path().cloned(),
        }
    }

    /// The grouping as one string, whichever of the two spellings the record has.
    #[must_use]
    pub fn group_text(&self) -> Option<String> {
        self.group_path()
            .map(|path| path.to_string())
            .or_else(|| self.group().map(str::to_owned))
    }

    /// What the connection would reach, as one line for the list.
    #[must_use]
    pub fn target(&self) -> String {
        match self {
            Self::Ssh(host) => host.target(),
            Self::Rdp(config) => config.target(),
            Self::Vnc(config) => config.target(),
            Self::Serial(config) => config.target(),
            Self::Telnet(config) => config.target(),
        }
    }

    /// Whether a credential for this identifier may be in the system store.
    ///
    /// A serial port never has one. Desktop and SSH connections record only the
    /// fact that the store may hold a secret; the secret itself stays there.
    #[must_use]
    pub fn remembers_secret(&self) -> bool {
        match self {
            Self::Ssh(host) => host.remembers_secret(),
            Self::Rdp(config) => config.remembers_secret(),
            Self::Vnc(config) => config.remembers_secret(),
            Self::Serial(_) | Self::Telnet(_) => false,
        }
    }

    /// The shared credential of the vault this record signs in with, when it
    /// names one.
    ///
    /// An SSH host answers only while its method reads the reference; a desktop
    /// record has no method to pair with, so it answers whenever it names one. A
    /// serial port never does.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        match self {
            Self::Ssh(host) => host.credential_id(),
            Self::Rdp(config) => config.credential_id(),
            Self::Vnc(config) => config.credential_id(),
            Self::Serial(_) | Self::Telnet(_) => None,
        }
    }

    /// The proxy this record's first hop is dialled through, when one is set (R5).
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        match self {
            Self::Ssh(host) => host.proxy(),
            Self::Rdp(config) => config.proxy(),
            Self::Vnc(config) => config.proxy(),
            Self::Telnet(config) => config.proxy(),
            Self::Serial(_) => None,
        }
    }

    /// The login script this record runs once its session is live (R3).
    #[must_use]
    pub fn login_script(&self) -> &[LoginStep] {
        match self {
            Self::Ssh(host) => host.login_script(),
            Self::Serial(config) => config.login_script(),
            Self::Telnet(config) => config.login_script(),
            Self::Rdp(_) | Self::Vnc(_) => &[],
        }
    }

    /// The triggers this record watches in its own sessions (R3).
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        match self {
            Self::Ssh(host) => host.triggers(),
            Self::Serial(config) => config.triggers(),
            Self::Telnet(config) => config.triggers(),
            Self::Rdp(_) | Self::Vnc(_) => &[],
        }
    }

    /// Every vault credential this record reads: its own sign-in, its proxy's and its
    /// login script's, without repeats.
    #[must_use]
    pub fn vault_credentials(&self) -> Vec<CredentialId> {
        if let Self::Ssh(host) = self {
            return host.vault_credentials();
        }
        let mut ids: Vec<CredentialId> = Vec::new();
        let all = self
            .credential_id()
            .into_iter()
            .chain(self.proxy().and_then(ProxyConfig::credential_id))
            .chain(
                self.login_script()
                    .iter()
                    .filter_map(|step| step.send().credential_id()),
            );
        for id in all {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    /// Whether the record uses anything only a format 2 host file can hold (R7).
    ///
    /// A Telnet record always does: an older build would set it aside as a record it
    /// cannot read, so the whole file is marked newer instead.
    #[must_use]
    pub fn needs_format_v2(&self) -> bool {
        matches!(self, Self::Telnet(_))
            || self.proxy().is_some()
            || !self.login_script().is_empty()
            || !self.triggers().is_empty()
    }

    /// Tags attached to this connection across all protocols (R3, R6).
    #[must_use]
    pub fn tags(&self) -> &[String] {
        match self {
            Self::Ssh(host) => host.tags(),
            Self::Rdp(config) => config.tags(),
            Self::Vnc(config) => config.tags(),
            Self::Serial(config) => config.tags(),
            Self::Telnet(config) => config.tags(),
        }
    }

    /// Whether remote audio playback is enabled on this desktop connection (R8).
    #[must_use]
    pub fn audio(&self) -> bool {
        match self {
            Self::Rdp(config) => config.audio(),
            Self::Vnc(config) => config.audio(),
            Self::Ssh(_) | Self::Serial(_) | Self::Telnet(_) => false,
        }
    }

    /// Whether MCP clients and the built-in AI assistant may use this host (R6).
    #[must_use]
    pub fn allow_mcp(&self) -> bool {
        match self {
            Self::Ssh(host) => host.allow_mcp(),
            Self::Rdp(config) => config.allow_mcp(),
            Self::Vnc(config) => config.allow_mcp(),
            Self::Serial(config) => config.allow_mcp(),
            Self::Telnet(config) => config.allow_mcp(),
        }
    }

    /// Alias of [`Self::allow_mcp`].
    #[must_use]
    pub fn allows_mcp(&self) -> bool {
        self.allow_mcp()
    }

    /// Whether the record uses anything only a format 3 host book can hold (R3, R6, R8).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        match self {
            Self::Ssh(host) => host.needs_format_v3(),
            Self::Rdp(config) => config.needs_format_v3(),
            Self::Vnc(config) => config.needs_format_v3(),
            Self::Serial(config) => config.needs_format_v3(),
            Self::Telnet(config) => config.needs_format_v3(),
        }
    }

    /// The SSH record, when this connection is one.
    ///
    /// Batch targets, SSH imports, forwarding rules and X11 sessions ask for this
    /// and get `None` for every other protocol, which is what keeps those features
    /// off a connection they cannot use.
    #[must_use]
    pub fn as_ssh(&self) -> Option<&HostConfig> {
        match self {
            Self::Ssh(host) => Some(host),
            Self::Rdp(_) | Self::Vnc(_) | Self::Serial(_) | Self::Telnet(_) => None,
        }
    }

    /// Whether this connection is an SSH one.
    #[must_use]
    pub fn is_ssh(&self) -> bool {
        self.protocol().is_ssh()
    }

    /// What a session of this protocol can do (R2, R18, R23).
    #[must_use]
    pub fn capabilities(&self) -> SessionCapabilities {
        SessionCapabilities::of_protocol(self.protocol())
    }

    /// A copy with a fresh identifier, no saved credential and no history (R9).
    ///
    /// A fresh identifier separates history and system-store secrets. Explicit
    /// references to keys and vault credentials must also be removed, since a
    /// user can change the destination before saving the copy.
    #[must_use]
    pub fn duplicated(&self) -> Self {
        let id = HostId::new();
        let mut copy = self.clone().reidentified(id);
        let (proxy, script) = match &mut copy {
            Self::Ssh(host) => {
                host.remember_secret = false;
                host.credential_id = None;
                host.managed_key_id = None;
                host.identity_file = None;
                host.jumps.retain(|jump| *jump != id);
                (host.proxy.as_mut(), Some(&mut host.login_script))
            }
            Self::Rdp(config) => {
                config.remember_secret = false;
                config.credential_id = None;
                (config.proxy.as_mut(), None)
            }
            Self::Vnc(config) => {
                config.remember_secret = false;
                config.credential_id = None;
                (config.proxy.as_mut(), None)
            }
            Self::Serial(config) => (None, Some(&mut config.login_script)),
            Self::Telnet(config) => (config.proxy.as_mut(), Some(&mut config.login_script)),
        };
        if let Some(proxy) = proxy {
            proxy.set_credential_id(None);
        }
        // Skipping a secret step could send later answers at the wrong prompt.
        if let Some(script) = script
            && script.iter().any(|step| step.send().is_secret())
        {
            script.clear();
        }
        copy
    }

    /// The same connection under another identifier.
    ///
    /// A record keeps the identifier the credential store and the workspace know.
    /// Changing protocol therefore means building the new record and giving it the
    /// identifier the old one had, which is what this does; a fresh identifier would
    /// look like a different connection to both.
    #[must_use]
    pub fn reidentified(self, id: HostId) -> Self {
        match self {
            Self::Ssh(mut host) => {
                host.id = id;
                Self::Ssh(host)
            }
            Self::Rdp(mut config) => {
                config.id = id;
                Self::Rdp(config)
            }
            Self::Vnc(mut config) => {
                config.id = id;
                Self::Vnc(config)
            }
            Self::Serial(mut config) => {
                config.id = id;
                Self::Serial(config)
            }
            Self::Telnet(mut config) => {
                config.id = id;
                Self::Telnet(config)
            }
        }
    }

    /// The same connection in another group, or in none.
    ///
    /// Only the grouping changes: the identifier, the endpoint and any credential
    /// reference stay, which is what lets a group rename or a group deletion move a
    /// desktop or serial connection exactly the way it moves a host.
    #[must_use]
    pub fn with_group_path(self, path: Option<GroupPath>) -> Self {
        match self {
            Self::Ssh(mut host) => {
                host.set_group_path(path);
                Self::Ssh(host)
            }
            Self::Rdp(mut config) => {
                config.set_group_path(path);
                Self::Rdp(config)
            }
            Self::Vnc(mut config) => {
                config.set_group_path(path);
                Self::Vnc(config)
            }
            Self::Serial(mut config) => {
                config.set_group_path(path);
                Self::Serial(config)
            }
            Self::Telnet(mut config) => {
                config.set_group_path(path);
                Self::Telnet(config)
            }
        }
    }

    /// Renames the connection.
    ///
    /// # Errors
    ///
    /// Returns the protocol's own refusal for a blank name or an unusable field.
    pub fn set_name(&mut self, name: impl Into<String>) -> Result<(), ConnectionValidationError> {
        let name = name.into();
        match self {
            Self::Ssh(host) => host.set_name(name).map_err(host_error),
            Self::Rdp(config) => config.set_name(name),
            Self::Vnc(config) => config.set_name(name),
            Self::Serial(config) => config.set_name(name),
            Self::Telnet(config) => config.set_name(name),
        }
    }

    /// Whether this connection answers a search phrase (R2).
    ///
    /// Search the same visible details for every protocol, including the group
    /// path and tags. A mixed-protocol group should stay together when searched.
    #[must_use]
    pub fn matches(&self, phrase: &str) -> bool {
        let phrase = phrase.trim().to_lowercase();
        if phrase.is_empty() {
            return true;
        }
        let protocol = self.protocol();
        self.name().to_lowercase().contains(&phrase)
            || protocol.label().to_lowercase().contains(&phrase)
            || protocol.wire_name().contains(&phrase)
            || self.target().to_lowercase().contains(&phrase)
            || self
                .group_text()
                .is_some_and(|path| path.to_lowercase().contains(&phrase))
            || self
                .tags()
                .iter()
                .any(|tag| tag.to_lowercase().contains(&phrase))
    }
}

impl From<HostConfig> for ConnectionRecord {
    fn from(host: HostConfig) -> Self {
        Self::Ssh(host)
    }
}

/// Names the shared refusal for a name the SSH record rejected.
///
/// The SSH record has its own error type because it has more required fields; a
/// caller that switches on protocol should still see one error shape.
fn host_error(error: HostValidationError) -> ConnectionValidationError {
    match error {
        HostValidationError::EmptyName => ConnectionValidationError::EmptyName,
        HostValidationError::EmptyAddress => ConnectionValidationError::EmptyAddress,
        HostValidationError::AddressContainsWhitespace => {
            ConnectionValidationError::AddressContainsWhitespace
        }
        HostValidationError::EmptyUser => ConnectionValidationError::EmptyUser,
        HostValidationError::PortOutOfRange { value } => {
            ConnectionValidationError::PortOutOfRange { value }
        }
        HostValidationError::ProxyConflict => ConnectionValidationError::ProxyConflict,
        HostValidationError::Automation(problem) => ConnectionValidationError::Automation(problem),
        HostValidationError::TagTooLong { max } => ConnectionValidationError::TagTooLong { max },
        HostValidationError::InvalidTag => ConnectionValidationError::InvalidTag,
        HostValidationError::TooManyTags { max } => ConnectionValidationError::TooManyTags { max },
        HostValidationError::NotesTooLong { max } => {
            ConnectionValidationError::NotesTooLong { max }
        }
    }
}

/// Splits the two group spellings the way the SSH record does: a stored path wins.
fn split_group(
    group: Option<String>,
    group_path: Option<GroupPath>,
) -> (Option<String>, Option<GroupPath>) {
    match group_path {
        Some(path) => (None, Some(path)),
        None => (normalize_optional_text(group), None),
    }
}

/// Trims an optional piece of text and turns a blank one into `None`.
fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn connection_name(name: String) -> Result<String, ConnectionValidationError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ConnectionValidationError::EmptyName);
    }
    Ok(trimmed.to_owned())
}

fn connection_address(address: String) -> Result<String, ConnectionValidationError> {
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return Err(ConnectionValidationError::EmptyAddress);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ConnectionValidationError::AddressContainsWhitespace);
    }
    Ok(trimmed.to_owned())
}

fn connection_port(port: u32) -> Result<Port, ConnectionValidationError> {
    Port::new(port).map_err(|_| ConnectionValidationError::PortOutOfRange { value: port })
}

fn connection_user(user: Option<String>) -> Result<Option<String>, ConnectionValidationError> {
    let user = normalize_optional_text(user);
    let unusable = user
        .as_deref()
        .is_some_and(|user| user.chars().any(char::is_whitespace));
    if unusable {
        return Err(ConnectionValidationError::UserContainsWhitespace);
    }
    Ok(user)
}

fn connection_device(device: String) -> Result<String, ConnectionValidationError> {
    let trimmed = device.trim();
    if trimmed.is_empty() {
        return Err(ConnectionValidationError::EmptyDevice);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ConnectionValidationError::DeviceContainsControlCharacter);
    }
    Ok(trimmed.to_owned())
}

fn connection_baud(baud: u32) -> Result<u32, ConnectionValidationError> {
    if !(MIN_SERIAL_BAUD..=MAX_SERIAL_BAUD).contains(&baud) {
        return Err(ConnectionValidationError::BaudOutOfRange { value: baud });
    }
    Ok(baud)
}

fn connection_data_bits(data_bits: u8) -> Result<u8, ConnectionValidationError> {
    if !(MIN_SERIAL_DATA_BITS..=MAX_SERIAL_DATA_BITS).contains(&data_bits) {
        return Err(ConnectionValidationError::DataBitsOutOfRange { value: data_bits });
    }
    Ok(data_bits)
}

fn validate_serial_framing(
    data_bits: u8,
    stop_bits: SerialStopBits,
) -> Result<(), ConnectionValidationError> {
    if data_bits == MIN_SERIAL_DATA_BITS && stop_bits == SerialStopBits::Two {
        return Err(ConnectionValidationError::InvalidSerialFraming);
    }
    Ok(())
}

/// Why a jump chain cannot be used, limited to the hop that is wrong.
///
/// The host records themselves stay loaded. A fault names the host a person can
/// edit and the change that makes the chain usable; it does not mean a connection
/// was attempted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JumpFault {
    /// The host being connected is not in the saved set.
    #[error("{message}")]
    UnknownHost {
        /// The id that was asked for.
        host: HostId,
        /// What to do next. Never includes a secret.
        message: String,
    },
    /// One hop points at a host that is not saved.
    #[error("{message}")]
    MissingHop {
        /// The host whose jump list contains the bad reference.
        host: HostId,
        /// Zero-based position of the bad hop in that host's list.
        index: usize,
        /// The id that is not saved.
        missing: HostId,
        /// What to do next. Never includes a secret.
        message: String,
    },
    /// Following the chain returns to a host already on the path.
    #[error("{message}")]
    Cycle {
        /// The loop, with the first host repeated at the end.
        path: Vec<HostId>,
        /// What to do next. Never includes a secret.
        message: String,
    },
}

impl JumpFault {
    /// The explanation a person can act on.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::UnknownHost { message, .. }
            | Self::MissingHop { message, .. }
            | Self::Cycle { message, .. } => message,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    White,
    Gray,
    Black,
}

fn index_hosts(hosts: &[HostConfig]) -> HashMap<HostId, &HostConfig> {
    hosts.iter().map(|host| (host.id(), host)).collect()
}

fn host_label(id: HostId, hosts: &HashMap<HostId, &HostConfig>) -> String {
    match hosts.get(&id) {
        Some(host) => format!("\"{}\" ({id})", host.name()),
        None => id.to_string(),
    }
}

/// Where an effective host field value came from in the three-layer hierarchy
/// (host explicit setting -> nearest ancestor group -> global default) (R5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldSource {
    /// Explicitly configured on the host record itself.
    Host,
    /// Inherited from the named group (the nearest ancestor specifying this field).
    Group(GroupPath),
    /// Resolved from the application-wide global defaults.
    Global,
}

/// Application-wide defaults forming the third layer of host resolution (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalHostDefaults {
    /// Global keepalive and connect-timeout defaults.
    pub connection: ConnectionDefaults,
    /// Global SSH transport security profile default.
    pub security_profile: SshSecurityProfile,
    /// Global SSH automatic reconnect policy default.
    pub auto_reconnect: AutoReconnectConfig,
}

/// Deterministic three-layer resolution of a host's inheritable settings together with
/// per-field provenance (R5).
///
/// Priority order for every field:
/// 1. Host explicit override
/// 2. Nearest ancestor group (walking `GroupPath` from deepest to top-level)
/// 3. Global default (for fields that carry one)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveHost {
    /// Effective login user, or `None` if neither the host nor any ancestor group sets one.
    pub user: Option<String>,
    /// Where [`Self::user`] came from.
    pub user_source: Option<FieldSource>,
    /// Effective authentication method kind.
    pub auth: Option<AuthMethodKind>,
    /// Where [`Self::auth`] came from.
    pub auth_source: Option<FieldSource>,
    /// Effective Vault managed key identifier (filtered for compatibility with [`Self::auth`]).
    pub managed_key_id: Option<KeyId>,
    /// Where [`Self::managed_key_id`] came from.
    pub managed_key_source: Option<FieldSource>,
    /// Effective Vault shared credential identifier (filtered for compatibility with [`Self::auth`]).
    pub credential_id: Option<CredentialId>,
    /// Where [`Self::credential_id`] came from.
    pub credential_source: Option<FieldSource>,
    /// Effective private key file path (filtered for compatibility with [`Self::auth`]).
    pub identity_file: Option<String>,
    /// Where [`Self::identity_file`] came from.
    pub identity_file_source: Option<FieldSource>,
    /// Effective jump chain in dial order.
    pub jumps: Vec<HostId>,
    /// Where [`Self::jumps`] came from (`None` when no layer configured jumps).
    pub jumps_source: Option<FieldSource>,
    /// Effective proxy server (mutually exclusive with [`Self::proxy_command`]).
    pub proxy: Option<ProxyConfig>,
    /// Where [`Self::proxy`] came from.
    pub proxy_source: Option<FieldSource>,
    /// Effective ProxyCommand template (mutually exclusive with [`Self::proxy`]).
    pub proxy_command: Option<String>,
    /// Where [`Self::proxy_command`] came from.
    pub proxy_command_source: Option<FieldSource>,
    /// Combined host + group connection overrides (before applying global defaults).
    pub connection: Option<HostConnection>,
    /// Final resolved keepalive and connect-timeout policy.
    pub connection_policy: ConnectionPolicy,
    /// Highest-priority layer contributing to [`Self::connection_policy`].
    pub connection_source: FieldSource,
    /// Provenance of keepalive interval.
    pub keepalive_interval_source: FieldSource,
    /// Provenance of keepalive max misses.
    pub keepalive_max_misses_source: FieldSource,
    /// Provenance of connect timeout.
    pub connect_timeout_source: FieldSource,
    /// Effective SSH transport security profile.
    pub security_profile: SshSecurityProfile,
    /// Where [`Self::security_profile`] came from.
    pub security_profile_source: FieldSource,
    /// Effective automatic reconnect configuration (normalized).
    pub auto_reconnect: AutoReconnectConfig,
    /// Where [`Self::auto_reconnect`] came from.
    pub auto_reconnect_source: FieldSource,
    /// Effective tab/session accent color inherited from the group hierarchy.
    pub accent_color: Option<TabAccent>,
    /// Where [`Self::accent_color`] came from.
    pub accent_color_source: Option<FieldSource>,
}

impl EffectiveHost {
    /// Materializes this resolved configuration onto a copy of `host` so downstream
    /// dialers (`ChainRequest`, `RemotePanel`, `stored_auth`) see the effective values
    /// without needing to walk the group hierarchy themselves.
    ///
    /// Global-only fields (`security_profile`, `auto_reconnect`) stay `None` on the
    /// materialized record when they came from [`FieldSource::Global`] so a caller
    /// attaching its own global preferences later still takes effect.
    ///
    /// # Errors
    ///
    /// Returns [`HostValidationError::EmptyUser`] when neither the host nor any ancestor
    /// group defines a login user.
    pub fn apply_to(&self, host: &HostConfig) -> Result<HostConfig, HostValidationError> {
        let user = self
            .user
            .as_deref()
            .filter(|user| !user.trim().is_empty())
            .ok_or(HostValidationError::EmptyUser)?;
        let mut resolved = host.clone();
        resolved.user = user.to_owned();
        resolved.auth = self.auth;
        resolved.managed_key_id = self.managed_key_id;
        resolved.credential_id = self.credential_id;
        resolved.identity_file.clone_from(&self.identity_file);
        resolved.remember_secret = host.remember_secret
            && self
                .auth
                .is_some_and(AuthMethodKind::supports_remembered_secret);
        resolved.jumps.clone_from(&self.jumps);
        resolved.proxy.clone_from(&self.proxy);
        resolved.proxy_command.clone_from(&self.proxy_command);
        resolved.connection = self.connection.filter(|connection| !connection.is_empty());
        resolved.security_profile =
            (self.security_profile_source != FieldSource::Global).then_some(self.security_profile);
        resolved.auto_reconnect = (self.auto_reconnect_source != FieldSource::Global)
            .then_some(self.auto_reconnect.normalized());
        Ok(resolved)
    }
}

/// Resolves the effective settings for `host` by combining:
/// 1. `host`'s explicit fields,
/// 2. `groups` defaults walked from `host.group_path()` up to the top-level ancestor,
/// 3. `global` defaults.
#[must_use]
pub fn resolve_effective_host(
    host: &HostConfig,
    groups: &GroupBook,
    global: GlobalHostDefaults,
) -> EffectiveHost {
    let ancestors: Vec<(GroupPath, &GroupDefaults)> = host
        .group_path()
        .map(|path| {
            path.ancestors()
                .into_iter()
                .filter_map(|ancestor| {
                    groups
                        .defaults_for(&ancestor)
                        .map(|defaults| (ancestor, defaults))
                })
                .collect()
        })
        .unwrap_or_default();

    resolve_layers(Some(host), &ancestors, global)
}

/// Resolves the inherited defaults for a group path (walking `path` up to its
/// top-level ancestor, then `global`), useful for host-form placeholders before a
/// host exists or for previewing what a subgroup inherits (R5).
#[must_use]
pub fn resolve_group_defaults(
    path: &GroupPath,
    groups: &GroupBook,
    global: GlobalHostDefaults,
) -> EffectiveHost {
    let ancestors: Vec<(GroupPath, &GroupDefaults)> = path
        .ancestors()
        .into_iter()
        .filter_map(|ancestor| {
            groups
                .defaults_for(&ancestor)
                .map(|defaults| (ancestor, defaults))
        })
        .collect();
    resolve_layers(None, &ancestors, global)
}

#[allow(clippy::too_many_lines)]
fn resolve_layers(
    host: Option<&HostConfig>,
    ancestors: &[(GroupPath, &GroupDefaults)],
    global: GlobalHostDefaults,
) -> EffectiveHost {
    // 1. User
    let (user, user_source) = host
        .and_then(HostConfig::explicit_user)
        .map(|u| (Some(u.to_owned()), Some(FieldSource::Host)))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .user()
                    .map(|u| (Some(u.to_owned()), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    // 2. Auth + credentials/keys (respecting method compatibility)
    let (mut auth, mut auth_source) = host
        .and_then(HostConfig::auth)
        .map(|a| (Some(a), Some(FieldSource::Host)))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .auth()
                    .map(|a| (Some(a), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    let (raw_key, raw_key_source) = host
        .and_then(HostConfig::managed_key_id)
        .map(|id| (Some(id), Some(FieldSource::Host)))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .managed_key_id()
                    .map(|id| (Some(id), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    // A host explicitly configured for Password/Auto with a remembered per-host
    // secret (and no explicit Vault credential_id) uses its own stored password
    // rather than inheriting a group shared credential.
    let host_uses_own_secret = host.is_some_and(|h| {
        h.credential_id().is_none()
            && h.remembers_secret()
            && matches!(
                h.auth(),
                Some(AuthMethodKind::Password | AuthMethodKind::Auto)
            )
    });
    let (raw_cred, raw_cred_source) = host
        .and_then(HostConfig::credential_id)
        .map(|id| (Some(id), Some(FieldSource::Host)))
        .or_else(|| {
            if host_uses_own_secret {
                return None;
            }
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .credential_id()
                    .map(|id| (Some(id), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    let (raw_identity, raw_identity_source) = host
        .and_then(HostConfig::identity_file)
        .map(|p| (Some(p.to_owned()), Some(FieldSource::Host)))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .identity_file()
                    .map(|p| (Some(p.to_owned()), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    // When no layer states `auth`, infer it from the closest credential/key layer
    // (`Host` > deeper `Group` > shallower `Group`), breaking ties on the same layer
    // deterministically (ManagedKey > Password > KeyFile).
    if auth.is_none() {
        let candidates = [
            raw_key
                .and(raw_key_source.as_ref())
                .map(|src| (src, AuthMethodKind::ManagedKey, 2u8)),
            raw_cred
                .and(raw_cred_source.as_ref())
                .map(|src| (src, AuthMethodKind::Password, 1u8)),
            raw_identity
                .as_ref()
                .and(raw_identity_source.as_ref())
                .map(|src| (src, AuthMethodKind::KeyFile, 0u8)),
        ];
        if let Some((src, kind, _)) = candidates
            .into_iter()
            .flatten()
            .max_by_key(|(src, _, tie_breaker)| (source_specificity(src), *tie_breaker))
        {
            auth = Some(kind);
            auth_source = Some(src.clone());
        }
    }

    let (managed_key_id, managed_key_source) =
        if auth.is_none_or(AuthMethodKind::supports_managed_key) {
            (raw_key, raw_key_source)
        } else {
            (None, None)
        };
    let (credential_id, credential_source) = if auth
        .is_none_or(|kind| matches!(kind, AuthMethodKind::Password | AuthMethodKind::Auto))
    {
        (raw_cred, raw_cred_source)
    } else {
        (None, None)
    };
    let (identity_file, identity_file_source) = if auth.is_none_or(|kind| {
        matches!(
            kind,
            AuthMethodKind::KeyFile | AuthMethodKind::EncryptedKeyFile | AuthMethodKind::Auto
        )
    }) {
        (raw_identity, raw_identity_source)
    } else {
        (None, None)
    };

    // 3. Jumps
    let (jumps, jumps_source) = if let Some(host) = host
        && !host.jumps().is_empty()
    {
        (host.jumps().to_vec(), Some(FieldSource::Host))
    } else if let Some((path, jumps)) = ancestors
        .iter()
        .find_map(|(path, defaults)| defaults.jumps().map(|jumps| (path, jumps)))
    {
        (jumps.to_vec(), Some(FieldSource::Group(path.clone())))
    } else {
        (Vec::new(), None)
    };

    // 4. Proxy / ProxyCommand (mutually exclusive first-hop transport: nearest layer wins)
    let (proxy, proxy_source, proxy_command, proxy_command_source) = if let Some(host) = host
        && let Some(p) = host.proxy()
    {
        (Some(p.clone()), Some(FieldSource::Host), None, None)
    } else if let Some(host) = host
        && let Some(cmd) = host.proxy_command()
    {
        (None, None, Some(cmd.to_owned()), Some(FieldSource::Host))
    } else if let Some((path, defaults)) = ancestors
        .iter()
        .find(|(_, defaults)| defaults.proxy().is_some() || defaults.proxy_command().is_some())
    {
        if let Some(p) = defaults.proxy() {
            (
                Some(p.clone()),
                Some(FieldSource::Group(path.clone())),
                None,
                None,
            )
        } else {
            (
                None,
                None,
                defaults.proxy_command().map(str::to_owned),
                Some(FieldSource::Group(path.clone())),
            )
        }
    } else {
        (None, None, None, None)
    };

    // 5. Connection (field-by-field merge across Host -> Ancestors -> Global)
    let mut keepalive_interval: Option<u32> = None;
    let mut keepalive_interval_source = FieldSource::Global;
    let mut keepalive_max_misses: Option<u32> = None;
    let mut keepalive_max_misses_source = FieldSource::Global;
    let mut connect_timeout: Option<u32> = None;
    let mut connect_timeout_source = FieldSource::Global;
    let mut connection_source = FieldSource::Global;

    if let Some(conn) = host.and_then(HostConfig::connection) {
        if let Some(v) = conn.keepalive_interval_secs() {
            keepalive_interval = Some(v);
            keepalive_interval_source = FieldSource::Host;
        }
        if let Some(v) = conn.keepalive_max_misses() {
            keepalive_max_misses = Some(v);
            keepalive_max_misses_source = FieldSource::Host;
        }
        if let Some(v) = conn.connect_timeout_secs() {
            connect_timeout = Some(v);
            connect_timeout_source = FieldSource::Host;
        }
        if !conn.is_empty() {
            connection_source = FieldSource::Host;
        }
    }
    for (path, defaults) in ancestors {
        let Some(conn) = defaults.connection() else {
            continue;
        };
        let mut contributed = false;
        if keepalive_interval.is_none()
            && let Some(v) = conn.keepalive_interval_secs()
        {
            keepalive_interval = Some(v);
            keepalive_interval_source = FieldSource::Group(path.clone());
            contributed = true;
        }
        if keepalive_max_misses.is_none()
            && let Some(v) = conn.keepalive_max_misses()
        {
            keepalive_max_misses = Some(v);
            keepalive_max_misses_source = FieldSource::Group(path.clone());
            contributed = true;
        }
        if connect_timeout.is_none()
            && let Some(v) = conn.connect_timeout_secs()
        {
            connect_timeout = Some(v);
            connect_timeout_source = FieldSource::Group(path.clone());
            contributed = true;
        }
        if contributed && connection_source == FieldSource::Global {
            connection_source = FieldSource::Group(path.clone());
        }
    }
    let combined_connection =
        HostConnection::new(keepalive_interval, keepalive_max_misses, connect_timeout)
            .ok()
            .filter(|conn| !conn.is_empty());
    let connection_policy = global.connection.policy_for(combined_connection);

    // 6. Security profile
    let (security_profile, security_profile_source) = host
        .and_then(HostConfig::security_profile)
        .map(|p| (p, FieldSource::Host))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .security_profile()
                    .map(|p| (p, FieldSource::Group(path.clone())))
            })
        })
        .unwrap_or((global.security_profile, FieldSource::Global));

    // 7. Auto reconnect
    let (auto_reconnect, auto_reconnect_source) = host
        .and_then(HostConfig::auto_reconnect)
        .map(|c| (c.normalized(), FieldSource::Host))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .auto_reconnect()
                    .map(|c| (c.normalized(), FieldSource::Group(path.clone())))
            })
        })
        .unwrap_or((global.auto_reconnect.normalized(), FieldSource::Global));

    // 8. Accent color: the host's own colour wins over the group hierarchy.
    let (accent_color, accent_color_source) = host
        .and_then(HostConfig::color)
        .map(|c| (Some(c), Some(FieldSource::Host)))
        .or_else(|| {
            ancestors.iter().find_map(|(path, defaults)| {
                defaults
                    .accent_color()
                    .map(|c| (Some(c), Some(FieldSource::Group(path.clone()))))
            })
        })
        .unwrap_or((None, None));

    EffectiveHost {
        user,
        user_source,
        auth,
        auth_source,
        managed_key_id,
        managed_key_source,
        credential_id,
        credential_source,
        identity_file,
        identity_file_source,
        jumps,
        jumps_source,
        proxy,
        proxy_source,
        proxy_command,
        proxy_command_source,
        connection: combined_connection,
        connection_policy,
        connection_source,
        keepalive_interval_source,
        keepalive_max_misses_source,
        connect_timeout_source,
        security_profile,
        security_profile_source,
        auto_reconnect,
        auto_reconnect_source,
        accent_color,
        accent_color_source,
    }
}

/// Effective jump chain for `host` after applying nearest ancestor group defaults (R5).
#[must_use]
pub fn effective_jumps(host: &HostConfig, groups: &GroupBook) -> Vec<HostId> {
    if !host.jumps().is_empty() {
        return host.jumps().to_vec();
    }
    if let Some(path) = host.group_path() {
        for ancestor in path.ancestors() {
            if let Some(jumps) = groups
                .defaults_for(&ancestor)
                .and_then(GroupDefaults::jumps)
            {
                return jumps.to_vec();
            }
        }
    }
    Vec::new()
}

/// Every direct jump problem in `hosts`.
///
/// A missing hop is reported on the host that names it. A cycle is reported
/// once, as the loop itself. Hosts that are not part of either stay out of the
/// list, and the records are not modified.
#[must_use]
pub fn jump_faults(hosts: &[HostConfig]) -> Vec<JumpFault> {
    jump_faults_with_groups(hosts, &GroupBook::new())
}

/// Every jump problem in `hosts`, including jump chains inherited from `groups` (R5).
#[must_use]
pub fn jump_faults_with_groups(hosts: &[HostConfig], groups: &GroupBook) -> Vec<JumpFault> {
    let by_id = index_hosts(hosts);
    let mut faults = Vec::new();
    let mut color: HashMap<HostId, Visit> = HashMap::new();
    let mut stack = Vec::new();
    for host in hosts {
        if color.get(&host.id()).copied().unwrap_or(Visit::White) == Visit::White {
            trace_jumps(
                host.id(),
                &by_id,
                groups,
                &mut color,
                &mut stack,
                &mut faults,
            );
        }
    }
    faults
}

/// The first jump problem on the way to `target`, if connecting it would be invalid.
///
/// `None` means the chain resolves. This does not open a socket or a process.
#[must_use]
pub fn connection_jump_fault(hosts: &[HostConfig], target: HostId) -> Option<JumpFault> {
    connection_jump_fault_with_groups(hosts, &GroupBook::new(), target)
}

/// The first jump problem on the way to `target`, resolving inherited group jump
/// defaults from `groups` (R5).
#[must_use]
pub fn connection_jump_fault_with_groups(
    hosts: &[HostConfig],
    groups: &GroupBook,
    target: HostId,
) -> Option<JumpFault> {
    let by_id = index_hosts(hosts);
    let mut stack = Vec::new();
    follow(target, target, &by_id, groups, &mut stack).err()
}

/// Priority key for comparing how close a [`FieldSource`] is to the target host:
/// `Host` > deeper `Group` > shallower `Group` > `Global`.
fn source_specificity(source: &FieldSource) -> (u8, usize) {
    match source {
        FieldSource::Host => (2, usize::MAX),
        FieldSource::Group(path) => (1, path.depth()),
        FieldSource::Global => (0, 0),
    }
}

/// Validates that saving `groups` introduces no missing jump hop or cycle for `path`'s
/// own jump list or for any host whose effective jump chain inherits through `path` (R5).
///
/// Unrelated hosts (and hosts with their own explicit jump list or a closer subgroup
/// jump override) are intentionally left out so pre-existing broken hops elsewhere in
/// the book never block editing unrelated groups or clearing bad group jumps.
///
/// # Errors
///
/// Returns the first [`JumpFault`] found (either a missing/broken jump hop referenced
/// directly by `path`'s defaults or a missing hop / cycle on an affected host).
pub fn validate_group_jumps(
    hosts: &[HostConfig],
    groups: &GroupBook,
    path: &GroupPath,
) -> Result<(), JumpFault> {
    let by_id = index_hosts(hosts);
    if let Some(jumps) = groups.defaults_for(path).and_then(GroupDefaults::jumps) {
        for (index, hop) in jumps.iter().enumerate() {
            if !by_id.contains_key(hop) {
                let hop_number = index + 1;
                return Err(JumpFault::MissingHop {
                    host: *hop,
                    index,
                    missing: *hop,
                    message: format!(
                        "Group \"{path}\" jump {hop_number} references host {hop}, which is not saved. Remove that hop or choose a saved host."
                    ),
                });
            }
            let mut stack = Vec::new();
            follow(*hop, *hop, &by_id, groups, &mut stack)?;
        }
    }
    for host in hosts {
        if !host_inherits_jumps_through(host, groups, path) {
            continue;
        }
        let mut stack = Vec::new();
        follow(host.id(), host.id(), &by_id, groups, &mut stack)?;
    }
    Ok(())
}

/// Whether `host`'s effective jump chain flows through `path` (not shadowed by an
/// explicit host jump list or by a closer subgroup between `host` and `path`).
fn host_inherits_jumps_through(host: &HostConfig, groups: &GroupBook, path: &GroupPath) -> bool {
    if !host.jumps().is_empty() {
        return false;
    }
    let Some(host_path) = host.group_path() else {
        return false;
    };
    if !host_path.starts_with(path) {
        return false;
    }
    for ancestor in host_path.ancestors() {
        if ancestor == *path {
            return true;
        }
        if groups
            .defaults_for(&ancestor)
            .and_then(GroupDefaults::jumps)
            .is_some()
        {
            return false;
        }
    }
    false
}

fn trace_jumps(
    id: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
    groups: &GroupBook,
    color: &mut HashMap<HostId, Visit>,
    stack: &mut Vec<HostId>,
    faults: &mut Vec<JumpFault>,
) {
    color.insert(id, Visit::Gray);
    stack.push(id);
    if let Some(host) = by_id.get(&id) {
        for (index, hop) in effective_jumps(host, groups).into_iter().enumerate() {
            if !by_id.contains_key(&hop) {
                faults.push(missing_hop(id, id, index, hop, by_id));
                continue;
            }
            match color.get(&hop).copied().unwrap_or(Visit::White) {
                Visit::Gray => {
                    let start = stack.iter().position(|item| *item == hop).unwrap_or(0);
                    let mut path = stack[start..].to_vec();
                    path.push(hop);
                    faults.push(cycle_fault(id, &path, by_id));
                }
                Visit::White => trace_jumps(hop, by_id, groups, color, stack, faults),
                Visit::Black => {}
            }
        }
    }
    stack.pop();
    color.insert(id, Visit::Black);
}

fn follow(
    origin: HostId,
    current: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
    groups: &GroupBook,
    stack: &mut Vec<HostId>,
) -> Result<(), JumpFault> {
    if let Some(start) = stack.iter().position(|id| *id == current) {
        let mut path = stack[start..].to_vec();
        path.push(current);
        return Err(cycle_fault(origin, &path, by_id));
    }
    let Some(host) = by_id.get(&current) else {
        return Err(if stack.is_empty() {
            JumpFault::UnknownHost {
                host: current,
                message: format!(
                    "Host {current} is not saved, so it cannot be connected. Choose a saved host. Nothing was connected."
                ),
            }
        } else {
            missing_hop(origin, *stack.last().unwrap_or(&current), 0, current, by_id)
        });
    };
    stack.push(current);
    for (index, hop) in effective_jumps(host, groups).into_iter().enumerate() {
        if !by_id.contains_key(&hop) {
            return Err(missing_hop(origin, current, index, hop, by_id));
        }
        follow(origin, hop, by_id, groups, stack)?;
    }
    stack.pop();
    Ok(())
}

fn missing_hop(
    origin: HostId,
    owner: HostId,
    index: usize,
    missing: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
) -> JumpFault {
    let hop_number = index + 1;
    let owner_label = host_label(owner, by_id);
    let message = if origin == owner {
        format!(
            "{owner_label} jump {hop_number} references host {missing}, which is not saved. Remove that hop or restore the host before connecting. Nothing was connected."
        )
    } else {
        format!(
            "{} cannot be connected because {owner_label} jump {hop_number} references host {missing}, which is not saved. Remove that hop or restore the host. Nothing was connected.",
            host_label(origin, by_id)
        )
    };
    JumpFault::MissingHop {
        host: owner,
        index,
        missing,
        message,
    }
}

fn cycle_fault(origin: HostId, path: &[HostId], by_id: &HashMap<HostId, &HostConfig>) -> JumpFault {
    let rendered = path
        .iter()
        .map(|id| host_label(*id, by_id))
        .collect::<Vec<_>>()
        .join(" -> ");
    let origin_label = host_label(origin, by_id);
    let message = if path.contains(&origin) {
        format!(
            "Jump chain loops: {rendered}. Remove the hop that returns to an earlier host before connecting. Nothing was connected."
        )
    } else {
        format!(
            "{origin_label} cannot be connected because the jump chain loops: {rendered}. Remove the hop that returns to an earlier host. Nothing was connected."
        )
    };
    JumpFault::Cycle {
        path: path.to_vec(),
        message,
    }
}
#[cfg(test)]
mod sign_in_tests {
    use super::*;

    fn host() -> HostConfig {
        HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("valid")
    }

    #[test]
    fn changing_the_sign_in_method_drops_what_the_new_one_does_not_use() {
        use AuthMethodKind::{Agent, Auto, EncryptedKeyFile, KeyFile, ManagedKey, Password};
        // (new method, keeps the remembered-secret flag, keeps the application key)
        for (method, keeps_secret, keeps_key) in [
            (Some(Auto), true, true),
            (Some(Password), true, false),
            (Some(EncryptedKeyFile), true, false),
            (Some(KeyFile), false, false),
            (Some(ManagedKey), false, true),
            (Some(Agent), false, false),
            (None, false, false),
        ] {
            let mut host = host();
            host.set_auth(Some(Auto));
            host.set_remember_secret(true);
            host.set_managed_key_id(Some(KeyId::new()));
            host.set_auth(method);
            assert_eq!(host.remembers_secret(), keeps_secret, "{method:?}: secret");
            assert_eq!(
                host.managed_key_id().is_some(),
                keeps_key,
                "{method:?}: key"
            );
        }

        // Notes and colour are optional, round-trip, reject oversized notes and keep
        // older records readable; a host colour beats a group default (R1).
        let mut labelled = host();
        assert_eq!(labelled.notes(), None);
        assert_eq!(labelled.color(), None);
        assert_eq!(
            labelled.set_notes(Some(" first\nsecond ".to_owned())),
            Ok(())
        );
        assert_eq!(labelled.notes(), Some("first\nsecond"));
        assert_eq!(labelled.set_notes(Some("   ".to_owned())), Ok(()));
        assert_eq!(labelled.notes(), None);
        let too_long = "x".repeat(MAX_HOST_NOTES_CHARS + 1);
        assert_eq!(
            labelled.set_notes(Some(too_long)),
            Err(HostValidationError::NotesTooLong {
                max: MAX_HOST_NOTES_CHARS
            })
        );
        labelled
            .set_notes(Some("line one\nline two".to_owned()))
            .expect("notes within the limit");
        labelled.set_color(Some(TabAccent::Teal));
        assert!(labelled.needs_format_v3());
        let stored = serde_json::to_value(&labelled).expect("encodes");
        assert_eq!(stored["notes"], "line one\nline two");
        assert_eq!(stored["color"], "teal");
        let read: HostConfig = serde_json::from_value(stored).expect("reads");
        assert_eq!(read.notes(), Some("line one\nline two"));
        assert_eq!(read.color(), Some(TabAccent::Teal));
        let old: HostConfig = serde_json::from_value(serde_json::json!({
            "id": HostId::new(),
            "name": "legacy",
            "address": "10.0.0.9",
            "port": 22,
            "user": "ops"
        }))
        .expect("old records read");
        assert_eq!(old.notes(), None);
        assert_eq!(old.color(), None);
        assert_eq!(old.charset(), None);
        assert_eq!(old.backspace_mode(), None);
        assert_eq!(old.delete_mode(), None);
        assert_eq!(old.enter_mode(), None);
        assert_eq!(old.sftp_remote_dir(), None);
        assert!(!old.allow_mcp());
        assert!(!old.allows_mcp());
        assert!(!old.needs_format_v3());
        // Host-level MCP authorization is off by default, omitted when off and
        // round-trips when enabled (R6).
        let mut mcp = host();
        assert!(!mcp.allow_mcp());
        mcp.set_allow_mcp(true);
        assert!(mcp.allow_mcp());
        assert!(mcp.allows_mcp());
        assert!(mcp.needs_format_v3());
        let stored = serde_json::to_value(&mcp).expect("encodes");
        assert_eq!(stored["allow_mcp"], true);
        let read: HostConfig = serde_json::from_value(stored).expect("reads");
        assert!(read.allow_mcp());
        mcp.set_allow_mcp(false);
        assert!(
            !serde_json::to_value(&mcp)
                .expect("encodes")
                .get("allow_mcp")
                .is_some()
        );
        let mut serial_mcp = SerialConfig::new("serial-mcp", "COM4").expect("serial");
        serial_mcp.set_allow_mcp(true);
        assert!(serial_mcp.allow_mcp() && serial_mcp.needs_format_v3());

        // Terminal encoding and key mapping are optional, normalize defaults away and
        // round-trip through the stored record (R2).
        let mut terminal = host();
        terminal.set_charset(Some("GBK"));
        terminal.set_backspace_mode(Some("bs"));
        terminal.set_delete_mode(Some("del"));
        terminal.set_enter_mode(Some("crlf"));
        assert_eq!(terminal.charset(), Some("gbk"));
        assert_eq!(terminal.backspace_mode(), Some("bs"));
        assert_eq!(terminal.delete_mode(), Some("del"));
        assert_eq!(terminal.enter_mode(), Some("crlf"));
        assert!(terminal.needs_format_v3());
        let stored = serde_json::to_value(&terminal).expect("encodes");
        assert_eq!(stored["charset"], "gbk");
        assert_eq!(stored["backspace_mode"], "bs");
        assert_eq!(stored["delete_mode"], "del");
        assert_eq!(stored["enter_mode"], "crlf");
        let read: HostConfig = serde_json::from_value(stored).expect("reads");
        assert_eq!(read.charset(), Some("gbk"));
        assert_eq!(read.backspace_mode(), Some("bs"));
        assert_eq!(read.delete_mode(), Some("del"));
        assert_eq!(read.enter_mode(), Some("crlf"));
        terminal.set_charset(Some("utf-8"));
        terminal.set_backspace_mode(Some("del"));
        terminal.set_delete_mode(Some("default"));
        terminal.set_enter_mode(Some("cr"));
        assert_eq!(terminal.charset(), None);
        assert_eq!(terminal.backspace_mode(), None);
        assert_eq!(terminal.delete_mode(), None);
        assert_eq!(terminal.enter_mode(), None);
        assert!(!terminal.needs_format_v3());
        // The SFTP start directory is optional, trimmed, clears when blank and
        // round-trips through the record without changing older files (R4).
        terminal.set_sftp_remote_dir(Some("  /srv/releases  "));
        assert_eq!(terminal.sftp_remote_dir(), Some("/srv/releases"));
        assert!(terminal.needs_format_v3());
        let stored = serde_json::to_value(&terminal).expect("encodes");
        assert_eq!(stored["sftp_remote_dir"], "/srv/releases");
        let read: HostConfig = serde_json::from_value(stored).expect("reads");
        assert_eq!(read.sftp_remote_dir(), Some("/srv/releases"));
        terminal.set_sftp_remote_dir(Some("   "));
        assert_eq!(terminal.sftp_remote_dir(), None);
        terminal.set_sftp_remote_dir(Some("/tmp/\nbad"));
        assert_eq!(terminal.sftp_remote_dir(), None);
        assert!(!terminal.needs_format_v3());
        let mut serial = SerialConfig::new("console", "COM3").expect("serial");
        assert!(!serial.receive_lf_as_crlf());
        assert!(!serial.needs_format_v3());
        serial.set_receive_lf_as_crlf(true);
        assert!(serial.receive_lf_as_crlf());
        assert!(serial.needs_format_v3());

        let mut groups = GroupBook::new();
        let prod = GroupPath::parse("Prod").expect("path");
        groups.insert(&prod).expect("group");
        let mut defaults = GroupDefaults::new();
        defaults.set_accent_color(Some(TabAccent::Clay));
        groups
            .set_defaults(&prod, Some(defaults))
            .expect("defaults");
        let mut in_group = host();
        in_group.set_group_path(Some(prod.clone()));
        let effective = resolve_effective_host(&in_group, &groups, GlobalHostDefaults::default());
        assert_eq!(effective.accent_color, Some(TabAccent::Clay));
        assert_eq!(
            effective.accent_color_source,
            Some(FieldSource::Group(prod))
        );
        in_group.set_color(Some(TabAccent::Lime));
        let effective = resolve_effective_host(&in_group, &groups, GlobalHostDefaults::default());
        assert_eq!(effective.accent_color, Some(TabAccent::Lime));
        assert_eq!(effective.accent_color_source, Some(FieldSource::Host));
    }
}

#[cfg(test)]
mod jump_tests {
    use super::*;

    fn named(name: &str) -> HostConfig {
        HostConfig::new(name, "10.0.0.5", 22, "deploy").expect("valid")
    }

    #[test]
    fn a_cycle_and_a_missing_hop_are_local_and_leave_other_hosts_alone() {
        let mut gateway = named("gateway");
        let mut bastion = named("bastion");
        let mut web = named("web");
        let lab = named("lab");
        let missing = HostId::new();
        gateway.set_jumps([bastion.id()]);
        bastion.set_jumps([gateway.id()]);
        web.set_jumps([lab.id(), missing]);

        let hosts = [gateway.clone(), bastion.clone(), web.clone(), lab.clone()];
        let faults = jump_faults(&hosts);
        assert!(
            faults.iter().any(|fault| matches!(
                fault,
                JumpFault::Cycle { path, .. } if path.first() == Some(&gateway.id())
                    && path.contains(&bastion.id())
            )),
            "the loop is named, got {faults:?}"
        );
        assert!(
            faults.iter().any(|fault| matches!(
                fault,
                JumpFault::MissingHop { host, index: 1, missing: id, .. }
                    if *host == web.id() && *id == missing
            )),
            "only web's second hop is missing, got {faults:?}"
        );
        assert!(
            faults
                .iter()
                .all(|fault| !format!("{fault:?}").contains("lab")
                    || matches!(fault, JumpFault::MissingHop { .. })),
            "lab itself is not a broken host"
        );
        let web_fault = connection_jump_fault(&hosts, web.id()).expect("web is blocked");
        assert!(web_fault.message().contains("not saved"));
        assert!(web_fault.message().contains("Remove that hop"));
        assert!(web_fault.message().contains("Nothing was connected"));
        assert!(connection_jump_fault(&hosts, lab.id()).is_none());

        let cycle = connection_jump_fault(&hosts, gateway.id()).expect("gateway loops");
        assert!(cycle.message().contains("loops"));
        assert!(!cycle.message().contains("hunter2"));
        assert!(
            connection_jump_fault(&hosts, HostId::new())
                .expect("unknown")
                .message()
                .contains("Choose a saved host")
        );

        // Three-layer group inheritance, provenance, proxy shadowing, and inherited jump cycles (R5).
        let prod = GroupPath::parse("Prod").expect("path");
        let prod_db = GroupPath::parse("Prod/DB").expect("path");
        let prod_bastions = GroupPath::parse("Prod/Bastions").expect("path");
        let mut groups =
            GroupBook::from_paths([prod.clone(), prod_db.clone(), prod_bastions.clone()])
                .expect("groups");
        let key1 = KeyId::new();
        let bastion1 = HostConfig::new_in_group(
            "bastion-1",
            "10.0.1.1",
            22,
            None::<String>,
            prod_bastions.clone(),
        )
        .expect("bastion");
        let mut db01 =
            HostConfig::new_in_group("db-01", "10.0.2.10", 22, None::<String>, prod_db.clone())
                .expect("db");

        let mut prod_defaults = GroupDefaults::new();
        prod_defaults.set_user(Some("ops")).expect("user");
        prod_defaults.set_auth(Some(AuthMethodKind::ManagedKey));
        prod_defaults.set_managed_key_id(Some(key1));
        prod_defaults
            .set_proxy(Some(
                ProxyConfig::new(crate::proxy::ProxyKind::Socks5, "p1.corp", 1080).expect("proxy"),
            ))
            .expect("proxy");
        prod_defaults.set_connection(Some(
            HostConnection::new(Some(15), None, Some(10)).expect("conn"),
        ));
        prod_defaults.set_security_profile(Some(SshSecurityProfile::StrictPostQuantum));
        prod_defaults.set_accent_color(Some(TabAccent::Teal));
        groups
            .set_defaults(&prod, Some(prod_defaults))
            .expect("set prod");

        let mut db_defaults = GroupDefaults::new();
        db_defaults.set_jumps(Some(vec![bastion1.id()]));
        db_defaults
            .set_proxy_command(Some("nc -X connect proxy:3128 %h %p"))
            .expect("proxy cmd");
        db_defaults.set_connection(Some(
            HostConnection::new(None, Some(5), None).expect("conn"),
        ));
        groups
            .set_defaults(&prod_db, Some(db_defaults))
            .expect("set prod/db");

        let mut bastion_defaults = GroupDefaults::new();
        bastion_defaults.set_jumps(Some(Vec::new()));
        groups
            .set_defaults(&prod_bastions, Some(bastion_defaults))
            .expect("set bastions");

        let global = GlobalHostDefaults {
            connection: ConnectionDefaults::new(30, 3, 20).expect("global"),
            security_profile: SshSecurityProfile::Modern,
            auto_reconnect: AutoReconnectConfig {
                enabled: true,
                max_attempts: 4,
                initial_delay_secs: 3,
                max_delay_secs: 20,
            },
        };
        let eff = resolve_effective_host(&db01, &groups, global);
        assert_eq!(eff.user.as_deref(), Some("ops"));
        assert_eq!(eff.user_source, Some(FieldSource::Group(prod.clone())));
        assert_eq!(eff.auth, Some(AuthMethodKind::ManagedKey));
        assert_eq!(eff.managed_key_id, Some(key1));
        assert_eq!(eff.jumps, vec![bastion1.id()]);
        assert_eq!(eff.jumps_source, Some(FieldSource::Group(prod_db.clone())));
        // Subgroup proxy_command shadows parent group's proxy without ProxyConflict.
        assert!(eff.proxy.is_none());
        assert_eq!(
            eff.proxy_command.as_deref(),
            Some("nc -X connect proxy:3128 %h %p")
        );
        assert_eq!(
            eff.proxy_command_source,
            Some(FieldSource::Group(prod_db.clone()))
        );
        assert_eq!(
            eff.connection_policy.keepalive_interval(),
            Some(std::time::Duration::from_secs(15))
        );
        assert_eq!(eff.connection_policy.keepalive_max(), 5);
        assert_eq!(
            eff.connection_policy.connect_timeout(),
            std::time::Duration::from_secs(10)
        );
        assert_eq!(
            eff.keepalive_interval_source,
            FieldSource::Group(prod.clone())
        );
        assert_eq!(
            eff.keepalive_max_misses_source,
            FieldSource::Group(prod_db.clone())
        );
        assert_eq!(eff.security_profile, SshSecurityProfile::StrictPostQuantum);
        assert!(eff.auto_reconnect.enabled);
        assert_eq!(eff.auto_reconnect_source, FieldSource::Global);
        assert_eq!(eff.accent_color, Some(TabAccent::Teal));

        // Explicit host override overrides ONLY that field.
        db01.set_user("dba").expect("override user");
        let eff_override = resolve_effective_host(&db01, &groups, global);
        assert_eq!(eff_override.user.as_deref(), Some("dba"));
        assert_eq!(eff_override.user_source, Some(FieldSource::Host));
        assert_eq!(eff_override.managed_key_id, Some(key1));
        assert_eq!(eff_override.jumps, vec![bastion1.id()]);

        // Valid group jump graph passes.
        let group_hosts = [bastion1.clone(), db01.clone()];
        assert!(validate_group_jumps(&group_hosts, &groups, &prod_db).is_ok());

        // Self-loop via group default (bastion inside a group jumping through itself) is caught.
        let mut looping_groups = groups.clone();
        let mut self_loop_defaults = GroupDefaults::new();
        self_loop_defaults.set_jumps(Some(vec![bastion1.id()]));
        looping_groups
            .set_defaults(&prod_bastions, Some(self_loop_defaults))
            .expect("set loop");
        assert!(matches!(
            connection_jump_fault_with_groups(&group_hosts, &looping_groups, db01.id()),
            Some(JumpFault::Cycle { .. })
        ));
        assert!(matches!(
            validate_group_jumps(&group_hosts, &looping_groups, &prod_bastions),
            Err(JumpFault::Cycle { .. })
        ));

        // Cross-group cycle (Group A -> host_b in Group B -> host_a in Group A) is caught.
        let ga = GroupPath::parse("A").expect("a");
        let gb = GroupPath::parse("B").expect("b");
        let mut ab_groups = GroupBook::from_paths([ga.clone(), gb.clone()]).expect("ab");
        let ha = HostConfig::new_in_group("ha", "10.1.0.1", 22, Some("u"), ga.clone()).unwrap();
        let hb = HostConfig::new_in_group("hb", "10.1.0.2", 22, Some("u"), gb.clone()).unwrap();
        let mut da = GroupDefaults::new();
        da.set_jumps(Some(vec![hb.id()]));
        let mut db_g = GroupDefaults::new();
        db_g.set_jumps(Some(vec![ha.id()]));
        ab_groups.set_defaults(&ga, Some(da)).unwrap();
        ab_groups.set_defaults(&gb, Some(db_g)).unwrap();
        assert!(matches!(
            validate_group_jumps(&[ha, hb], &ab_groups, &ga),
            Err(JumpFault::Cycle { .. })
        ));

        // Scoped validate_group_jumps: unrelated broken hosts (and hosts inside the
        // group with their own explicit jumps) must not block saving or clearing defaults.
        let mut unrelated_broken = named("unrelated-broken");
        unrelated_broken.set_jumps([HostId::new()]);
        let mut explicit_in_group = HostConfig::new_in_group(
            "explicit-in-prod",
            "10.0.2.50",
            22,
            Some("ops"),
            prod_db.clone(),
        )
        .expect("host");
        explicit_in_group.set_jumps([HostId::new()]);
        let mixed_hosts = [
            bastion1.clone(),
            db01.clone(),
            unrelated_broken.clone(),
            explicit_in_group.clone(),
        ];
        assert!(
            validate_group_jumps(&mixed_hosts, &groups, &prod_db).is_ok(),
            "unrelated or explicit-override broken hops must not block saving Prod/DB"
        );
        // Clearing a broken jump on Prod/DB succeeds even with unrelated broken hosts.
        let mut cleared_groups = groups.clone();
        cleared_groups
            .set_defaults(&prod_db, None)
            .expect("clear prod/db");
        assert!(validate_group_jumps(&mixed_hosts, &cleared_groups, &prod_db).is_ok());
        // Direct missing hop on an empty group (no hosts) is still rejected.
        let empty_group = GroupPath::parse("Empty").expect("empty");
        let mut empty_groups = GroupBook::from_paths([empty_group.clone()]).expect("tree");
        let mut bad_empty = GroupDefaults::new();
        bad_empty.set_jumps(Some(vec![HostId::new()]));
        empty_groups
            .set_defaults(&empty_group, Some(bad_empty))
            .expect("set");
        assert!(matches!(
            validate_group_jumps(&mixed_hosts, &empty_groups, &empty_group),
            Err(JumpFault::MissingHop { .. })
        ));

        // Implicit auth inference prefers nearest FieldSource depth over fixed type order,
        // and explicit host Password + remember_secret never inherits group credential_id.
        let cred1 = CredentialId::new();
        let mut auth_groups = GroupBook::from_paths([prod.clone(), prod_db.clone()]).expect("tree");
        let mut parent_key_only = GroupDefaults::new();
        parent_key_only.set_managed_key_id(Some(key1));
        auth_groups
            .set_defaults(&prod, Some(parent_key_only))
            .expect("parent key");
        let mut child_cred_only = GroupDefaults::new();
        child_cred_only.set_credential_id(Some(cred1));
        auth_groups
            .set_defaults(&prod_db, Some(child_cred_only))
            .expect("child cred");

        let plain_db =
            HostConfig::new_in_group("plain-db", "10.0.2.11", 22, Some("ops"), prod_db.clone())
                .expect("host");
        let eff_child = resolve_effective_host(&plain_db, &auth_groups, global);
        assert_eq!(eff_child.auth, Some(AuthMethodKind::Password));
        assert_eq!(
            eff_child.auth_source,
            Some(FieldSource::Group(prod_db.clone()))
        );
        assert_eq!(eff_child.credential_id, Some(cred1));
        assert_eq!(eff_child.managed_key_id, None);

        let mut host_ident_only =
            HostConfig::new_in_group("ident-db", "10.0.2.12", 22, Some("ops"), prod_db.clone())
                .expect("host");
        host_ident_only.set_identity_file(Some("/keys/local_ed25519"));
        let eff_ident = resolve_effective_host(&host_ident_only, &auth_groups, global);
        assert_eq!(eff_ident.auth, Some(AuthMethodKind::KeyFile));
        assert_eq!(eff_ident.auth_source, Some(FieldSource::Host));
        assert_eq!(
            eff_ident.identity_file.as_deref(),
            Some("/keys/local_ed25519")
        );
        assert_eq!(eff_ident.managed_key_id, None);
        assert_eq!(eff_ident.credential_id, None);

        let mut host_own_pw =
            HostConfig::new_in_group("pw-db", "10.0.2.13", 22, Some("ops"), prod_db.clone())
                .expect("host");
        host_own_pw.set_auth(Some(AuthMethodKind::Password));
        host_own_pw.set_remember_secret(true);
        let eff_own_pw = resolve_effective_host(&host_own_pw, &auth_groups, global);
        assert_eq!(eff_own_pw.auth, Some(AuthMethodKind::Password));
        assert_eq!(
            eff_own_pw.credential_id, None,
            "host with Password + remember_secret must not inherit group credential_id"
        );
        assert_eq!(eff_own_pw.credential_source, None);

        let mut host_inherit_pw =
            HostConfig::new_in_group("pw-inherit", "10.0.2.14", 22, Some("ops"), prod_db)
                .expect("host");
        host_inherit_pw.set_auth(Some(AuthMethodKind::Password));
        let eff_inherit_pw = resolve_effective_host(&host_inherit_pw, &auth_groups, global);
        assert_eq!(eff_inherit_pw.credential_id, Some(cred1));
    }
}
#[cfg(test)]
mod connection_tests {
    use super::*;
    use crate::session::Capability;
    use serde_json::{Value, json};

    fn ssh(name: &str, address: &str) -> HostConfig {
        HostConfig::new(name, address, 22, "deploy").expect("a valid SSH host")
    }

    /// One record of every protocol, with only the fields its first build wrote.
    fn first_records() -> [(&'static str, Value); 5] {
        let record = |mut value: Value| {
            value["id"] = json!(HostId::new());
            value["name"] = json!("prod");
            value
        };
        [
            (
                "ssh",
                record(json!({"protocol": "ssh", "address": "10.0.0.5", "port": 22,
                    "user": "deploy", "group": null})),
            ),
            (
                "rdp",
                record(
                    json!({"protocol": "rdp", "address": "10.0.0.9", "port": 3389,
                    "user": "alice"}),
                ),
            ),
            (
                "vnc",
                record(json!({"protocol": "vnc", "address": "10.0.0.7", "port": 5900})),
            ),
            (
                "serial",
                serde_json::to_value(ConnectionRecord::Serial(
                    SerialConfig::new("prod", "COM3").expect("valid"),
                ))
                .expect("encodes"),
            ),
            (
                "telnet",
                record(json!({"protocol": "telnet", "address": "10.0.0.1", "port": 23})),
            ),
        ]
    }

    #[test]
    fn a_record_from_an_older_build_reads_and_is_written_back_unchanged() {
        for (protocol, old) in first_records() {
            let read: ConnectionRecord = serde_json::from_value(old.clone())
                .unwrap_or_else(|error| panic!("an old {protocol} record reads: {error}"));
            assert_eq!(read.protocol().wire_name(), protocol);
            assert_eq!(
                serde_json::to_value(&read).expect("encodes"),
                old,
                "{protocol} grew a field it was never given"
            );
            assert!(read.vault_credentials().is_empty(), "{protocol}");
            assert!(!read.needs_format_v3(), "{protocol}");
        }
        // The SSH record of a build that knew no other protocol has no tag at all.
        let host = ssh("prod", "10.0.0.5");
        let untagged = serde_json::to_value(&host).expect("encodes");
        assert!(untagged.get("protocol").is_none(), "{untagged}");
        let mut tagged = untagged;
        tagged["protocol"] = json!("ssh");
        assert_eq!(
            serde_json::from_value::<ConnectionRecord>(tagged).expect("reads"),
            ConnectionRecord::Ssh(host)
        );
    }

    #[test]
    fn an_optional_field_survives_a_save_and_its_default_is_not_written() {
        // (protocol, field, stored value, value that means the same as leaving it out)
        let cases = [
            ("ssh", "auth", json!("password"), None),
            (
                "ssh",
                "transfer_protocol",
                json!("Scp"),
                Some(json!("Sftp")),
            ),
            ("ssh", "x11", json!("Restricted"), Some(json!("Off"))),
            ("ssh", "forward_agent", json!(true), Some(json!(false))),
            ("ssh", "shell_integration", json!(true), Some(json!(false))),
            ("ssh", "allow_mcp", json!(true), Some(json!(false))),
            ("rdp", "allow_mcp", json!(true), Some(json!(false))),
            ("vnc", "allow_mcp", json!(true), Some(json!(false))),
            ("serial", "allow_mcp", json!(true), Some(json!(false))),
            ("telnet", "allow_mcp", json!(true), Some(json!(false))),
            ("ssh", "identity_file", json!("C:/keys/work key.pem"), None),
            ("ssh", "startup_command", json!("tmux attach"), None),
            ("ssh", "jumps", json!([HostId::new()]), Some(json!([]))),
            (
                "ssh",
                "security_profile",
                json!("strict_post_quantum"),
                None,
            ),
            (
                "ssh",
                "connection",
                json!({"keepalive_interval_secs": 0}),
                None,
            ),
            ("ssh", "tags", json!(["prod", "eu-west"]), Some(json!([]))),
            ("rdp", "certificate", json!("reject"), Some(json!("ask"))),
            ("rdp", "clipboard", json!(false), Some(json!(true))),
            (
                "rdp",
                "drive_folder",
                json!("/srv/shared"),
                Some(json!(" ")),
            ),
            ("rdp", "audio", json!(true), Some(json!(false))),
            ("rdp", "credential_id", json!(CredentialId::new()), None),
            ("vnc", "clipboard", json!(false), Some(json!(true))),
            ("vnc", "credential_id", json!(CredentialId::new()), None),
            ("vnc", "group_path", json!("Prod/East"), None),
            ("serial", "newline", json!("crlf"), Some(json!("as_typed"))),
            (
                "serial",
                "receive_lf_as_crlf",
                json!(true),
                Some(json!(false)),
            ),
            ("ssh", "charset", json!("gbk"), None),
            ("ssh", "backspace_mode", json!("bs"), None),
            ("ssh", "delete_mode", json!("del"), None),
            ("ssh", "enter_mode", json!("crlf"), None),
            ("telnet", "tags", json!(["core-net"]), Some(json!([]))),
        ];
        let mut failures = Vec::new();
        for (protocol, field, value, default) in cases {
            let (_, base) = first_records()
                .into_iter()
                .find(|(name, _)| *name == protocol)
                .expect("a known protocol");
            let rewrite = |value: &Value| {
                let mut stored = base.clone();
                stored[field] = value.clone();
                serde_json::from_value::<ConnectionRecord>(stored)
                    .map(|record| serde_json::to_value(record).expect("encodes"))
            };
            match rewrite(&value) {
                Ok(written) if written[field] == value => {}
                other => failures.push(format!("{protocol}.{field} = {value}: {other:?}")),
            }
            if let Some(default) = default {
                match rewrite(&default) {
                    Ok(written) if written.get(field).is_none() => {}
                    other => failures.push(format!("{protocol}.{field} default: {other:?}")),
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn a_stored_record_with_an_unusable_or_secret_field_is_refused() {
        // (case, protocol, field, value, what the reason names)
        let cases = [
            (
                "a password on a host",
                "ssh",
                "password",
                json!("hunter2"),
                "password",
            ),
            (
                "a password on Telnet",
                "telnet",
                "password",
                json!("x"),
                "password",
            ),
            (
                "a field of another protocol",
                "vnc",
                "domain",
                json!("CORP"),
                "domain",
            ),
            (
                "a folder on VNC",
                "vnc",
                "drive_folder",
                json!("/srv"),
                "drive_folder",
            ),
            (
                "an unknown protocol",
                "ssh",
                "protocol",
                json!("kermit"),
                "kermit",
            ),
            ("SSH port 0", "ssh", "port", json!(0), "0"),
            ("RDP port 0", "rdp", "port", json!(0), "0"),
            ("a blank address", "ssh", "address", json!(" "), "address"),
            (
                "a zero silent-connection count",
                "ssh",
                "connection",
                json!({"keepalive_max_misses": 0}),
                "0",
            ),
            (
                "a control character in a folder",
                "rdp",
                "drive_folder",
                json!("C:/a\nb"),
                "folder",
            ),
            (
                "a password inside a proxy",
                "telnet",
                "proxy",
                json!({"kind": "socks5", "host": "p", "port": 1080, "password": "x"}),
                "password",
            ),
        ];
        let mut failures = Vec::new();
        for (name, protocol, field, value, reason) in cases {
            let (_, mut stored) = first_records()
                .into_iter()
                .find(|(name, _)| *name == protocol)
                .expect("a known protocol");
            stored[field] = value;
            match serde_json::from_value::<ConnectionRecord>(stored) {
                Err(error)
                    if error.to_string().contains(reason)
                        && !error.to_string().contains("hunter2") => {}
                other => failures.push(format!("{name}: {other:?}")),
            }
        }
        // Two fields that are only wrong together.
        let (_, mut both) = first_records().into_iter().next().expect("SSH");
        both["proxy"] = json!({"kind": "socks5", "host": "p", "port": 1080});
        both["proxy_command"] = json!("nc %h %p");
        let (_, mut framing) = first_records().into_iter().nth(3).expect("serial");
        framing["data_bits"] = json!(5);
        framing["stop_bits"] = json!("two");
        for (name, stored) in [("proxy and ProxyCommand", both), ("5 data 2 stop", framing)] {
            if let Ok(read) = serde_json::from_value::<ConnectionRecord>(stored) {
                failures.push(format!("{name}: {read:?}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn each_protocol_offers_only_what_it_can_do() {
        use Capability::{Batch, Clipboard, Desktop, Files, Forwarding, Terminal, X11};
        let cases = [
            (
                ProtocolKind::Ssh,
                Some(22),
                vec![Terminal, Files, Batch, Forwarding, X11, Clipboard],
            ),
            (ProtocolKind::Rdp, Some(3389), vec![Desktop, Clipboard]),
            (ProtocolKind::Vnc, Some(5900), vec![Desktop, Clipboard]),
            (ProtocolKind::Serial, None, vec![Terminal, Clipboard]),
            (ProtocolKind::Telnet, Some(23), vec![Terminal, Clipboard]),
        ];
        assert_eq!(cases.len(), ProtocolKind::ALL.len());
        for (protocol, port, offered) in cases {
            let capabilities = SessionCapabilities::of_protocol(protocol);
            for capability in [Terminal, Files, Batch, Forwarding, X11, Clipboard, Desktop] {
                assert_eq!(
                    capabilities.allows(capability),
                    offered.contains(&capability),
                    "{protocol:?} and {capability:?}"
                );
            }
            assert_eq!(protocol.default_port().map(Port::get), port, "{protocol:?}");
            assert_eq!(
                ProtocolKind::from_wire_name(protocol.wire_name()),
                Some(protocol)
            );
        }
    }
}

#[cfg(test)]
mod v2_record_tests {
    //! The fields a format 2 host file carries (R3, R5, R6).

    use super::*;
    use crate::automation::SendText;
    use crate::proxy::ProxyKind;

    fn proxy(credential: Option<CredentialId>) -> ProxyConfig {
        let proxy = ProxyConfig::new(ProxyKind::HttpConnect, "proxy.corp", 3128).expect("proxy");
        match credential {
            Some(id) => proxy.with_sign_in("alice", Some(id)).expect("user"),
            None => proxy,
        }
    }

    fn secret_step(credential: CredentialId) -> LoginStep {
        LoginStep::new(
            "Password:",
            SendText::VaultSecret {
                credential_id: credential,
            },
            10,
        )
        .expect("step")
    }

    #[test]
    fn a_copy_drops_sign_in_and_proxy_credentials_and_secret_dependent_scripts() {
        let sign_in = CredentialId::new();
        let proxy_secret = CredentialId::new();
        let public_step =
            LoginStep::new("Login:", SendText::Text { text: "ops".into() }, 10).unwrap();
        let mut ssh = HostConfig::new("web", "web.example", 22, "ops").unwrap();
        ssh.set_auth(Some(AuthMethodKind::ManagedKey));
        ssh.set_managed_key_id(Some(KeyId::new()));
        ssh.set_identity_file(Some("/keys/ops"));
        ssh.set_proxy(Some(proxy(Some(proxy_secret)))).unwrap();
        ssh.set_login_script(vec![public_step.clone(), secret_step(sign_in)])
            .unwrap();
        let mut rdp = RdpConfig::new("office", "office.example", Some("ops")).unwrap();
        rdp.set_credential_id(Some(sign_in));
        rdp.set_proxy(Some(proxy(Some(proxy_secret))));
        let mut vnc = VncConfig::new("wall", "wall.example").unwrap();
        vnc.set_credential_id(Some(sign_in));
        vnc.set_proxy(Some(proxy(Some(proxy_secret))));
        let mut serial = SerialConfig::new("console", "COM3").unwrap();
        serial.set_login_script(vec![secret_step(sign_in)]).unwrap();
        let mut telnet = TelnetConfig::new("switch", "switch.example").unwrap();
        telnet.set_proxy(Some(proxy(Some(proxy_secret))));
        telnet.set_login_script(vec![secret_step(sign_in)]).unwrap();

        for original in [
            ConnectionRecord::Ssh(ssh),
            ConnectionRecord::Rdp(rdp),
            ConnectionRecord::Vnc(vnc),
            ConnectionRecord::Serial(serial),
            ConnectionRecord::Telnet(telnet.clone()),
        ] {
            let copy = original.duplicated();
            assert_ne!(copy.id(), original.id());
            assert_eq!(copy.target(), original.target());
            assert!(!original.vault_credentials().is_empty());
            assert!(copy.vault_credentials().is_empty(), "{:?}", copy.protocol());
            assert!(copy.login_script().is_empty());
            let mut route = original.proxy().cloned();
            if let Some(proxy) = &mut route {
                proxy.set_credential_id(None);
            }
            assert_eq!(copy.proxy(), route.as_ref());
            if let Some(host) = copy.as_ssh() {
                assert_eq!(host.managed_key_id(), None);
                assert_eq!(host.identity_file(), None);
            }
        }
        telnet.set_login_script(vec![public_step.clone()]).unwrap();
        assert_eq!(
            ConnectionRecord::Telnet(telnet).duplicated().login_script(),
            [public_step]
        );
    }

    #[test]
    fn every_vault_credential_a_record_reads_is_listed_once() {
        let sign_in = CredentialId::new();
        let proxy_secret = CredentialId::new();
        let mut host = HostConfig::new("web", "10.0.0.5", 22, "me").expect("host");
        host.set_auth(Some(AuthMethodKind::Password));
        host.set_credential_id(Some(sign_in));
        host.set_proxy(Some(proxy(Some(proxy_secret))))
            .expect("proxy");
        host.set_login_script(vec![secret_step(sign_in), secret_step(proxy_secret)])
            .expect("script");
        assert_eq!(host.vault_credentials(), vec![sign_in, proxy_secret]);
        assert!(host.needs_format_v2());

        let mut telnet = TelnetConfig::new("switch", "10.0.0.1").expect("telnet");
        telnet
            .set_login_script(vec![secret_step(sign_in)])
            .expect("script");
        let record = ConnectionRecord::Telnet(telnet);
        assert_eq!(record.vault_credentials(), vec![sign_in]);
        assert_eq!(
            record.credential_id(),
            None,
            "Telnet has no sign-in credential"
        );
    }
}
