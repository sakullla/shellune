//! Backend trait, desensitized data transfer objects, and bounded terminal
//! truncation helpers for Shellune's local MCP Server (R7, R8, R10, R11).

use serde::{Deserialize, Serialize};
use shellune_core::{ConnectionRecord, HostConfig, Note, NoteScope, Snippet, extract_code_blocks};
use shellune_terminal::{BlockStatus, BoundedTerminalText, CommandBlock};

use crate::approval::BoxFuture;
use crate::error::McpBackendError;

/// Default maximum lines returned by `read_terminal_output` (ADR-5).
pub const DEFAULT_READ_MAX_LINES: usize = 200;

/// Hard upper limit on `max_lines` accepted by `read_terminal_output` (ADR-5).
pub const MAX_READ_MAX_LINES: usize = 500;

/// Default maximum UTF-8 bytes returned by `read_terminal_output` (32 KiB, ADR-5).
pub const DEFAULT_READ_MAX_BYTES: usize = 32_768;

/// Hard upper limit on `max_bytes` accepted by `read_terminal_output` (64 KiB, ADR-5).
pub const MAX_READ_MAX_BYTES: usize = 65_536;

/// Default number of recent command blocks returned by `read_command_blocks`.
pub const DEFAULT_COMMAND_BLOCKS_LIMIT: usize = 20;

/// Hard upper limit on command blocks returned by `read_command_blocks`.
pub const MAX_COMMAND_BLOCKS_LIMIT: usize = 100;

/// Default maximum UTF-8 bytes kept per command block output.
pub const DEFAULT_BLOCK_MAX_OUTPUT_BYTES: usize = 8_192;

/// Hard upper limit on UTF-8 bytes kept per command block output.
pub const MAX_BLOCK_MAX_OUTPUT_BYTES: usize = 32_768;

/// Default maximum notes returned by `search_notes`.
pub const DEFAULT_SEARCH_NOTES_LIMIT: usize = 50;

/// Hard upper limit on notes returned by `search_notes`.
pub const MAX_SEARCH_NOTES_LIMIT: usize = 200;

/// Default maximum snippets returned by `list_snippets`.
pub const DEFAULT_LIST_SNIPPETS_LIMIT: usize = 50;

/// Hard upper limit on snippets returned by `list_snippets`.
pub const MAX_LIST_SNIPPETS_LIMIT: usize = 200;

/// Maximum UTF-8 bytes for a single note excerpt in `search_notes`.
pub const MAX_NOTE_EXCERPT_BYTES: usize = 240;

/// Hard upper limit on terminal draft/command payload size (64 KiB).
pub const MAX_TERMINAL_INPUT_BYTES: usize = 65_536;

/// Default wait timeout when `execute_terminal_command` requests `wait_for_completion`.
pub const DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS: u64 = 15;

/// Hard upper limit on `wait_timeout_secs` for `execute_terminal_command` (30s, ADR-5).
pub const MAX_EXECUTE_WAIT_TIMEOUT_SECS: u64 = 30;

/// Default and maximum directory entries returned by `sftp_list_dir` (ADR-5).
pub const DEFAULT_SFTP_LIST_LIMIT: usize = 500;

/// Hard upper limit on directory entries returned by `sftp_list_dir`.
pub const MAX_SFTP_LIST_LIMIT: usize = 500;

/// Default maximum UTF-8 bytes read by `sftp_read_file` (256 KiB, ADR-5).
pub const DEFAULT_SFTP_READ_MAX_BYTES: usize = 256 * 1024;

/// Hard upper limit on UTF-8 bytes read by `sftp_read_file` (256 KiB, ADR-5).
pub const MAX_SFTP_READ_MAX_BYTES: usize = 256 * 1024;

/// Hard upper limit on UTF-8 bytes written by `sftp_write_file` (256 KiB, ADR-5).
pub const MAX_SFTP_WRITE_BYTES: usize = 256 * 1024;

/// Default maximum processes returned by `list_monitor_processes` (R5).
pub const DEFAULT_MONITOR_PROCESSES_LIMIT: usize = 50;

/// Hard upper limit on processes returned by `list_monitor_processes` (R5).
pub const MAX_MONITOR_PROCESSES_LIMIT: usize = 200;

/// Default maximum entries per section returned by `list_monitor_runtime` (R5).
pub const DEFAULT_MONITOR_RUNTIME_LIMIT: usize = 100;

/// Hard upper limit on entries per section returned by `list_monitor_runtime` (R5).
pub const MAX_MONITOR_RUNTIME_LIMIT: usize = 300;

/// Desensitized metadata for one saved host or connection (R8).
///
/// Structurally omits passwords, passphrases, private keys, identity file paths,
/// usernames, proxy commands, credential identifiers, and tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHostSummary {
    /// Stable saved host identifier (`HostId` UUID).
    pub id: String,
    /// User-visible connection name.
    pub name: String,
    /// Wire protocol (`ssh`, `rdp`, `vnc`, `serial`, `telnet`).
    pub protocol: String,
    /// Hostname, IP address, or serial device path, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Numeric TCP port, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Optional group path label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Local-only digest of the saved record and its ordered jump hosts.
    /// This keeps login identity changes detectable without disclosing usernames.
    #[serde(skip)]
    pub review_fingerprint: Option<[u8; 32]>,
}

impl McpHostSummary {
    /// Bind a connection review to all settings used by the dialer.
    ///
    /// # Errors
    /// Returns an error if the local route cannot be represented for comparison.
    pub fn for_review(
        record: &ConnectionRecord,
        lookup: impl Fn(shellune_core::HostId) -> Option<ConnectionRecord>,
    ) -> Result<Self, McpBackendError> {
        use sha2::{Digest, Sha256};
        let jumps = match record {
            ConnectionRecord::Ssh(host) => host.jumps(),
            ConnectionRecord::Telnet(host) => host.jumps(),
            _ => &[],
        };
        let mut pending = jumps.to_vec();
        let mut visited = std::collections::HashSet::new();
        let mut route = Vec::new();
        while let Some(id) = pending.pop() {
            if visited.insert(id) {
                let hop = lookup(id);
                if let Some(ConnectionRecord::Ssh(host)) = &hop {
                    pending.extend_from_slice(host.jumps());
                }
                route.push(hop);
            }
        }
        let bytes =
            serde_json::to_vec(&(record, route)).map_err(|_| McpBackendError::Internal {
                reason: "Could not verify saved connection settings".to_owned(),
            })?;
        Ok(Self {
            review_fingerprint: Some(Sha256::digest(bytes).into()),
            ..Self::from_connection(record)
        })
    }

    /// Validate the desensitized endpoint again where the connection is opened.
    ///
    /// # Errors
    /// Returns an error if any reviewed connection detail changed.
    pub fn validate_reviewed_target(&self, reviewed: &Self) -> Result<(), McpBackendError> {
        if self.review_fingerprint.is_some() && self == reviewed {
            Ok(())
        } else {
            Err(McpBackendError::InvalidInput {
                reason: "The saved host changed after review. Request a new connection.".to_owned(),
            })
        }
    }

    /// Builds a desensitized summary from any saved [`ConnectionRecord`].
    #[must_use]
    pub fn from_connection(record: &ConnectionRecord) -> Self {
        match record {
            ConnectionRecord::Ssh(host) => Self::from_host(host),
            ConnectionRecord::Rdp(rdp) => Self {
                id: rdp.id().to_string(),
                name: rdp.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(rdp.address().to_owned()),
                port: Some(rdp.port().get()),
                group: record.group_text(),
                review_fingerprint: None,
            },
            ConnectionRecord::Vnc(vnc) => Self {
                id: vnc.id().to_string(),
                name: vnc.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(vnc.address().to_owned()),
                port: Some(vnc.port().get()),
                group: record.group_text(),
                review_fingerprint: None,
            },
            ConnectionRecord::Serial(serial) => Self {
                id: serial.id().to_string(),
                name: serial.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(serial.device().to_owned()),
                port: None,
                group: record.group_text(),
                review_fingerprint: None,
            },
            ConnectionRecord::Telnet(telnet) => Self {
                id: telnet.id().to_string(),
                name: telnet.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(telnet.address().to_owned()),
                port: Some(telnet.port().get()),
                group: record.group_text(),
                review_fingerprint: None,
            },
        }
    }

    /// Builds a desensitized summary from a saved SSH [`HostConfig`].
    #[must_use]
    pub fn from_host(host: &HostConfig) -> Self {
        Self {
            id: host.id().to_string(),
            name: host.name().to_owned(),
            protocol: "ssh".to_owned(),
            address: Some(host.address().to_owned()),
            port: Some(host.port().get()),
            group: host.group_text(),
            review_fingerprint: None,
        }
    }
}

/// Desensitized summary of one open session / split pane in Shellune (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSessionSummary {
    /// Unique session identifier used in terminal read/write tools.
    pub session_id: String,
    /// Pane identifier within its tab.
    pub pane_id: String,
    /// Owning workspace tab identifier.
    pub tab_id: String,
    /// Tab title shown in the tab bar.
    pub tab_title: String,
    /// Pane/session display title.
    pub title: String,
    /// Session protocol (`local`, `ssh`, `serial`, `telnet`, `rdp`, `vnc`).
    pub protocol: String,
    /// Optional saved host identifier if this session was opened from a saved host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// Optional saved host display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    /// Whether the underlying process/connection is currently live.
    pub is_live: bool,
    /// Whether this pane is the currently focused pane in the active tab.
    pub is_active: bool,
    /// Number of split panes currently open in this session's tab.
    pub split_pane_count: usize,
    /// Whether this session supports terminal output reading and text/command input.
    pub supports_terminal_io: bool,
    /// Last reported working directory from OSC 7, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Whether the terminal pane is currently in alternate-screen TUI mode.
    #[serde(default)]
    pub is_alternate_screen: bool,
}

/// Bounded terminal scrollback tail returned by `read_terminal_output` (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTerminalOutput {
    /// Target session identifier.
    pub session_id: String,
    /// Plain-text tail joined by `\n`, bounded and secret-redacted.
    pub text: String,
    /// Number of lines included in [`Self::text`].
    pub lines_returned: usize,
    /// Total logical lines present in the terminal buffer.
    pub total_lines: usize,
    /// Whether lines or bytes were omitted to respect the configured limits.
    pub truncated: bool,
    /// Effective line cap enforced for this call.
    pub max_lines_applied: usize,
    /// Effective UTF-8 byte cap enforced for this call.
    pub max_bytes_applied: usize,
    /// Whether the target terminal session is currently live (`false` when reading a disconnected pane).
    #[serde(default = "default_true")]
    pub is_live: bool,
    /// Whether sensitive tokens or credentials were redacted from [`Self::text`].
    #[serde(default)]
    pub redacted: bool,
}

const fn default_true() -> bool {
    true
}

/// Terminal output coupled with the pane's current liveness state (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadableTerminalOutput {
    /// Bounded terminal text captured from the pane's buffer.
    pub output: BoundedTerminalText,
    /// Whether the underlying terminal session is still live.
    pub is_live: bool,
}

/// Preflight snapshot for a live terminal pane before presenting an approval prompt (R8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSessionPreflight {
    /// Incremented for accepted terminal input, including unsubmitted drafts.
    pub input_revision: u64,
    /// Identity of the live transport instance. This is internal and not serialized.
    pub session_tag: Option<shellune_core::EventTag>,
    /// Human-readable session label shown in the approval banner.
    pub label: String,
    /// Whether the pane is currently in alternate-screen TUI mode.
    pub is_alternate_screen: bool,
}

impl TerminalSessionPreflight {
    /// Check the tag accompanying the captured transport before performing any I/O.
    ///
    /// # Errors
    /// Rejects unavailable or replaced processes even if the tab was reused.
    pub fn validate_reviewed_session(
        &self,
        session_id: &str,
        reviewed: Option<shellune_core::EventTag>,
    ) -> Result<(), McpBackendError> {
        if reviewed.is_some() && reviewed == self.session_tag {
            Ok(())
        } else {
            Err(McpBackendError::SessionClosed {
                session_id: session_id.to_owned(),
            })
        }
    }
}

/// One OSC 133/633 command block returned by `read_command_blocks` (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCommandBlock {
    /// Stable block identifier inside the session.
    pub id: u64,
    /// Command line captured for this block.
    pub command: String,
    /// Bounded plain-text output tail captured for this block.
    pub output: String,
    /// Whether the command output was truncated by the terminal or MCP byte cap.
    pub output_truncated: bool,
    /// Lifecycle status: `"running"`, `"unknown"`, or `"exited"`.
    pub status: String,
    /// Shell-reported exit code, when status is `"exited"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Working directory reported by shell integration (OSC 7), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Execution duration in milliseconds, when both start and end markers arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

impl McpCommandBlock {
    /// Converts a [`shellune_terminal::CommandBlock`] into a bounded MCP payload.
    #[must_use]
    pub fn from_terminal_block(block: &CommandBlock, max_output_bytes: usize) -> Self {
        let (sliced, clipped) = truncate_tail_utf8(&block.output, max_output_bytes);
        let (status, exit_code) = match block.status {
            BlockStatus::Running => ("running".to_owned(), None),
            BlockStatus::Unknown => ("unknown".to_owned(), None),
            BlockStatus::Exited(code) => ("exited".to_owned(), Some(code)),
        };
        Self {
            id: block.id.get(),
            command: block.command.clone(),
            output: sliced.to_owned(),
            output_truncated: block.output_omitted || clipped,
            status,
            exit_code,
            cwd: block.cwd.clone(),
            duration_ms: block
                .duration
                .map(|dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)),
        }
    }
}

/// Response returned by `read_command_blocks`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCommandBlocksResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Recent command blocks (oldest-to-newest within the returned tail).
    pub blocks: Vec<McpCommandBlock>,
    /// Total command blocks retained in the session.
    pub total_blocks: usize,
    /// Whether older command blocks were omitted due to `limit`.
    pub truncated: bool,
    /// Whether sensitive tokens or credentials were redacted from any block.
    #[serde(default)]
    pub redacted: bool,
    /// Whether the target terminal session is currently live (`false` for disconnected panes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_live: Option<bool>,
}

/// Summary of one Runbook note returned by `search_notes` (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpNoteSummary {
    /// Stable note identifier (`NoteId` UUID).
    pub id: String,
    /// Note title.
    pub title: String,
    /// Tags attached to the note.
    pub tags: Vec<String>,
    /// Scope string (`global`, `host:<uuid>`, or `group:<path>`).
    pub scope: String,
    /// Last modification timestamp in seconds since the Unix epoch.
    pub updated_unix: u64,
    /// Bounded preview excerpt from the Markdown body.
    pub excerpt: String,
}

impl McpNoteSummary {
    /// Builds a summary from a domain [`Note`].
    #[must_use]
    pub fn from_note(note: &Note) -> Self {
        let (excerpt_slice, clipped) =
            truncate_head_utf8(note.body().trim(), MAX_NOTE_EXCERPT_BYTES);
        let excerpt = if clipped {
            format!("{excerpt_slice}...")
        } else {
            excerpt_slice.to_owned()
        };
        Self {
            id: note.id().to_string(),
            title: note.title().to_owned(),
            tags: note.tags().to_vec(),
            scope: note.scope().to_string(),
            updated_unix: note.updated_unix(),
            excerpt,
        }
    }
}

/// One fenced command/code block extracted from a note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCodeBlock {
    /// Zero-based position inside the note.
    pub index: usize,
    /// Optional language info token (e.g. `"bash"`, `"sh"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Normalized command/code text.
    pub code: String,
}

/// Full Runbook note detail returned by `get_note` and `create_note` (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpNoteDetail {
    /// Stable note identifier (`NoteId` UUID).
    pub id: String,
    /// Note title.
    pub title: String,
    /// Tags attached to the note.
    pub tags: Vec<String>,
    /// Scope string (`global`, `host:<uuid>`, or `group:<path>`).
    pub scope: String,
    /// Full Markdown body.
    pub body: String,
    /// Last modification timestamp in seconds since the Unix epoch.
    pub updated_unix: u64,
    /// Fenced code blocks extracted from [`Self::body`].
    pub code_blocks: Vec<McpCodeBlock>,
}

impl McpNoteDetail {
    /// Builds a full detail payload from a domain [`Note`].
    #[must_use]
    pub fn from_note(note: &Note) -> Self {
        let code_blocks = extract_code_blocks(note.body())
            .into_iter()
            .map(|block| McpCodeBlock {
                index: block.index,
                language: block.language,
                code: block.code,
            })
            .collect();
        Self {
            id: note.id().to_string(),
            title: note.title().to_owned(),
            tags: note.tags().to_vec(),
            scope: note.scope().to_string(),
            body: note.body().to_owned(),
            updated_unix: note.updated_unix(),
            code_blocks,
        }
    }
}

/// Filter parameters for `search_notes`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchNotesQuery {
    /// Free-text search query (empty matches all notes).
    pub query: String,
    /// Optional exact tag filter (case-insensitive).
    pub tag: Option<String>,
    /// Optional scope filter.
    pub scope_filter: Option<NoteScope>,
    /// Maximum number of results to return.
    pub limit: usize,
}

/// Search result set returned by `search_notes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpNoteSearchResponse {
    /// Matching note summaries.
    pub notes: Vec<McpNoteSummary>,
    /// Total notes that matched before `limit` truncation.
    pub total_matched: usize,
    /// Whether additional matching notes were omitted due to `limit`.
    pub truncated: bool,
}

/// Validated input for `create_note` passed to the backend after human approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateNoteInput {
    /// Validated note title.
    pub title: String,
    /// Validated note tags.
    pub tags: Vec<String>,
    /// Validated note scope.
    pub scope: NoteScope,
    /// Validated Markdown body.
    pub body: String,
}

/// Validated input for `update_note` passed to the backend after human approval (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateNoteInput {
    /// Target note identifier (`NoteId` UUID).
    pub note_id: String,
    /// Validated replacement title.
    pub title: String,
    /// Validated replacement tags.
    pub tags: Vec<String>,
    /// Validated replacement Markdown body.
    pub body: String,
}

/// Read-only summary of one saved shortcut command snippet (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSnippetSummary {
    /// Stable snippet identifier (`SnippetId` UUID).
    pub id: String,
    /// Snippet display name.
    pub name: String,
    /// Plaintext command template body.
    pub body: String,
    /// Optional tags attached to the snippet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Optional folder path label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl McpSnippetSummary {
    /// Builds a read-only summary from a domain [`Snippet`].
    #[must_use]
    pub fn from_snippet(snippet: &Snippet) -> Self {
        Self {
            id: snippet.id().to_string(),
            name: snippet.name().to_owned(),
            body: snippet.body().to_owned(),
            tags: snippet.tags().to_vec(),
            folder: snippet.folder().map(ToString::to_string),
        }
    }
}

/// Result set returned by `list_snippets` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSnippetListResponse {
    /// Matching saved snippets.
    pub snippets: Vec<McpSnippetSummary>,
    /// Total snippets matched before applying `limit`.
    pub total_matched: usize,
    /// Whether additional matching snippets were omitted due to `limit`.
    pub truncated: bool,
}

/// Optional execution wait parameters for `execute_terminal_command` (R7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecuteCommandOptions {
    /// Whether to wait for the submitted command to finish before returning.
    pub wait_for_completion: bool,
    /// Maximum seconds to wait (`1..=30`; defaults to [`DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS`]).
    pub wait_timeout_secs: Option<u64>,
}

/// Result returned after approved `insert_terminal_text`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsertTerminalResult {
    /// Target session identifier.
    pub session_id: String,
    /// Number of UTF-8 bytes inserted into the terminal input buffer.
    pub inserted_bytes: usize,
    /// Always `false`: text was inserted as a draft without submitting Enter.
    pub executed: bool,
}

/// Result returned after approved `execute_terminal_command` (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecuteCommandResult {
    /// Target session identifier.
    pub session_id: String,
    /// Whether the command was submitted to the live terminal.
    pub submitted: bool,
    /// Exact command submitted to the terminal.
    pub command: String,
    /// Guidance for inspecting asynchronous terminal output safely.
    pub hint: String,
    /// Whether the waited command completed before `wait_timeout_secs` (present when `wait_for_completion` was `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
    /// Shell-reported exit code when a completed OSC 133/633 command block was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Bounded, secret-redacted command output captured while waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Whether [`Self::output`] was truncated to stay within byte limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_truncated: Option<bool>,
    /// How completion was detected: `"command_block"`, `"output_idle"`, `"unverified"`, `"wait_cancelled"`, or `"timed_out"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_source: Option<String>,
    /// Whether the wait window timed out before completion was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    /// Execution duration in milliseconds, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Whether sensitive tokens or credentials were redacted from [`Self::output`].
    #[serde(default)]
    pub redacted: bool,
}

/// What the shell has actually confirmed about a submitted command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    /// The terminal accepted input. Execution has not been verified.
    Submitted,
    /// The wait ended before a result was available.
    TimedOut,
    /// The client stopped waiting after submission, without stopping the shell command.
    WaitCancelled,
    /// No exit code is available, for example after output became idle.
    Unknown,
    /// Confirmed exit code zero.
    Succeeded,
    /// The shell reported a nonzero exit code or submission failed.
    Failed,
}

impl ExecuteCommandResult {
    /// Output settling alone cannot prove a successful exit.
    #[must_use]
    pub fn command_status(&self) -> CommandStatus {
        if !self.submitted {
            CommandStatus::Failed
        } else if self.completion_source.as_deref() == Some("wait_cancelled") {
            CommandStatus::WaitCancelled
        } else if self.timed_out == Some(true)
            || self.completion_source.as_deref() == Some("timed_out")
        {
            CommandStatus::TimedOut
        } else {
            match (self.completed, self.exit_code) {
                (Some(true), Some(0)) => CommandStatus::Succeeded,
                (_, Some(code)) if code != 0 => CommandStatus::Failed,
                (None, None) => CommandStatus::Submitted,
                _ => CommandStatus::Unknown,
            }
        }
    }

    /// Builds a fire-and-forget submission result without completion wait fields.
    #[must_use]
    pub fn submitted(
        session_id: impl Into<String>,
        command: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            submitted: true,
            command: command.into(),
            hint: hint.into(),
            completed: None,
            exit_code: None,
            output: None,
            output_truncated: None,
            completion_source: None,
            timed_out: None,
            duration_ms: None,
            redacted: false,
        }
    }
}

/// Result returned after approved `append_note`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendNoteResult {
    /// Target note identifier.
    pub note_id: String,
    /// Note title.
    pub title: String,
    /// Number of UTF-8 bytes appended.
    pub appended_bytes: usize,
}

/// One directory entry returned by `sftp_list_dir` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpEntry {
    /// Entry filename.
    pub name: String,
    /// Full remote path of this entry.
    pub path: String,
    /// Entry kind (`"file"`, `"dir"`, `"symlink"`, or `"other"`).
    pub kind: String,
    /// Size in bytes (when known).
    pub size: u64,
    /// POSIX mode bits (when reported by the server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
    /// Last modification time in seconds since the Unix epoch (when reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix: Option<u64>,
}

/// Result returned by read-only `sftp_list_dir` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpListDirResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Resolved remote directory path.
    pub path: String,
    /// Sorted, bounded directory entries.
    pub entries: Vec<McpSftpEntry>,
    /// Total entries found before applying the entry limit.
    pub total_entries: usize,
    /// Whether entries were omitted due to the entry cap.
    pub truncated: bool,
}

/// Result returned by read-only `sftp_read_file` (R7, R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpReadFileResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Remote file path read.
    pub path: String,
    /// Bounded, UTF-8, secret-redacted text content.
    pub content: String,
    /// UTF-8 byte length returned before redaction.
    pub bytes_read: usize,
    /// Total remote file size in bytes.
    pub total_bytes: u64,
    /// Whether the file exceeded the byte limit and was truncated.
    pub truncated: bool,
    /// Whether sensitive tokens or credentials were redacted from [`Self::content`].
    #[serde(default)]
    pub redacted: bool,
}

/// Result returned after approved `sftp_write_file` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpWriteFileResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Remote file path written.
    pub path: String,
    /// Total UTF-8 bytes written.
    pub bytes_written: u64,
    /// Whether a file already existed at [`Self::path`] before the write.
    pub existed_before: bool,
}

/// Result returned after approved `sftp_upload_file` or `sftp_download_file` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpTransferResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Local filesystem path.
    pub local_path: String,
    /// Remote SFTP path.
    pub remote_path: String,
    /// Total bytes transferred.
    pub bytes_transferred: u64,
}

/// Result returned after approved `sftp_delete_path` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpDeleteResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Target remote path deleted.
    pub path: String,
    /// Entry kind deleted (`"file"`, `"dir"`, `"symlink"`, or `"other"`).
    pub kind: String,
    /// Remote paths removed.
    pub removed_paths: Vec<String>,
}

/// Result returned after approved `sftp_rename_path` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSftpRenameResult {
    /// Target SSH session identifier.
    pub session_id: String,
    /// Original remote path.
    pub from_path: String,
    /// New remote path.
    pub to_path: String,
}

// ---------------------------------------------------------------------------
// Read-only System Monitor MCP Tool DTOs (R5, R9)
// ---------------------------------------------------------------------------

/// Per-core CPU utilization entry returned by `read_monitor_metrics` (R5, R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpCpuCoreMetric {
    /// Zero-based logical core index.
    pub core_index: u32,
    /// Core label (e.g. `"cpu0"`).
    pub label: String,
    /// Core utilization percentage (`0.0..=100.0`), when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_percent: Option<f32>,
}

/// Memory utilization summary returned by `read_monitor_metrics` (R5).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMemoryMetric {
    /// Total physical memory in bytes.
    pub total_bytes: u64,
    /// Used physical memory in bytes.
    pub used_bytes: u64,
    /// Available physical memory in bytes.
    pub available_bytes: u64,
    /// Cached/reclaimable memory in bytes, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_bytes: Option<u64>,
    /// Used memory percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// Swap utilization summary returned by `read_monitor_metrics` (R5).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpSwapMetric {
    /// Total swap space in bytes.
    pub total_bytes: u64,
    /// Used swap space in bytes.
    pub used_bytes: u64,
    /// Used swap percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// Mounted filesystem usage entry returned by `read_monitor_metrics` (R5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpDiskMountMetric {
    /// Filesystem device or source.
    pub filesystem: String,
    /// Mount point path.
    pub mount_point: String,
    /// Total size in bytes.
    pub total_bytes: u64,
    /// Used size in bytes.
    pub used_bytes: u64,
    /// Available size in bytes.
    pub available_bytes: u64,
    /// Utilization percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// Block-device disk I/O throughput entry returned by `read_monitor_metrics` (R5, R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpDiskIoMetric {
    /// Block device name (e.g. `"nvme0n1"`, `"sda"`).
    pub device: String,
    /// Read throughput in bytes/sec, when computed from consecutive samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_bytes_per_sec: Option<f64>,
    /// Write throughput in bytes/sec, when computed from consecutive samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_bytes_per_sec: Option<f64>,
    /// Percentage of the sampling interval spent doing I/O, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_percent: Option<f32>,
    /// Whether this device observed active I/O during the sample.
    pub active: bool,
}

/// Network interface throughput entry returned by `read_monitor_metrics` (R5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpNetInterfaceMetric {
    /// Interface name (e.g. `"eth0"`, `"en0"`).
    pub name: String,
    /// Cumulative received bytes.
    pub rx_bytes_total: u64,
    /// Cumulative transmitted bytes.
    pub tx_bytes_total: u64,
    /// Receive throughput in bytes/sec, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_bytes_per_sec: Option<f64>,
    /// Transmit throughput in bytes/sec, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_bytes_per_sec: Option<f64>,
}

/// Result returned by read-only `read_monitor_metrics` (R5, R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMonitorMetricsResult {
    /// Target session identifier.
    pub session_id: String,
    /// Capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// Hostname reported by the monitored machine, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// Operating system display name, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    /// Kernel name and release, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// CPU architecture, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// System uptime in seconds, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
    /// 1-, 5-, and 15-minute load averages, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg: Option<[f32; 3]>,
    /// Logical CPU core count, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u32>,
    /// Aggregate CPU utilization percentage (`0.0..=100.0`), when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f32>,
    /// Per-core CPU utilization entries (populated when `include_per_core` is true).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_core_cpu: Vec<McpCpuCoreMetric>,
    /// Explicit degraded reason when per-core CPU counters are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_core_status: Option<String>,
    /// Memory utilization snapshot, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<McpMemoryMetric>,
    /// Swap utilization snapshot, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap: Option<McpSwapMetric>,
    /// Mounted filesystem usage rows.
    #[serde(default)]
    pub disks: Vec<McpDiskMountMetric>,
    /// Block-device disk I/O throughput rows (populated when `include_disk_io` is true).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disk_io: Vec<McpDiskIoMetric>,
    /// Explicit degraded reason when block-device disk I/O counters are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_io_status: Option<String>,
    /// Per-interface network rates.
    #[serde(default)]
    pub network: Vec<McpNetInterfaceMetric>,
}

/// Sort order accepted by `list_monitor_processes` (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpMonitorProcessSort {
    /// Highest CPU percentage first (default).
    #[default]
    Cpu,
    /// Highest memory / RSS usage first.
    Memory,
    /// Ascending PID order.
    Pid,
    /// Case-insensitive command name order.
    Name,
}

/// One bounded, secret-redacted process entry returned by `list_monitor_processes` (R5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMonitorProcessEntry {
    /// Process identifier.
    pub pid: u32,
    /// Parent process identifier, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppid: Option<u32>,
    /// Effective username or UID.
    pub user: String,
    /// Process state label.
    pub state: String,
    /// CPU usage percentage, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f32>,
    /// Memory usage percentage, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_percent: Option<f32>,
    /// Resident Set Size in KiB, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_kib: Option<u64>,
    /// Elapsed runtime string, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed: Option<String>,
    /// Short command name.
    pub command: String,
    /// Secret-redacted full command line.
    pub command_line: String,
}

/// Result returned by read-only `list_monitor_processes` (R5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMonitorProcessesResult {
    /// Target session identifier.
    pub session_id: String,
    /// Capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// Matching bounded process entries (redacted).
    pub processes: Vec<McpMonitorProcessEntry>,
    /// Total processes matched before applying `limit`.
    pub total_matched: usize,
    /// Whether additional matching processes were omitted due to `limit`.
    pub truncated: bool,
    /// Whether sensitive tokens or credentials were redacted from any command line.
    #[serde(default)]
    pub redacted: bool,
}

/// One structured container port mapping returned by `list_monitor_runtime` (R5, R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpMonitorContainerPort {
    /// Host bind address, when published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ip: Option<String>,
    /// Host port, when published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_port: Option<u16>,
    /// Container port number.
    pub container_port: u16,
    /// Transport protocol (`"tcp"`, `"udp"`).
    pub protocol: String,
}

/// One container summary (plus optional live stats) returned by `list_monitor_runtime` (R5, R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMonitorContainerEntry {
    /// Container identifier.
    pub id: String,
    /// Container display name.
    pub name: String,
    /// Container image name/tag.
    pub image: String,
    /// Normalized container state (e.g. `"running"`, `"exited"`).
    pub state: String,
    /// Human-readable status string.
    pub status: String,
    /// Raw port mapping summary string.
    pub ports: String,
    /// Structured parsed port mappings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_mappings: Vec<McpMonitorContainerPort>,
    /// Live CPU usage percentage, when stats are available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f32>,
    /// Live memory usage percentage, when stats are available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_percent: Option<f32>,
    /// Human-readable live memory usage string, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_usage_text: Option<String>,
    /// Human-readable live network I/O summary, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_io_text: Option<String>,
    /// Human-readable live block I/O summary, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_io_text: Option<String>,
}

/// One listening port or network socket entry returned by `list_monitor_runtime` (R5, R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpMonitorPortEntry {
    /// Socket protocol (`"tcp"`, `"tcp6"`, `"udp"`, `"udp6"`).
    pub protocol: String,
    /// Local bind address.
    pub local_address: String,
    /// Local port number.
    pub local_port: u16,
    /// Remote peer address, when connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_address: Option<String>,
    /// Remote peer port, when connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_port: Option<u16>,
    /// Normalized socket state (e.g. `"LISTEN"`, `"UNCONN"`).
    pub state: String,
    /// Owning process PID, when permissions allow resolving it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Owning process name, when permissions allow resolving it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_name: Option<String>,
}

/// One system service unit entry returned by `list_monitor_runtime` (R5, R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpMonitorServiceEntry {
    /// Service unit or daemon name.
    pub name: String,
    /// Normalized service state (`"active"`, `"failed"`, `"inactive"`, ...).
    pub state: String,
    /// Manager-specific sub-state.
    pub sub_state: String,
    /// Unit load state, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_state: Option<String>,
    /// Human-readable service description.
    pub description: String,
    /// Main process ID, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// Filter parameters for read-only `list_monitor_runtime` (R5, R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpMonitorRuntimeQuery {
    /// Include containers and live stats when available.
    pub include_containers: bool,
    /// Include listening network ports / connections when available.
    pub include_ports: bool,
    /// Include system services when available.
    pub include_services: bool,
    /// Optional case-insensitive filter across container, port, and service fields.
    pub query: Option<String>,
    /// Maximum entries returned per runtime section.
    pub limit: usize,
}

/// Result returned by read-only `list_monitor_runtime` with per-module degradation (R5, R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpMonitorRuntimeResult {
    /// Target session identifier.
    pub session_id: String,
    /// Capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// Isolated module status for containers (`"available"`, `"unavailable"`, `"error"`, `"skipped"`).
    pub containers_status: String,
    /// Degraded explanation when `containers_status` is `"unavailable"` or `"error"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containers_reason: Option<String>,
    /// Detected container engine (`"docker"` or `"podman"`), when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containers_engine: Option<String>,
    /// Matching container entries.
    #[serde(default)]
    pub containers: Vec<McpMonitorContainerEntry>,
    /// Isolated module status for listening ports (`"available"`, `"unavailable"`, `"error"`, `"skipped"`).
    pub ports_status: String,
    /// Degraded explanation when `ports_status` is `"unavailable"` or `"error"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports_reason: Option<String>,
    /// Matching listening port / socket entries.
    #[serde(default)]
    pub ports: Vec<McpMonitorPortEntry>,
    /// Isolated module status for system services (`"available"`, `"unavailable"`, `"error"`, `"skipped"`).
    pub services_status: String,
    /// Degraded explanation when `services_status` is `"unavailable"` or `"error"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services_reason: Option<String>,
    /// Detected service manager label (e.g. `"systemd"`, `"launchd"`, `"Windows SCM"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services_manager: Option<String>,
    /// Matching system service entries.
    #[serde(default)]
    pub services: Vec<McpMonitorServiceEntry>,
    /// Whether any section omitted entries due to `limit`.
    #[serde(default)]
    pub truncated: bool,
    /// Whether sensitive tokens or credentials were redacted from any runtime field.
    #[serde(default)]
    pub redacted: bool,
}

/// Current host-level MCP authorization snapshot used by the unified dispatch
/// guard (R6).
///
/// A backend exposes which saved hosts exist, which of them explicitly allow
/// MCP/AI access, and which saved host each session belongs to. The dispatch
/// layer refuses calls that target an unauthorized host or a session bound to
/// one, before any approval prompt or side effect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpHostAccess {
    /// Every saved host identifier known to the backend.
    pub known_host_ids: Vec<String>,
    /// Saved host identifiers that explicitly allow MCP/AI access.
    pub allowed_host_ids: Vec<String>,
    /// Session identifier -> saved host identifier associations.
    pub session_host_ids: Vec<(String, String)>,
}

/// Compares two identifiers the way `Uuid::parse_str` accepts them: simple
/// 32-hex, hyphenated, braced and URN forms all mean the same identifier.
fn identifier_matches(left: &str, right: &str) -> bool {
    let left = left.trim();
    let right = right.trim();
    if let (Ok(left_uuid), Ok(right_uuid)) =
        (uuid::Uuid::parse_str(left), uuid::Uuid::parse_str(right))
    {
        return left_uuid == right_uuid;
    }
    left.eq_ignore_ascii_case(right)
}

impl McpHostAccess {
    /// Whether `host_id` names a saved host, regardless of authorization.
    #[must_use]
    pub fn host_is_known(&self, host_id: &str) -> bool {
        self.known_host_ids
            .iter()
            .any(|known| identifier_matches(known, host_id))
    }

    /// Whether `host_id` is explicitly authorized for MCP/AI use.
    #[must_use]
    pub fn host_is_allowed(&self, host_id: &str) -> bool {
        self.allowed_host_ids
            .iter()
            .any(|allowed| identifier_matches(allowed, host_id))
    }

    /// The saved host id bound to `session_id`, when the session belongs to one.
    #[must_use]
    pub fn session_host(&self, session_id: &str) -> Option<&str> {
        self.session_host_ids
            .iter()
            .find(|(session, _)| identifier_matches(session, session_id))
            .map(|(_, host)| host.as_str())
    }

    /// Whether a session summary may be exposed or operated on: sessions with
    /// no saved host (local shells) stay available; sessions bound to a saved
    /// host require that host's MCP authorization (R6).
    #[must_use]
    pub fn session_is_allowed(&self, session: &McpSessionSummary) -> bool {
        session
            .host_id
            .as_deref()
            .is_none_or(|host_id| self.host_is_allowed(host_id))
    }

    /// Returns a host authorization error when a `host:<uuid>` note scope names
    /// a host that does not allow MCP/AI access (R6).
    #[must_use]
    pub fn note_scope_denial(&self, scope: &str) -> Option<McpBackendError> {
        let host_id = scope.trim().strip_prefix("host:")?;
        if self.host_is_allowed(host_id) {
            None
        } else {
            Some(McpBackendError::HostNotAuthorized {
                host_id: host_id.trim().to_owned(),
                session_id: None,
            })
        }
    }
}

/// Render-independent backend interface implemented by Shellune's application
/// controller (and by in-memory mocks in tests) to serve MCP tools, Resources,
/// and Prompts (R7, R8, R10, R11).
///
/// Security boundary (R11):
/// * SFTP tools multiplex strictly over already-authenticated SSH transports
///   and never access Vault credentials;
/// * `connect_host` always passes through interactive human approval and opens
///   SSH/RDP/VNC/Serial/Telnet sessions inside Shellune's local Vault/auth UI
///   without ever returning secrets to MCP callers;
/// * no method ever exposes Vault contents, passwords, passphrases, private
///   keys, or Bearer Tokens.
pub trait McpBackend: Send + Sync + 'static {
    /// Returns the current host authorization snapshot used by the unified
    /// MCP dispatch guard (R6).
    fn host_access(&self) -> BoxFuture<'_, Result<McpHostAccess, McpBackendError>>;

    /// Lists desensitized metadata for saved hosts/connections that allow
    /// MCP/AI access (R6).
    fn list_hosts(
        &self,
        query: Option<String>,
        group: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<McpHostSummary>, McpBackendError>>;

    /// Lists currently open sessions and their split-pane state.
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<McpSessionSummary>, McpBackendError>>;

    /// Reads bounded plain-text scrollback tail from a terminal session.
    fn read_terminal_output(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<BoundedTerminalText, McpBackendError>>;

    /// Reads bounded plain-text scrollback tail from a live or disconnected
    /// terminal pane along with its current liveness state (R7).
    fn read_terminal_output_with_state(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<ReadableTerminalOutput, McpBackendError>> {
        Box::pin(async move {
            let output = self
                .read_terminal_output(session_id, max_lines, max_bytes)
                .await?;
            Ok(ReadableTerminalOutput {
                output,
                is_live: true,
            })
        })
    }

    /// Reads recent OSC 133/633 command blocks from a terminal session.
    fn read_command_blocks(
        &self,
        session_id: String,
        limit: usize,
        max_output_bytes: usize,
    ) -> BoxFuture<'_, Result<McpCommandBlocksResponse, McpBackendError>>;

    /// Searches Runbook notes when the Notes module is enabled.
    fn search_notes(
        &self,
        query: SearchNotesQuery,
    ) -> BoxFuture<'_, Result<McpNoteSearchResponse, McpBackendError>>;

    /// Reads one Runbook note by id when the Notes module is enabled.
    fn get_note(&self, note_id: String) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>>;

    /// Reports whether the Runbook Notes module is currently enabled (R7).
    fn is_notes_enabled(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.preflight_notes_enabled().await.is_ok() })
    }

    /// Lists read-only saved shortcut command snippets (R7).
    fn list_snippets(
        &self,
        query: Option<String>,
        tag: Option<String>,
        folder: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSnippetListResponse, McpBackendError>> {
        let _ = (query, tag, folder, limit);
        Box::pin(async move {
            Ok(McpSnippetListResponse {
                snippets: Vec::new(),
                total_matched: 0,
                truncated: false,
            })
        })
    }

    /// Verifies that `session_id` exists, is live, and supports terminal I/O
    /// before popping an interactive approval prompt, returning its display label.
    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>>;

    /// Verifies that `session_id` exists, is live, and supports terminal I/O,
    /// returning both its display label and whether it is currently in
    /// alternate-screen TUI mode (R8).
    fn preflight_terminal_session_info(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<TerminalSessionPreflight, McpBackendError>> {
        Box::pin(async move {
            let label = self.preflight_terminal_session(session_id).await?;
            Ok(TerminalSessionPreflight {
                input_revision: 0,
                session_tag: None,
                label,
                is_alternate_screen: false,
            })
        })
    }

    /// Verifies that the Runbook Notes module is enabled before popping an
    /// interactive approval prompt for `create_note`.
    fn preflight_notes_enabled(&self) -> BoxFuture<'_, Result<(), McpBackendError>>;

    /// Verifies that the Runbook Notes module is enabled and `note_id` exists
    /// before popping an approval prompt for `append_note`, returning its title.
    fn preflight_append_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>>;

    /// Verifies that the Runbook Notes module is enabled and `note_id` exists
    /// before popping an approval prompt for `update_note`, returning its current title.
    fn preflight_update_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        self.preflight_append_note(note_id)
    }

    /// Inserts draft text into a live terminal session without executing it.
    /// Called only AFTER interactive user approval succeeds.
    fn insert_terminal_text(
        &self,
        session_id: String,
        text: String,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>>;

    /// Submits a command to a live terminal session.
    /// Called only AFTER interactive user approval succeeds.
    fn execute_terminal_command(
        &self,
        session_id: String,
        command: String,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>>;

    /// Submits a command to a live terminal session with optional wait-for-completion
    /// observation (R7). Called only AFTER interactive user approval succeeds.
    fn execute_terminal_command_with_options(
        &self,
        session_id: String,
        command: String,
        options: ExecuteCommandOptions,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        let _ = options;
        self.execute_terminal_command(session_id, command)
    }

    /// Insert into the same terminal instance the user reviewed. A backend with
    /// reconnectable sessions must check the preflight at the point of input.
    fn insert_reviewed_text(
        &self,
        session_id: String,
        text: String,
        _preflight: TerminalSessionPreflight,
    ) -> BoxFuture<'_, Result<InsertTerminalResult, McpBackendError>> {
        self.insert_terminal_text(session_id, text)
    }

    /// Execute in the same terminal instance the user reviewed.
    fn execute_reviewed_command(
        &self,
        session_id: String,
        command: String,
        options: ExecuteCommandOptions,
        _preflight: TerminalSessionPreflight,
        _request_id: uuid::Uuid,
    ) -> BoxFuture<'_, Result<ExecuteCommandResult, McpBackendError>> {
        self.execute_terminal_command_with_options(session_id, command, options)
    }

    /// Creates and persists a new Runbook note.
    /// Called only AFTER interactive user approval succeeds.
    fn create_note(
        &self,
        input: CreateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>>;

    /// Updates an existing Runbook note's title, tags, and body and persists it (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn update_note(
        &self,
        input: UpdateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>> {
        let _ = input;
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "update_note is not wired yet".to_owned(),
            })
        })
    }

    /// Appends Markdown text to an existing Runbook note and persists it.
    /// Called only AFTER interactive user approval succeeds.
    fn append_note(
        &self,
        note_id: String,
        addition: String,
    ) -> BoxFuture<'_, Result<AppendNoteResult, McpBackendError>>;

    /// Verifies that `session_id` is a live SSH session capable of multiplexed
    /// SFTP before popping an approval prompt, returning its display label (R7).
    fn preflight_sftp_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>> {
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Bind the approval to an SSH pane instance when the backend can distinguish
    /// reconnects that reuse a session ID.
    fn preflight_sftp_target(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<TerminalSessionPreflight, McpBackendError>> {
        Box::pin(async move {
            self.preflight_sftp_session(session_id)
                .await
                .map(|label| TerminalSessionPreflight {
                    input_revision: 0,
                    session_tag: None,
                    label,
                    is_alternate_screen: false,
                })
        })
    }

    /// Lists entries of a remote directory over multiplexed SFTP (read-only, R7).
    fn sftp_list_dir(
        &self,
        session_id: String,
        path: String,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpSftpListDirResult, McpBackendError>> {
        let _ = (path, limit);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Reads a bounded UTF-8 text file over multiplexed SFTP, rejecting binary files (read-only, R7).
    fn sftp_read_file(
        &self,
        session_id: String,
        path: String,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<McpSftpReadFileResult, McpBackendError>> {
        let _ = (path, max_bytes);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Writes UTF-8 text to a remote file over multiplexed SFTP (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn sftp_write_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        path: String,
        content: String,
    ) -> BoxFuture<'_, Result<McpSftpWriteFileResult, McpBackendError>> {
        let _ = (path, content);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Uploads a local file to a remote path over multiplexed SFTP (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn sftp_upload_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        local_path: String,
        remote_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let _ = (local_path, remote_path);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Downloads a remote file to a local path over multiplexed SFTP (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn sftp_download_file(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        remote_path: String,
        local_path: String,
    ) -> BoxFuture<'_, Result<McpSftpTransferResult, McpBackendError>> {
        let _ = (remote_path, local_path);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Deletes a remote file or directory over multiplexed SFTP (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn sftp_delete_path(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        path: String,
        recursive: bool,
    ) -> BoxFuture<'_, Result<McpSftpDeleteResult, McpBackendError>> {
        let _ = (path, recursive);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Renames or moves a remote path over multiplexed SFTP (R7).
    /// Called only AFTER interactive user approval succeeds.
    fn sftp_rename_path(
        &self,
        session_id: String,
        _reviewed: Option<shellune_core::EventTag>,
        from_path: String,
        to_path: String,
    ) -> BoxFuture<'_, Result<McpSftpRenameResult, McpBackendError>> {
        let _ = (from_path, to_path);
        Box::pin(async move {
            Err(McpBackendError::SftpUnavailable {
                session_id,
                reason: "SFTP backend is not wired yet".to_owned(),
            })
        })
    }

    /// Verifies that `host_id` exists and its protocol is supported before
    /// popping an approval prompt for `connect_host`, returning its desensitized summary (R7, R11).
    fn preflight_connect_host(
        &self,
        host_id: String,
    ) -> BoxFuture<'_, Result<McpHostSummary, McpBackendError>> {
        let _ = host_id;
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "connect_host is not wired yet".to_owned(),
            })
        })
    }

    /// Connects to a saved host via Shellune's local Vault/auth UI and returns
    /// only the desensitized [`McpSessionSummary`] (R7, R11).
    /// Called only AFTER interactive user approval succeeds.
    fn connect_host(
        &self,
        reviewed: McpHostSummary,
    ) -> BoxFuture<'_, Result<McpSessionSummary, McpBackendError>> {
        let _ = reviewed;
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "connect_host is not wired yet".to_owned(),
            })
        })
    }

    /// Reads zero-invasive system monitor resource metrics for `session_id` (read-only, R5, R9).
    fn read_monitor_metrics(
        &self,
        session_id: String,
        include_per_core: bool,
        include_disk_io: bool,
    ) -> BoxFuture<'_, Result<McpMonitorMetricsResult, McpBackendError>> {
        let _ = (session_id, include_per_core, include_disk_io);
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "read_monitor_metrics is not wired yet".to_owned(),
            })
        })
    }

    /// Lists bounded, secret-redacted processes for `session_id` (read-only, R5, R9).
    fn list_monitor_processes(
        &self,
        session_id: String,
        query: Option<String>,
        sort_by: McpMonitorProcessSort,
        limit: usize,
    ) -> BoxFuture<'_, Result<McpMonitorProcessesResult, McpBackendError>> {
        let _ = (session_id, query, sort_by, limit);
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "list_monitor_processes is not wired yet".to_owned(),
            })
        })
    }

    /// Lists containers, listening ports, and system services for `session_id` with
    /// per-module graceful degradation (read-only, R5, R9).
    fn list_monitor_runtime(
        &self,
        session_id: String,
        query: McpMonitorRuntimeQuery,
    ) -> BoxFuture<'_, Result<McpMonitorRuntimeResult, McpBackendError>> {
        let _ = (session_id, query);
        Box::pin(async move {
            Err(McpBackendError::Internal {
                reason: "list_monitor_runtime is not wired yet".to_owned(),
            })
        })
    }
}

/// Defense-in-depth bounded tail truncation on a [`BoundedTerminalText`] value.
///
/// Guarantees that the returned text never exceeds `max_lines` lines or
/// `max_bytes` UTF-8 bytes, never splits a multi-byte UTF-8 scalar value, and
/// sets `truncated = true` whenever any prefix lines or bytes are omitted.
#[must_use]
pub fn enforce_bounded_terminal_text(
    raw: BoundedTerminalText,
    max_lines: usize,
    max_bytes: usize,
) -> BoundedTerminalText {
    if max_lines == 0 || max_bytes == 0 {
        let had_content = !raw.text.is_empty() || raw.total_lines > 0;
        return BoundedTerminalText {
            text: String::new(),
            lines_returned: 0,
            total_lines: raw.total_lines,
            truncated: raw.truncated || had_content,
        };
    }

    if raw.text.is_empty() {
        return BoundedTerminalText {
            text: String::new(),
            lines_returned: 0,
            total_lines: raw.total_lines,
            truncated: raw.truncated,
        };
    }

    let all_lines: Vec<&str> = raw.text.split('\n').collect();
    let total_lines = raw.total_lines.max(all_lines.len());
    let mut truncated = raw.truncated;

    let tail_lines = if all_lines.len() > max_lines {
        truncated = true;
        &all_lines[all_lines.len() - max_lines..]
    } else {
        &all_lines[..]
    };

    // Pack lines from the bottom up until max_bytes is reached.
    let mut kept_rev: Vec<&str> = Vec::with_capacity(tail_lines.len());
    let mut used_bytes = 0usize;
    for (idx, line) in tail_lines.iter().rev().enumerate() {
        let separator = usize::from(!kept_rev.is_empty());
        if used_bytes + separator + line.len() <= max_bytes {
            kept_rev.push(line);
            used_bytes += separator + line.len();
        } else {
            truncated = true;
            if idx == 0 {
                // Even the single newest line exceeds max_bytes; keep its UTF-8-safe tail.
                let (tail_slice, _) = truncate_tail_utf8(line, max_bytes);
                if !tail_slice.is_empty() {
                    kept_rev.push(tail_slice);
                }
            }
            break;
        }
    }

    kept_rev.reverse();
    let lines_returned = kept_rev.len();
    let text = kept_rev.join("\n");
    BoundedTerminalText {
        text,
        lines_returned,
        total_lines,
        truncated,
    }
}

/// Slices the tail of `text` to at most `max_bytes` UTF-8 bytes without
/// splitting a Unicode scalar value. Returns `(slice, was_truncated)`.
#[must_use]
pub fn truncate_tail_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    if max_bytes == 0 {
        return ("", !text.is_empty());
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

/// Slices the prefix of `text` to at most `max_bytes` UTF-8 bytes without
/// splitting a Unicode scalar value. Returns `(slice, was_truncated)`.
#[must_use]
pub fn truncate_head_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    if max_bytes == 0 {
        return ("", !text.is_empty());
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}
