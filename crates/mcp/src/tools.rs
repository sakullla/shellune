//! Exact MCP tool catalog, strict argument validation, and approval-gated dispatch (R8, R10).
//!
//! Exposed tools (exactly 10):
//! * Read-only desensitized: `list_hosts`, `list_sessions`, `read_terminal_output`,
//!   `read_command_blocks`, `search_notes`, `get_note`
//! * Approval-gated write/exec: `insert_terminal_text`, `execute_terminal_command`,
//!   `create_note`, `append_note`
//!
//! Explicitly excluded (R10): no auto-connect/dial tools, no SFTP file mutation
//! tools, no Vault/credential read tools, and no auto-run/skip-approval parameter.

use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shellune_core::{
    GroupPath, HostId, MAX_NOTE_TAGS, NoteScope, SecretString, check_note_body, check_note_tag,
    check_note_title,
};
use tokio::sync::watch;
use uuid::Uuid;

use crate::approval::{
    ApprovalDecision, ApprovalGate, ApprovalOperation, ApprovalRequest, McpCallerInfo,
};
use crate::audit::{McpAuditEvent, McpAuditOutcome};
use crate::backend::{
    CreateNoteInput, DEFAULT_BLOCK_MAX_OUTPUT_BYTES, DEFAULT_COMMAND_BLOCKS_LIMIT,
    DEFAULT_READ_MAX_BYTES, DEFAULT_READ_MAX_LINES, DEFAULT_SEARCH_NOTES_LIMIT,
    MAX_BLOCK_MAX_OUTPUT_BYTES, MAX_COMMAND_BLOCKS_LIMIT, MAX_READ_MAX_BYTES, MAX_READ_MAX_LINES,
    MAX_SEARCH_NOTES_LIMIT, MAX_TERMINAL_INPUT_BYTES, McpBackend, McpTerminalOutput,
    SearchNotesQuery, enforce_bounded_terminal_text,
};
use crate::error::{ApprovalError, McpBackendError};

/// Default timeout waiting for interactive approval in the Shellune window (ADR-5).
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

/// Complete ordered list of tool names exposed by Shellune's MCP server.
pub const EXPOSED_TOOL_NAMES: &[&str] = &[
    "list_hosts",
    "list_sessions",
    "read_terminal_output",
    "read_command_blocks",
    "search_notes",
    "get_note",
    "insert_terminal_text",
    "execute_terminal_command",
    "create_note",
    "append_note",
];

/// Tool names that require interactive per-call user approval in the Shellune window.
pub const APPROVAL_GATED_TOOL_NAMES: &[&str] = &[
    "insert_terminal_text",
    "execute_terminal_command",
    "create_note",
    "append_note",
];

/// MCP `tools/list` entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    /// Unique tool name.
    pub name: String,
    /// Human- and LLM-readable description.
    pub description: String,
    /// JSON Schema for tool arguments.
    pub input_schema: Value,
    /// MCP tool safety annotations.
    pub annotations: ToolAnnotations,
}

/// MCP 2025-03-26 tool annotations describing read-only vs mutating behavior.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    /// Whether the tool does not modify any terminal, host, or note state.
    pub read_only_hint: bool,
    /// Whether the tool can perform destructive or external side effects.
    pub destructive_hint: bool,
    /// Whether repeating the call with identical arguments is idempotent.
    pub idempotent_hint: bool,
    /// Whether the tool interacts with external systems beyond Shellune's local state.
    pub open_world_hint: bool,
}

/// Outcome of calling one tool: either a JSON-RPC protocol error (unknown tool
/// or malformed arguments) or an MCP tool execution payload (`isError: false | true`).
#[derive(Debug)]
pub(crate) enum ToolCallOutcome {
    /// Valid tool invocation; contains the MCP `CallToolResult` JSON object.
    Result(Value),
    /// Unknown tool name or invalid arguments -> JSON-RPC `-32602 Invalid params`.
    InvalidParams(String),
}

/// Returns the exact 10-tool catalog exposed by `tools/list` (R8, R10).
#[must_use]
pub fn tool_catalog() -> Vec<ToolDefinition> {
    let read_only = ToolAnnotations {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
    };
    let terminal_draft = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: false,
    };
    let terminal_exec = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
    };
    let note_write = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: false,
    };

    vec![
        ToolDefinition {
            name: "list_hosts".to_owned(),
            description: "List desensitized metadata (id, name, protocol, address, port, group) for saved Shellune hosts. Never returns credentials or secrets.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive filter matching host name, address, protocol, or group."
                    },
                    "group": {
                        "type": "string",
                        "description": "Optional exact or prefix group path filter."
                    }
                },
                "additionalProperties": false
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "list_sessions".to_owned(),
            description: "List currently open Shellune sessions and split-pane states (read-only, desensitized).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "read_terminal_output".to_owned(),
            description: format!(
                "Read bounded plain-text scrollback tail from an open terminal session. Defaults to {DEFAULT_READ_MAX_LINES} lines (max {MAX_READ_MAX_LINES}) and {DEFAULT_READ_MAX_BYTES} UTF-8 bytes (max {MAX_READ_MAX_BYTES}), reporting whether output was truncated."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the open terminal session from list_sessions."
                    },
                    "max_lines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_MAX_LINES,
                        "default": DEFAULT_READ_MAX_LINES,
                        "description": "Maximum number of trailing lines to return."
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_MAX_BYTES,
                        "default": DEFAULT_READ_MAX_BYTES,
                        "description": "Maximum UTF-8 byte length of returned text."
                    }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "read_command_blocks".to_owned(),
            description: "Read recent OSC 133/633 shell-integration command blocks (command, exit code, cwd, bounded output) from an open terminal session.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the open terminal session from list_sessions."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_COMMAND_BLOCKS_LIMIT,
                        "default": DEFAULT_COMMAND_BLOCKS_LIMIT,
                        "description": "Maximum number of most recent command blocks to return."
                    },
                    "max_output_bytes_per_block": {
                        "type": "integer",
                        "minimum": 256,
                        "maximum": MAX_BLOCK_MAX_OUTPUT_BYTES,
                        "default": DEFAULT_BLOCK_MAX_OUTPUT_BYTES,
                        "description": "Maximum UTF-8 bytes of output retained per command block."
                    }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "search_notes".to_owned(),
            description: "Search Runbook notes by query, tag, host_id, or group_path when Runbook notes are enabled.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive free-text query matching title, body, tags, or group."
                    },
                    "tag": {
                        "type": "string",
                        "description": "Optional exact tag filter."
                    },
                    "host_id": {
                        "type": "string",
                        "description": "Optional saved host UUID filter."
                    },
                    "group_path": {
                        "type": "string",
                        "description": "Optional group path filter."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_NOTES_LIMIT,
                        "default": DEFAULT_SEARCH_NOTES_LIMIT,
                        "description": "Maximum number of notes to return."
                    }
                },
                "additionalProperties": false
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "get_note".to_owned(),
            description: "Read the full Markdown body and extracted code blocks of one Runbook note when Runbook notes are enabled.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": {
                        "type": "string",
                        "description": "Stable UUID of the note from search_notes."
                    }
                },
                "required": ["note_id"],
                "additionalProperties": false
            }),
            annotations: read_only,
        },
        ToolDefinition {
            name: "insert_terminal_text".to_owned(),
            description: "Insert single-line draft text (no line breaks or control/escape characters) into an open terminal session without pressing Enter. Requires explicit per-call human approval in the Shellune window. Use execute_terminal_command to run commands.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the open, live terminal session."
                    },
                    "text": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Exact single-line draft text to insert into the terminal input line (line breaks and control/escape characters are rejected)."
                    }
                },
                "required": ["session_id", "text"],
                "additionalProperties": false
            }),
            annotations: terminal_draft,
        },
        ToolDefinition {
            name: "execute_terminal_command".to_owned(),
            description: "Submit and execute a command in an open, live terminal session. Requires explicit per-call human approval in the Shellune window.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the open, live terminal session."
                    },
                    "command": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Exact command to run in the terminal."
                    }
                },
                "required": ["session_id", "command"],
                "additionalProperties": false
            }),
            annotations: terminal_exec,
        },
        ToolDefinition {
            name: "create_note".to_owned(),
            description: "Create a new plaintext Runbook note (never store secrets). Requires explicit per-call human approval in the Shellune window and Runbook notes to be enabled.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Note title (non-empty, no control characters)."
                    },
                    "body": {
                        "type": "string",
                        "description": "Markdown body of the Runbook note."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of tags."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional scope: 'global' (default), 'host:<uuid>', or 'group:<path>'."
                    }
                },
                "required": ["title", "body"],
                "additionalProperties": false
            }),
            annotations: note_write.clone(),
        },
        ToolDefinition {
            name: "append_note".to_owned(),
            description: "Append Markdown text to an existing Runbook note. Requires explicit per-call human approval in the Shellune window and Runbook notes to be enabled.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": {
                        "type": "string",
                        "description": "Stable UUID of the existing note."
                    },
                    "addition": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Markdown text to append to the note."
                    }
                },
                "required": ["note_id", "addition"],
                "additionalProperties": false
            }),
            annotations: note_write,
        },
    ]
}

// ---------------------------------------------------------------------------
// Strict argument types (`#[serde(deny_unknown_fields)]` prevents any hidden
// bypass fields such as `auto_approve` or `skip_approval` per R10).
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListHostsArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    group: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadTerminalOutputArgs {
    session_id: String,
    #[serde(default)]
    max_lines: Option<usize>,
    #[serde(default)]
    max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadCommandBlocksArgs {
    session_id: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    max_output_bytes_per_block: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchNotesArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    host_id: Option<String>,
    #[serde(default)]
    group_path: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetNoteArgs {
    note_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InsertTerminalTextArgs {
    session_id: String,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteTerminalCommandArgs {
    session_id: String,
    command: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateNoteArgs {
    title: String,
    body: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendNoteArgs {
    note_id: String,
    addition: String,
}

struct ToolDispatchResult {
    outcome: ToolCallOutcome,
    target_summary: Option<String>,
    audit_outcome: McpAuditOutcome,
    error_summary: Option<String>,
}

impl ToolDispatchResult {
    fn invalid_params(message: String) -> Self {
        Self {
            error_summary: Some(message.clone()),
            outcome: ToolCallOutcome::InvalidParams(message),
            target_summary: None,
            audit_outcome: McpAuditOutcome::Failed,
        }
    }

    fn read_ok(payload: Value, target_summary: Option<String>) -> Self {
        Self {
            outcome: ToolCallOutcome::Result(payload),
            target_summary,
            audit_outcome: McpAuditOutcome::ReadAllowed,
            error_summary: None,
        }
    }

    fn approved_ok(payload: Value, target_summary: Option<String>) -> Self {
        Self {
            outcome: ToolCallOutcome::Result(payload),
            target_summary,
            audit_outcome: McpAuditOutcome::Approved,
            error_summary: None,
        }
    }

    fn backend_err(error: &McpBackendError, target_summary: Option<String>) -> Self {
        Self {
            outcome: ToolCallOutcome::Result(tool_backend_error(error)),
            target_summary,
            audit_outcome: McpAuditOutcome::Failed,
            error_summary: Some(error.to_string()),
        }
    }

    fn approval_err(error: &ApprovalError, target_summary: Option<String>) -> Self {
        let (audit_outcome, error_summary) = match error {
            ApprovalError::Denied { reason } => (
                McpAuditOutcome::Denied,
                reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            ),
            ApprovalError::TimedOut { .. } => (McpAuditOutcome::TimedOut, Some(error.to_string())),
            ApprovalError::Cancelled | ApprovalError::Unavailable => {
                (McpAuditOutcome::Failed, Some(error.to_string()))
            }
        };
        Self {
            outcome: ToolCallOutcome::Result(tool_approval_error(error)),
            target_summary,
            audit_outcome,
            error_summary,
        }
    }
}

/// Dispatches one `tools/call` invocation to the backend and approval gate,
/// emitting one bounded, secret-free [`McpAuditEvent`] when an observer is attached.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_tool_call(
    tool_name: &str,
    raw_arguments: Value,
    caller: McpCallerInfo,
    backend: &dyn McpBackend,
    approval_gate: &dyn ApprovalGate,
    approval_timeout: Duration,
    audit_observer: Option<&(dyn Fn(McpAuditEvent) + Send + Sync)>,
    active_token: &RwLock<SecretString>,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
) -> ToolCallOutcome {
    let started = Instant::now();
    let caller_label = caller.display_label();

    let dispatched = dispatch_tool_call_inner(
        tool_name,
        raw_arguments,
        caller,
        backend,
        approval_gate,
        approval_timeout,
        shutdown_rx,
        session_closed_rx,
    )
    .await;

    if let Some(observer) = audit_observer {
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let event = {
            let token_guard = active_token
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            McpAuditEvent::build(
                &caller_label,
                tool_name,
                dispatched.target_summary.as_deref(),
                dispatched.audit_outcome,
                duration_ms,
                dispatched.error_summary.as_deref(),
                Some(&token_guard),
            )
        };
        observer(event);
    }

    dispatched.outcome
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn dispatch_tool_call_inner(
    tool_name: &str,
    raw_arguments: Value,
    caller: McpCallerInfo,
    backend: &dyn McpBackend,
    approval_gate: &dyn ApprovalGate,
    approval_timeout: Duration,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
) -> ToolDispatchResult {
    let args_value = if raw_arguments.is_null() {
        json!({})
    } else {
        raw_arguments
    };

    match tool_name {
        "list_hosts" => {
            let args: ListHostsArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            let target = args
                .group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|g| format!("group:{g}"));
            match backend.list_hosts(args.query, args.group).await {
                Ok(hosts) => {
                    ToolDispatchResult::read_ok(tool_ok(json!({ "hosts": hosts })), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "list_sessions" => {
            let _args: EmptyArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            match backend.list_sessions().await {
                Ok(sessions) => {
                    ToolDispatchResult::read_ok(tool_ok(json!({ "sessions": sessions })), None)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, None),
            }
        }
        "read_terminal_output" => {
            let args: ReadTerminalOutputArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            let max_lines = args
                .max_lines
                .unwrap_or(DEFAULT_READ_MAX_LINES)
                .clamp(1, MAX_READ_MAX_LINES);
            let max_bytes = args
                .max_bytes
                .unwrap_or(DEFAULT_READ_MAX_BYTES)
                .clamp(1, MAX_READ_MAX_BYTES);
            let target = Some(args.session_id.clone());

            match backend
                .read_terminal_output(args.session_id.clone(), max_lines, max_bytes)
                .await
            {
                Ok(raw) => {
                    let bounded = enforce_bounded_terminal_text(raw, max_lines, max_bytes);
                    let payload = McpTerminalOutput {
                        session_id: args.session_id,
                        text: bounded.text,
                        lines_returned: bounded.lines_returned,
                        total_lines: bounded.total_lines,
                        truncated: bounded.truncated,
                        max_lines_applied: max_lines,
                        max_bytes_applied: max_bytes,
                    };
                    ToolDispatchResult::read_ok(tool_ok_serialize(&payload), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "read_command_blocks" => {
            let args: ReadCommandBlocksArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            let limit = args
                .limit
                .unwrap_or(DEFAULT_COMMAND_BLOCKS_LIMIT)
                .clamp(1, MAX_COMMAND_BLOCKS_LIMIT);
            let max_output_bytes = args
                .max_output_bytes_per_block
                .unwrap_or(DEFAULT_BLOCK_MAX_OUTPUT_BYTES)
                .clamp(256, MAX_BLOCK_MAX_OUTPUT_BYTES);
            let target = Some(args.session_id.clone());

            match backend
                .read_command_blocks(args.session_id, limit, max_output_bytes)
                .await
            {
                Ok(response) => ToolDispatchResult::read_ok(tool_ok_serialize(&response), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "search_notes" => {
            let args: SearchNotesArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.host_id.is_some() && args.group_path.is_some() {
                return ToolDispatchResult::invalid_params(
                    "specify at most one of host_id or group_path".to_owned(),
                );
            }
            let scope_filter = match (args.host_id.as_deref(), args.group_path.as_deref()) {
                (Some(raw_host), None) => match parse_host_id(raw_host) {
                    Ok(host_id) => Some(NoteScope::Host { host_id }),
                    Err(msg) => return ToolDispatchResult::invalid_params(msg),
                },
                (None, Some(raw_group)) => match GroupPath::parse(raw_group) {
                    Ok(group_path) => Some(NoteScope::Group { group_path }),
                    Err(err) => {
                        return ToolDispatchResult::invalid_params(format!(
                            "invalid group_path: {err}"
                        ));
                    }
                },
                _ => None,
            };
            let limit = args
                .limit
                .unwrap_or(DEFAULT_SEARCH_NOTES_LIMIT)
                .clamp(1, MAX_SEARCH_NOTES_LIMIT);
            let tag = args.tag.filter(|t| !t.trim().is_empty());
            let target = scope_filter
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| tag.as_deref().map(|t| format!("#{t}")));
            let query = SearchNotesQuery {
                query: args.query.unwrap_or_default(),
                tag,
                scope_filter,
                limit,
            };
            match backend.search_notes(query).await {
                Ok(response) => ToolDispatchResult::read_ok(tool_ok_serialize(&response), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "get_note" => {
            let args: GetNoteArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.note_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params("note_id must not be empty".to_owned());
            }
            let fallback_target = Some(args.note_id.clone());
            match backend.get_note(args.note_id).await {
                Ok(detail) => {
                    let target = Some(if detail.title.trim().is_empty() {
                        detail.id.clone()
                    } else {
                        format!("{} ({})", detail.title, detail.id)
                    });
                    ToolDispatchResult::read_ok(tool_ok_serialize(&detail), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, fallback_target),
            }
        }
        "insert_terminal_text" => {
            let args: InsertTerminalTextArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if args.text.is_empty() {
                return ToolDispatchResult::invalid_params("text must not be empty".to_owned());
            }
            if args.text.len() > MAX_TERMINAL_INPUT_BYTES {
                return ToolDispatchResult::invalid_params(format!(
                    "text exceeds the {MAX_TERMINAL_INPUT_BYTES}-byte limit"
                ));
            }
            if shellune_terminal::paste_needs_confirmation(&args.text) {
                return ToolDispatchResult::invalid_params(
                    "insert_terminal_text only accepts single-line draft text without line breaks or control/escape characters; use execute_terminal_command to execute commands".to_owned(),
                );
            }
            let session_label = match backend
                .preflight_terminal_session(args.session_id.clone())
                .await
            {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.session_id));
                }
            };

            let operation = ApprovalOperation::InsertTerminalText {
                session_id: args.session_id.clone(),
                session_label,
                text: args.text.clone(),
            };
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                caller,
                operation,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target);
            }

            match backend
                .insert_terminal_text(args.session_id, args.text)
                .await
            {
                Ok(result) => ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "execute_terminal_command" => {
            let args: ExecuteTerminalCommandArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if args.command.trim().is_empty() {
                return ToolDispatchResult::invalid_params("command must not be empty".to_owned());
            }
            if args.command.len() > MAX_TERMINAL_INPUT_BYTES {
                return ToolDispatchResult::invalid_params(format!(
                    "command exceeds the {MAX_TERMINAL_INPUT_BYTES}-byte limit"
                ));
            }
            let session_label = match backend
                .preflight_terminal_session(args.session_id.clone())
                .await
            {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.session_id));
                }
            };

            let operation = ApprovalOperation::ExecuteTerminalCommand {
                session_id: args.session_id.clone(),
                session_label,
                command: args.command.clone(),
            };
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                caller,
                operation,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target);
            }

            match backend
                .execute_terminal_command(args.session_id, args.command)
                .await
            {
                Ok(result) => ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "create_note" => {
            let args: CreateNoteArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if let Err(problem) = check_note_title(&args.title) {
                return ToolDispatchResult::invalid_params(problem.to_string());
            }
            if let Err(problem) = check_note_body(&args.body) {
                return ToolDispatchResult::invalid_params(problem.to_string());
            }
            if args.tags.len() > MAX_NOTE_TAGS {
                return ToolDispatchResult::invalid_params(format!(
                    "a note can have at most {MAX_NOTE_TAGS} tags"
                ));
            }
            for tag in &args.tags {
                if let Err(problem) = check_note_tag(tag) {
                    return ToolDispatchResult::invalid_params(problem.to_string());
                }
            }
            let scope = match parse_note_scope(args.scope.as_deref()) {
                Ok(scope) => scope,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            let trimmed_title = args.title.trim().to_owned();
            let scope_label = scope.to_string();

            if let Err(error) = backend.preflight_notes_enabled().await {
                return ToolDispatchResult::backend_err(
                    &error,
                    Some(format!("{trimmed_title} [{scope_label}]")),
                );
            }

            let operation = ApprovalOperation::CreateNote {
                title: trimmed_title.clone(),
                tags: args.tags.clone(),
                scope: scope_label,
                body: args.body.clone(),
            };
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                caller,
                operation,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target);
            }

            let input = CreateNoteInput {
                title: trimmed_title,
                tags: args.tags,
                scope,
                body: args.body,
            };
            match backend.create_note(input).await {
                Ok(detail) => ToolDispatchResult::approved_ok(tool_ok_serialize(&detail), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        "append_note" => {
            let args: AppendNoteArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.note_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params("note_id must not be empty".to_owned());
            }
            if args.addition.trim().is_empty() {
                return ToolDispatchResult::invalid_params("addition must not be empty".to_owned());
            }
            if let Err(problem) = check_note_body(&args.addition) {
                return ToolDispatchResult::invalid_params(problem.to_string());
            }

            let note_title = match backend.preflight_append_note(args.note_id.clone()).await {
                Ok(title) => title,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.note_id));
                }
            };

            let operation = ApprovalOperation::AppendNote {
                note_id: args.note_id.clone(),
                note_title,
                addition: args.addition.clone(),
            };
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                caller,
                operation,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target);
            }

            match backend.append_note(args.note_id, args.addition).await {
                Ok(result) => ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target),
            }
        }
        other => ToolDispatchResult::invalid_params(format!("unknown tool '{other}'")),
    }
}

async fn await_approval(
    caller: McpCallerInfo,
    operation: ApprovalOperation,
    approval_gate: &dyn ApprovalGate,
    timeout: Duration,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
) -> Result<(), ApprovalError> {
    if *shutdown_rx.borrow() || *session_closed_rx.borrow() {
        return Err(ApprovalError::Cancelled);
    }

    let timeout_secs = timeout.as_secs().max(1);
    let request = ApprovalRequest {
        request_id: Uuid::new_v4(),
        caller,
        operation,
        timeout_secs,
    };

    let decision = {
        use std::future::Future as _;
        let mut shutdown_fut = std::pin::pin!(shutdown_rx.changed());
        let mut session_closed_fut = std::pin::pin!(session_closed_rx.changed());
        let mut sleep_fut = std::pin::pin!(tokio::time::sleep(timeout));
        let mut approval_fut = approval_gate.request_approval(request);

        enum WaitOutcome {
            Cancelled,
            TimedOut,
            Approval(Result<ApprovalDecision, ApprovalError>),
        }

        let outcome = std::future::poll_fn(|cx| {
            if shutdown_fut.as_mut().poll(cx).is_ready()
                || session_closed_fut.as_mut().poll(cx).is_ready()
            {
                return std::task::Poll::Ready(WaitOutcome::Cancelled);
            }
            if sleep_fut.as_mut().poll(cx).is_ready() {
                return std::task::Poll::Ready(WaitOutcome::TimedOut);
            }
            if let std::task::Poll::Ready(res) = approval_fut.as_mut().poll(cx) {
                return std::task::Poll::Ready(WaitOutcome::Approval(res));
            }
            std::task::Poll::Pending
        })
        .await;

        match outcome {
            WaitOutcome::Cancelled => return Err(ApprovalError::Cancelled),
            WaitOutcome::TimedOut => return Err(ApprovalError::TimedOut { timeout_secs }),
            WaitOutcome::Approval(res) => res?,
        }
    };

    match decision {
        ApprovalDecision::Approved => Ok(()),
        ApprovalDecision::Denied { reason } => Err(ApprovalError::Denied { reason }),
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(tool_name: &str, value: Value) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("invalid arguments for tool '{tool_name}': {error}"))
}

fn parse_host_id(raw: &str) -> Result<HostId, String> {
    let uuid = Uuid::parse_str(raw.trim()).map_err(|_| format!("invalid host_id '{raw}'"))?;
    Ok(HostId::from_uuid(uuid))
}

fn parse_note_scope(raw: Option<&str>) -> Result<NoteScope, String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(NoteScope::Global);
    };
    if text.eq_ignore_ascii_case("global") {
        return Ok(NoteScope::Global);
    }
    if let Some(host_str) = text.strip_prefix("host:") {
        let host_id = parse_host_id(host_str)?;
        return Ok(NoteScope::Host { host_id });
    }
    if let Some(group_str) = text.strip_prefix("group:") {
        let group_path =
            GroupPath::parse(group_str).map_err(|err| format!("invalid group scope: {err}"))?;
        return Ok(NoteScope::Group { group_path });
    }
    Err(format!(
        "invalid scope '{text}'; expected 'global', 'host:<uuid>', or 'group:<path>'"
    ))
}

fn tool_ok_serialize<T: Serialize>(value: &T) -> Value {
    match serde_json::to_value(value) {
        Ok(json_value) => tool_ok(json_value),
        Err(error) => tool_structured_error("internal_error", &error.to_string(), None),
    }
}

fn tool_ok(structured: Value) -> Value {
    tool_response(structured, false)
}

fn tool_response(structured: Value, is_error: bool) -> Value {
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_owned());
    let content = Value::Object(serde_json::Map::from_iter([
        ("type".into(), Value::from("text")),
        ("text".into(), Value::String(text)),
    ]));
    Value::Object(serde_json::Map::from_iter([
        ("content".into(), Value::Array(vec![content])),
        ("structuredContent".into(), structured),
        ("isError".into(), Value::Bool(is_error)),
    ]))
}

fn tool_backend_error(error: &McpBackendError) -> Value {
    tool_structured_error(error.code(), &error.to_string(), None)
}

fn tool_approval_error(error: &ApprovalError) -> Value {
    let detail = match error {
        ApprovalError::Denied { reason } => reason.as_deref(),
        _ => None,
    };
    tool_structured_error(error.code(), &error.to_string(), detail)
}

fn tool_structured_error(code: &str, message: &str, reason: Option<&str>) -> Value {
    let mut error_obj = serde_json::Map::new();
    error_obj.insert("code".to_owned(), Value::String(code.to_owned()));
    error_obj.insert("message".to_owned(), Value::String(message.to_owned()));
    if let Some(detail) = reason.map(str::trim).filter(|s| !s.is_empty()) {
        error_obj.insert("reason".to_owned(), Value::String(detail.to_owned()));
    }
    let structured = Value::Object({
        let mut root = serde_json::Map::new();
        root.insert("error".to_owned(), Value::Object(error_obj));
        root
    });
    tool_response(structured, true)
}
