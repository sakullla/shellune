//! Backend trait, desensitized data transfer objects, and bounded terminal
//! truncation helpers for Shellune's local MCP Server (R8, R10).

use serde::{Deserialize, Serialize};
use shellune_core::{ConnectionRecord, HostConfig, Note, NoteScope, extract_code_blocks};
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

/// Maximum UTF-8 bytes for a single note excerpt in `search_notes`.
pub const MAX_NOTE_EXCERPT_BYTES: usize = 240;

/// Hard upper limit on terminal draft/command payload size (64 KiB).
pub const MAX_TERMINAL_INPUT_BYTES: usize = 65_536;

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
    /// Wire protocol (`ssh`, `rdp`, `vnc`, `serial`).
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
}

impl McpHostSummary {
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
            },
            ConnectionRecord::Vnc(vnc) => Self {
                id: vnc.id().to_string(),
                name: vnc.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(vnc.address().to_owned()),
                port: Some(vnc.port().get()),
                group: record.group_text(),
            },
            ConnectionRecord::Serial(serial) => Self {
                id: serial.id().to_string(),
                name: serial.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(serial.device().to_owned()),
                port: None,
                group: record.group_text(),
            },
            ConnectionRecord::Telnet(telnet) => Self {
                id: telnet.id().to_string(),
                name: telnet.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(telnet.address().to_owned()),
                port: Some(telnet.port().get()),
                group: record.group_text(),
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
        }
    }
}

/// Desensitized summary of one open session / split pane in Shellune (R8).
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
    /// Session protocol (`local`, `ssh`, `serial`, `rdp`, `vnc`).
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
}

/// Bounded terminal scrollback tail returned by `read_terminal_output` (R8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTerminalOutput {
    /// Target session identifier.
    pub session_id: String,
    /// Plain-text tail joined by `\n`, bounded by `max_lines_applied` and `max_bytes_applied`.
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
}

/// One OSC 133/633 command block returned by `read_command_blocks` (R8).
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
    /// Working directory reported by shell integration, when known.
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
            cwd: None,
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

/// Result returned after approved `execute_terminal_command`.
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

/// Render-independent backend interface implemented by Shellune's application
/// controller (and by in-memory mocks in tests) to serve MCP tools (R8, R10).
///
/// Notice what is intentionally ABSENT from this trait (R10):
/// * no method to dial or open a new SSH/RDP/VNC/Serial connection;
/// * no method to read, write, upload, download, or delete SFTP files;
/// * no method to read Vault contents, passwords, private keys, or tokens.
pub trait McpBackend: Send + Sync + 'static {
    /// Lists desensitized metadata for saved hosts/connections.
    fn list_hosts(
        &self,
        query: Option<String>,
        group: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<McpHostSummary>, McpBackendError>>;

    /// Lists currently open sessions and their split-pane state.
    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<McpSessionSummary>, McpBackendError>>;

    /// Reads bounded plain-text scrollback tail from a live terminal session.
    fn read_terminal_output(
        &self,
        session_id: String,
        max_lines: usize,
        max_bytes: usize,
    ) -> BoxFuture<'_, Result<BoundedTerminalText, McpBackendError>>;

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

    /// Verifies that `session_id` exists, is live, and supports terminal I/O
    /// before popping an interactive approval prompt, returning its display label.
    fn preflight_terminal_session(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>>;

    /// Verifies that the Runbook Notes module is enabled before popping an
    /// interactive approval prompt for `create_note`.
    fn preflight_notes_enabled(&self) -> BoxFuture<'_, Result<(), McpBackendError>>;

    /// Verifies that the Runbook Notes module is enabled and `note_id` exists
    /// before popping an approval prompt for `append_note`, returning its title.
    fn preflight_append_note(
        &self,
        note_id: String,
    ) -> BoxFuture<'_, Result<String, McpBackendError>>;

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

    /// Creates and persists a new Runbook note.
    /// Called only AFTER interactive user approval succeeds.
    fn create_note(
        &self,
        input: CreateNoteInput,
    ) -> BoxFuture<'_, Result<McpNoteDetail, McpBackendError>>;

    /// Appends Markdown text to an existing Runbook note and persists it.
    /// Called only AFTER interactive user approval succeeds.
    fn append_note(
        &self,
        note_id: String,
        addition: String,
    ) -> BoxFuture<'_, Result<AppendNoteResult, McpBackendError>>;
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
