//! Device-local MCP Server settings (`mcp.json`, R1, R7, R11).
//!
//! Local MCP Server enablement and loopback port are strictly device-local and
//! excluded from portable backups and WebDAV sync. The Bearer Token itself is
//! never written here; it lives exclusively in [`crate::SecretStore`] under
//! [`crate::AppSecret::McpToken`].
//!
//! By default (`McpSettings::default()`), `enabled` is `false` and `port` is
//! `0` (meaning auto-select a free loopback port on `127.0.0.1` once the user
//! explicitly turns the server on).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the device-local MCP settings file inside the data directory.
pub const FILE_NAME: &str = "mcp.json";

/// Name of the device-local MCP audit log file inside the data directory.
pub const AUDIT_FILE_NAME: &str = "mcp_audit.json";

/// Format version written for `mcp.json`.
pub const MCP_SETTINGS_FORMAT_VERSION: u32 = 1;

/// Format version written for `mcp_audit.json`.
pub const MCP_AUDIT_FORMAT_VERSION: u32 = 1;

/// Default approval wait timeout in seconds when `approval_timeout_secs` is omitted.
pub const DEFAULT_MCP_APPROVAL_TIMEOUT_SECS: u64 = 120;

/// Minimum allowed approval wait timeout in seconds.
pub const MIN_MCP_APPROVAL_TIMEOUT_SECS: u64 = 15;

/// Maximum allowed approval wait timeout in seconds.
pub const MAX_MCP_APPROVAL_TIMEOUT_SECS: u64 = 600;

/// Maximum number of persisted redacted MCP audit records per device.
pub const MAX_MCP_AUDIT_EVENTS: usize = 500;

/// Maximum characters stored for an MCP audit caller label.
pub const MAX_MCP_AUDIT_CALLER_CHARS: usize = 96;

/// Maximum characters stored for an MCP audit tool name.
pub const MAX_MCP_AUDIT_TOOL_NAME_CHARS: usize = 64;

/// Maximum characters stored for an MCP audit target or error summary.
pub const MAX_MCP_AUDIT_SUMMARY_CHARS: usize = 160;

const LABEL: &str = "MCP settings";
const AUDIT_LABEL: &str = "MCP audit log";

const fn default_version() -> u32 {
    MCP_SETTINGS_FORMAT_VERSION
}

const fn default_audit_version() -> u32 {
    MCP_AUDIT_FORMAT_VERSION
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

fn new_audit_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

fn sanitize_audit_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.chars().count() > max_chars {
        trimmed.chars().take(max_chars).collect()
    } else {
        trimmed.to_owned()
    }
}

/// Device-local configuration for the loopback MCP Server (R1, R7, R9, R11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSettings {
    #[serde(default = "default_version")]
    version: u32,
    /// Whether the local MCP Server is enabled. Defaults to `false` (R1, R7).
    #[serde(default)]
    pub enabled: bool,
    /// Loopback TCP port on `127.0.0.1`. `0` selects an ephemeral free port.
    #[serde(default)]
    pub port: u16,
    /// Optional approval timeout in seconds (`15..=600`; defaults to `120` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_secs: Option<u64>,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            version: MCP_SETTINGS_FORMAT_VERSION,
            enabled: false,
            port: 0,
            approval_timeout_secs: None,
        }
    }
}

impl McpSettings {
    /// Creates settings with the given enabled flag and loopback port (`0` for ephemeral).
    #[must_use]
    pub const fn new(enabled: bool, port: u16) -> Self {
        Self {
            version: MCP_SETTINGS_FORMAT_VERSION,
            enabled,
            port,
            approval_timeout_secs: None,
        }
    }

    /// Sets the bounded approval timeout in seconds (`15..=600`, or `None` for the 120s default).
    #[must_use]
    pub const fn with_approval_timeout_secs(mut self, secs: Option<u64>) -> Self {
        self.approval_timeout_secs = secs;
        self
    }

    /// Effective approval timeout in seconds, falling back to [`DEFAULT_MCP_APPROVAL_TIMEOUT_SECS`].
    #[must_use]
    pub const fn effective_approval_timeout_secs(&self) -> u64 {
        match self.approval_timeout_secs {
            Some(secs) => secs,
            None => DEFAULT_MCP_APPROVAL_TIMEOUT_SECS,
        }
    }

    /// Format version.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Validates the loaded settings document.
    ///
    /// # Errors
    ///
    /// Returns a reason string if the format version is unsupported or
    /// `approval_timeout_secs` is outside `15..=600`.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != MCP_SETTINGS_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported ({MCP_SETTINGS_FORMAT_VERSION})",
                self.version
            ));
        }
        if let Some(secs) = self.approval_timeout_secs
            && !(MIN_MCP_APPROVAL_TIMEOUT_SECS..=MAX_MCP_APPROVAL_TIMEOUT_SECS).contains(&secs)
        {
            return Err(format!(
                "approval_timeout_secs ({secs}) must be between {MIN_MCP_APPROVAL_TIMEOUT_SECS} and {MAX_MCP_APPROVAL_TIMEOUT_SECS}"
            ));
        }
        Ok(())
    }
}

/// Device-local store for `mcp.json`.
#[derive(Clone, Debug)]
pub struct McpSettingsStore {
    root: PathBuf,
}

impl McpSettingsStore {
    /// A store inside `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `mcp.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Loads `mcp.json` strictly. A missing file returns defaults
    /// (`enabled: false`, `port: 0`).
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, or `SECRET_KEYS`
    /// rejection without altering the file on disk.
    pub fn load(&self) -> Result<McpSettings, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            MCP_SETTINGS_FORMAT_VERSION,
            LABEL,
            McpSettings::validate,
        )
    }

    /// Loads `mcp.json`, falling back safely to defaults (`enabled: false`)
    /// while returning any error for UI reporting.
    #[must_use]
    pub fn load_reported(&self) -> (McpSettings, Option<PersistError>) {
        match self.load() {
            Ok(settings) => (settings, None),
            Err(error) => (McpSettings::default(), Some(error)),
        }
    }

    /// Writes `mcp.json` atomically under [`crate::StorageLock`] with `0o600`
    /// permissions on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on encode or write failure.
    pub fn save(&self, settings: &McpSettings) -> Result<(), PersistError> {
        settings.validate().map_err(|reason| PersistError::Encode {
            label: LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(settings).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}

/// Persisted disposition of one local MCP tool invocation (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuditRecordOutcome {
    /// Read-only tool executed without requiring approval.
    ReadAllowed,
    /// Approval-gated tool was explicitly approved and succeeded.
    Approved,
    /// Approval-gated tool was explicitly denied by the user.
    Denied,
    /// Approval-gated tool timed out waiting for a decision.
    TimedOut,
    /// Pending approval or in-flight request was cancelled (client disconnect, `notifications/cancelled`, or token rotation).
    Cancelled,
    /// Tool call failed validation, preflight, or execution.
    Failed,
    /// Approval-gated tool ran without a prompt because the user's tool policy
    /// allowed it (capability set to always, or an allow-list hit), and succeeded.
    PolicyApproved,
    /// The command was submitted without waiting for an exit result.
    Submitted,
    /// The policy allowed submission without waiting for an exit result.
    PolicySubmitted,
    /// The wait for command completion expired. The process may still be running.
    CommandTimedOut,
    /// The command was submitted. Cancelling the wait did not stop the process.
    CommandWaitCancelled,
    /// Output settled without a verifiable exit result.
    CommandUnknown,
    /// The shell reported a successful exit code.
    CommandSucceeded,
    /// The policy allowed the command and the shell reported a successful exit code.
    PolicyCommandSucceeded,
}

/// One redacted, bounded MCP audit event persisted in device-local `mcp_audit.json` (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuditRecord {
    /// Stable unique identifier (UUID string).
    pub id: String,
    /// Unix epoch timestamp in seconds when the tool call completed.
    pub timestamp_unix: u64,
    /// Bounded caller display label (from MCP `clientInfo`).
    pub caller: String,
    /// Invoked MCP tool name.
    pub tool_name: String,
    /// Bounded, secret-free summary of the target session, path, host, or note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_summary: Option<String>,
    /// Final disposition of the tool call.
    pub outcome: McpAuditRecordOutcome,
    /// Total elapsed wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Bounded, redacted error or denial detail when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    /// Whether the tool call triggered a high-risk or alternate-screen TUI warning.
    #[serde(default, skip_serializing_if = "is_false")]
    pub high_risk: bool,
}

/// Device-local persistent MCP audit log document (`mcp_audit.json`, R9, R11).
///
/// Strictly excluded from `DATA_FILES`, [`crate::SharedData`], portable backups,
/// and WebDAV sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuditLog {
    #[serde(default = "default_audit_version")]
    version: u32,
    #[serde(default)]
    events: Vec<McpAuditRecord>,
}

impl Default for McpAuditLog {
    fn default() -> Self {
        Self::new()
    }
}

impl McpAuditLog {
    /// An empty audit log at the current format version.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            version: MCP_AUDIT_FORMAT_VERSION,
            events: Vec::new(),
        }
    }

    /// Format version.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Stored redacted audit records, oldest first.
    #[must_use]
    pub fn events(&self) -> &[McpAuditRecord] {
        &self.events
    }

    /// Number of stored audit records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the audit log holds no records.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Appends one audit record after enforcing single-line bounds and the
    /// [`MAX_MCP_AUDIT_EVENTS`] cap (dropping oldest entries when full).
    pub fn push(&mut self, mut record: McpAuditRecord) {
        let trimmed_id = record.id.trim();
        if trimmed_id.is_empty() || trimmed_id.chars().any(char::is_control) {
            record.id = new_audit_id();
        } else {
            record.id = trimmed_id.to_owned();
        }
        while self.events.iter().any(|existing| existing.id == record.id) {
            record.id = new_audit_id();
        }
        let caller = sanitize_audit_line(&record.caller, MAX_MCP_AUDIT_CALLER_CHARS);
        record.caller = if caller.is_empty() {
            "mcp-client".to_owned()
        } else {
            caller
        };
        let tool_name = sanitize_audit_line(&record.tool_name, MAX_MCP_AUDIT_TOOL_NAME_CHARS);
        record.tool_name = if tool_name.is_empty() {
            "unknown".to_owned()
        } else {
            tool_name
        };
        record.target_summary = record
            .target_summary
            .map(|value| sanitize_audit_line(&value, MAX_MCP_AUDIT_SUMMARY_CHARS))
            .filter(|value| !value.is_empty());
        record.error_summary = record
            .error_summary
            .map(|value| sanitize_audit_line(&value, MAX_MCP_AUDIT_SUMMARY_CHARS))
            .filter(|value| !value.is_empty());

        self.events.push(record);
        if self.events.len() > MAX_MCP_AUDIT_EVENTS {
            let excess = self.events.len() - MAX_MCP_AUDIT_EVENTS;
            self.events.drain(..excess);
        }
    }

    /// Removes all stored audit records.
    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// Validates a loaded audit log document strictly.
    ///
    /// # Errors
    ///
    /// Returns a reason string if the version is unsupported, bounds are exceeded,
    /// or identifiers/fields are invalid.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != MCP_AUDIT_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported ({MCP_AUDIT_FORMAT_VERSION})",
                self.version
            ));
        }
        if self.events.len() > MAX_MCP_AUDIT_EVENTS {
            return Err(format!(
                "MCP audit log has {} events, exceeding the {MAX_MCP_AUDIT_EVENTS} limit",
                self.events.len()
            ));
        }
        let mut seen = HashSet::new();
        for event in &self.events {
            let id = event.id.trim();
            if id.is_empty() || id.chars().any(char::is_control) {
                return Err("an MCP audit record has an invalid id".to_owned());
            }
            if !seen.insert(id) {
                return Err(format!("two MCP audit records share the id \"{id}\""));
            }
            if event.caller.trim().is_empty()
                || event.caller.chars().any(char::is_control)
                || event.caller.chars().count() > MAX_MCP_AUDIT_CALLER_CHARS
            {
                return Err(format!("MCP audit record \"{id}\" has an unusable caller"));
            }
            if event.tool_name.trim().is_empty()
                || event.tool_name.chars().any(char::is_control)
                || event.tool_name.chars().count() > MAX_MCP_AUDIT_TOOL_NAME_CHARS
            {
                return Err(format!(
                    "MCP audit record \"{id}\" has an unusable tool_name"
                ));
            }
            if let Some(target) = event.target_summary.as_deref()
                && (target.chars().any(char::is_control)
                    || target.chars().count() > MAX_MCP_AUDIT_SUMMARY_CHARS)
            {
                return Err(format!(
                    "MCP audit record \"{id}\" has an unusable target_summary"
                ));
            }
            if let Some(err) = event.error_summary.as_deref()
                && (err.chars().any(char::is_control)
                    || err.chars().count() > MAX_MCP_AUDIT_SUMMARY_CHARS)
            {
                return Err(format!(
                    "MCP audit record \"{id}\" has an unusable error_summary"
                ));
            }
        }
        Ok(())
    }
}

/// Device-local store for redacted MCP audit events (`mcp_audit.json`, Unix `0o600`).
#[derive(Clone, Debug)]
pub struct McpAuditStore {
    root: PathBuf,
}

impl McpAuditStore {
    /// A store inside `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `mcp_audit.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(AUDIT_FILE_NAME)
    }

    /// Reads `mcp_audit.json` strictly. A missing file returns an empty log.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, `SECRET_KEYS`, or
    /// validation failure without modifying the file on disk.
    pub fn load(&self) -> Result<McpAuditLog, PersistError> {
        load_versioned(
            &self.root,
            AUDIT_FILE_NAME,
            MCP_AUDIT_FORMAT_VERSION,
            AUDIT_LABEL,
            McpAuditLog::validate,
        )
    }

    /// Reads `mcp_audit.json`, falling back safely to an empty log while
    /// returning any error so read failures never block MCP Server operation.
    #[must_use]
    pub fn load_reported(&self) -> (McpAuditLog, Option<PersistError>) {
        match self.load() {
            Ok(log) => (log, None),
            Err(error) => (McpAuditLog::new(), Some(error)),
        }
    }

    /// Writes `mcp_audit.json` atomically under [`crate::StorageLock`] with
    /// `0o600` permissions on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on validation, encode, or write failure.
    pub fn save(&self, log: &McpAuditLog) -> Result<(), PersistError> {
        log.validate().map_err(|reason| PersistError::Encode {
            label: AUDIT_LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(log).map_err(|error| PersistError::Encode {
            label: AUDIT_LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, AUDIT_FILE_NAME, AUDIT_LABEL, &bytes)
    }

    /// Appends one redacted record to `mcp_audit.json` and persists atomically
    /// under [`crate::StorageLock`].
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] if acquiring the lock, reading, or writing fails.
    pub fn append(&self, record: McpAuditRecord) -> Result<McpAuditLog, PersistError> {
        let _lock =
            crate::store::StorageLock::acquire(&self.root).map_err(|error| match error {
                crate::error::StorageError::CreateDirectory { path, reason } => {
                    PersistError::CreateDirectory {
                        label: AUDIT_LABEL,
                        path,
                        reason,
                    }
                }
                other => PersistError::Write {
                    label: AUDIT_LABEL,
                    path: self.path(),
                    reason: other.to_string(),
                },
            })?;
        let mut log = self.load()?;
        log.push(record);
        self.save(&log)?;
        Ok(log)
    }

    /// Clears all persisted audit records by saving an empty log.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] if writing fails.
    pub fn clear(&self) -> Result<(), PersistError> {
        self.save(&McpAuditLog::new())
    }
}
