//! Exact MCP tool catalog, strict argument validation, output schemas,
//! secret redaction, and approval-gated dispatch (R5, R7, R8, R10, R11).
//!
//! Exposed tools (23 total):
//! * Read-only desensitized (12): `list_hosts`, `list_sessions`,
//!   `read_terminal_output`, `read_command_blocks`, `search_notes`, `get_note`,
//!   `list_snippets`, `sftp_list_dir`, `sftp_read_file`,
//!   `read_monitor_metrics`, `list_monitor_processes`, `list_monitor_runtime`
//! * Approval-gated write/exec/connect (11): `insert_terminal_text`,
//!   `execute_terminal_command`, `create_note`, `update_note`, `append_note`,
//!   `sftp_write_file`, `sftp_upload_file`, `sftp_download_file`,
//!   `sftp_delete_path`, `sftp_rename_path`, `connect_host`
//!
//! Explicitly excluded (R10, R11): zero Vault/credential read tools and zero
//! auto-run or skip-approval bypass parameters.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shellune_core::tool_policy::{Capability, DenyReason, PolicyDecision};
use shellune_core::{
    GroupPath, HostId, MAX_NOTE_TAGS, NoteScope, SecretString, check_note_body, check_note_tag,
    check_note_title,
};
use tokio::sync::watch;
use uuid::Uuid;

use crate::approval::{
    ApprovalContext, ApprovalDecision, ApprovalGate, ApprovalOperation, ApprovalRequest,
    EditedApprovalPayload, McpCallerInfo, McpToolPolicy, SftpWriteDiff, SftpWritePreview,
    assess_approval_risk_with_context,
};
use crate::audit::{McpAuditEvent, McpAuditOutcome};
use crate::backend::{
    CommandStatus, CreateNoteInput, DEFAULT_BLOCK_MAX_OUTPUT_BYTES, DEFAULT_COMMAND_BLOCKS_LIMIT,
    DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS, DEFAULT_LIST_SNIPPETS_LIMIT,
    DEFAULT_MONITOR_PROCESSES_LIMIT, DEFAULT_MONITOR_RUNTIME_LIMIT, DEFAULT_READ_MAX_BYTES,
    DEFAULT_READ_MAX_LINES, DEFAULT_SEARCH_NOTES_LIMIT, DEFAULT_SFTP_LIST_LIMIT,
    DEFAULT_SFTP_READ_MAX_BYTES, ExecuteCommandOptions, MAX_BLOCK_MAX_OUTPUT_BYTES,
    MAX_COMMAND_BLOCKS_LIMIT, MAX_EXECUTE_WAIT_TIMEOUT_SECS, MAX_LIST_SNIPPETS_LIMIT,
    MAX_MONITOR_PROCESSES_LIMIT, MAX_MONITOR_RUNTIME_LIMIT, MAX_READ_MAX_BYTES, MAX_READ_MAX_LINES,
    MAX_SEARCH_NOTES_LIMIT, MAX_SFTP_LIST_LIMIT, MAX_SFTP_READ_MAX_BYTES, MAX_SFTP_WRITE_BYTES,
    MAX_TERMINAL_INPUT_BYTES, McpBackend, McpMonitorProcessSort, McpMonitorRuntimeQuery,
    McpTerminalOutput, SearchNotesQuery, UpdateNoteInput, enforce_bounded_terminal_text,
};
use crate::error::{ApprovalError, McpBackendError};
use crate::redact::redact_sensitive_text_with_secret;

/// Default timeout waiting for interactive approval in the Shellune window (ADR-5).
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

/// Structured tool error code returned when the user's tool policy refuses a call (R4).
pub const POLICY_DENIED_CODE: &str = "policy_denied";

/// Prefix of the error message returned when the user's tool policy refuses a call.
const POLICY_DENIED_PREFIX: &str = "refused by the Shellune tool policy: ";

/// Complete ordered list of tool names exposed by Shellune's MCP server.
pub const EXPOSED_TOOL_NAMES: &[&str] = &[
    "list_hosts",
    "list_sessions",
    "read_terminal_output",
    "read_command_blocks",
    "search_notes",
    "get_note",
    "list_snippets",
    "sftp_list_dir",
    "sftp_read_file",
    "read_monitor_metrics",
    "list_monitor_processes",
    "list_monitor_runtime",
    "insert_terminal_text",
    "execute_terminal_command",
    "create_note",
    "update_note",
    "append_note",
    "sftp_write_file",
    "sftp_upload_file",
    "sftp_download_file",
    "sftp_delete_path",
    "sftp_rename_path",
    "connect_host",
];

/// Tool names gated by the user's tool policy: depending on it a call is refused,
/// runs, or waits for approval in the Shellune window (high-risk calls always ask).
pub const APPROVAL_GATED_TOOL_NAMES: &[&str] = &[
    "insert_terminal_text",
    "execute_terminal_command",
    "create_note",
    "update_note",
    "append_note",
    "sftp_write_file",
    "sftp_upload_file",
    "sftp_download_file",
    "sftp_delete_path",
    "sftp_rename_path",
    "connect_host",
];

/// Note-module tool names hidden dynamically when Runbook Notes are disabled (R7).
const NOTE_TOOL_NAMES: &[&str] = &[
    "search_notes",
    "get_note",
    "create_note",
    "update_note",
    "append_note",
];

/// MCP `tools/list` entry (MCP `2025-06-18` with `outputSchema`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    /// Unique tool name.
    pub name: String,
    /// Human- and LLM-readable description.
    pub description: String,
    /// JSON Schema for tool arguments.
    pub input_schema: Value,
    /// JSON Schema for structured tool output (`structuredContent`, MCP `2025-06-18`).
    pub output_schema: Value,
    /// MCP tool safety annotations.
    pub annotations: ToolAnnotations,
}

/// MCP tool annotations describing read-only vs mutating behavior.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    /// Whether the tool does not modify any terminal, host, file, or note state.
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

/// Returns the full 23-tool catalog exposed by `tools/list` when all modules are enabled (R5, R7, R8).
#[must_use]
pub fn tool_catalog() -> Vec<ToolDefinition> {
    tool_catalog_for(true)
}

/// Returns the dynamic tool catalog filtered by module state (hides note tools
/// when `notes_enabled == false`, R7).
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn tool_catalog_for(notes_enabled: bool) -> Vec<ToolDefinition> {
    let read_only = ToolAnnotations {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
    };
    let sftp_read = ToolAnnotations {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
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
    let sftp_write = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
    };
    let sftp_destructive = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
    };
    let connect_op = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
    };

    let session_summary_schema = || {
        json!({
            "type": "object",
            "properties": {
                "session_id": { "type": "string" },
                "pane_id": { "type": "string" },
                "tab_id": { "type": "string" },
                "tab_title": { "type": "string" },
                "title": { "type": "string" },
                "protocol": { "type": "string" },
                "host_id": { "type": "string" },
                "host_name": { "type": "string" },
                "is_live": { "type": "boolean" },
                "is_active": { "type": "boolean" },
                "split_pane_count": { "type": "integer" },
                "supports_terminal_io": { "type": "boolean" },
                "cwd": { "type": "string" },
                "is_alternate_screen": { "type": "boolean" }
            },
            "required": [
                "session_id", "pane_id", "tab_id", "tab_title", "title",
                "protocol", "is_live", "is_active", "split_pane_count",
                "supports_terminal_io", "is_alternate_screen"
            ]
        })
    };

    let note_detail_schema = || {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "title": { "type": "string" },
                "tags": { "type": "array", "items": { "type": "string" } },
                "scope": { "type": "string" },
                "body": { "type": "string" },
                "updated_unix": { "type": "integer" },
                "code_blocks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "index": { "type": "integer" },
                            "language": { "type": "string" },
                            "code": { "type": "string" }
                        },
                        "required": ["index", "code"]
                    }
                }
            },
            "required": ["id", "title", "tags", "scope", "body", "updated_unix", "code_blocks"]
        })
    };

    let sftp_transfer_schema = || {
        json!({
            "type": "object",
            "properties": {
                "session_id": { "type": "string" },
                "local_path": { "type": "string" },
                "remote_path": { "type": "string" },
                "bytes_transferred": { "type": "integer" }
            },
            "required": ["session_id", "local_path", "remote_path", "bytes_transferred"]
        })
    };

    let all = vec![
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "hosts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "name": { "type": "string" },
                                "protocol": { "type": "string" },
                                "address": { "type": "string" },
                                "port": { "type": "integer" },
                                "group": { "type": "string" }
                            },
                            "required": ["id", "name", "protocol"]
                        }
                    }
                },
                "required": ["hosts"]
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "list_sessions".to_owned(),
            description: "List currently open Shellune sessions and split-pane states, including live status, working directory, and alternate-screen TUI mode (read-only, desensitized).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "sessions": {
                        "type": "array",
                        "items": session_summary_schema()
                    }
                },
                "required": ["sessions"]
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "read_terminal_output".to_owned(),
            description: format!(
                "Read bounded, secret-redacted plain-text scrollback tail from an open or disconnected terminal pane. Defaults to {DEFAULT_READ_MAX_LINES} lines (max {MAX_READ_MAX_LINES}) and {DEFAULT_READ_MAX_BYTES} UTF-8 bytes (max {MAX_READ_MAX_BYTES}), reporting truncation, liveness, and redaction."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the terminal session from list_sessions."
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "text": { "type": "string" },
                    "lines_returned": { "type": "integer" },
                    "total_lines": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "max_lines_applied": { "type": "integer" },
                    "max_bytes_applied": { "type": "integer" },
                    "is_live": { "type": "boolean" },
                    "redacted": { "type": "boolean" }
                },
                "required": [
                    "session_id", "text", "lines_returned", "total_lines",
                    "truncated", "max_lines_applied", "max_bytes_applied",
                    "is_live", "redacted"
                ]
            }),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "read_command_blocks".to_owned(),
            description: "Read recent OSC 133/633 shell-integration command blocks (command, exit code, OSC 7 cwd, bounded redacted output) from an open or disconnected terminal session.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of the terminal session from list_sessions."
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "blocks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "integer" },
                                "command": { "type": "string" },
                                "output": { "type": "string" },
                                "output_truncated": { "type": "boolean" },
                                "status": { "type": "string" },
                                "exit_code": { "type": "integer" },
                                "cwd": { "type": "string" },
                                "duration_ms": { "type": "integer" }
                            },
                            "required": ["id", "command", "output", "output_truncated", "status"]
                        }
                    },
                    "total_blocks": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "redacted": { "type": "boolean" },
                    "is_live": { "type": "boolean" }
                },
                "required": ["session_id", "blocks", "total_blocks", "truncated", "redacted"]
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "notes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "title": { "type": "string" },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "scope": { "type": "string" },
                                "updated_unix": { "type": "integer" },
                                "excerpt": { "type": "string" }
                            },
                            "required": ["id", "title", "tags", "scope", "updated_unix", "excerpt"]
                        }
                    },
                    "total_matched": { "type": "integer" },
                    "truncated": { "type": "boolean" }
                },
                "required": ["notes", "total_matched", "truncated"]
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
            output_schema: note_detail_schema(),
            annotations: read_only.clone(),
        },
        ToolDefinition {
            name: "list_snippets".to_owned(),
            description: "List read-only saved shortcut command snippets with optional query, tag, or folder filters.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive query matching snippet name, body, tags, or folder."
                    },
                    "tag": {
                        "type": "string",
                        "description": "Optional exact tag filter."
                    },
                    "folder": {
                        "type": "string",
                        "description": "Optional exact or prefix folder path filter."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIST_SNIPPETS_LIMIT,
                        "default": DEFAULT_LIST_SNIPPETS_LIMIT,
                        "description": "Maximum number of snippets to return."
                    }
                },
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "snippets": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "name": { "type": "string" },
                                "body": { "type": "string" },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "folder": { "type": "string" }
                            },
                            "required": ["id", "name", "body"]
                        }
                    },
                    "total_matched": { "type": "integer" },
                    "truncated": { "type": "boolean" }
                },
                "required": ["snippets", "total_matched", "truncated"]
            }),
            annotations: read_only,
        },
        ToolDefinition {
            name: "sftp_list_dir".to_owned(),
            description: format!(
                "List directory entries over an already-authenticated SSH session's multiplexed SFTP channel (read-only, max {MAX_SFTP_LIST_LIMIT} entries, zero Vault credential access)."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Remote directory path to list (for example '.' or '/etc/nginx')."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SFTP_LIST_LIMIT,
                        "default": DEFAULT_SFTP_LIST_LIMIT,
                        "description": "Maximum number of directory entries to return."
                    }
                },
                "required": ["session_id", "path"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "path": { "type": "string" },
                    "entries": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "path": { "type": "string" },
                                "kind": { "type": "string" },
                                "size": { "type": "integer" },
                                "permissions": { "type": "integer" },
                                "modified_unix": { "type": "integer" }
                            },
                            "required": ["name", "path", "kind", "size"]
                        }
                    },
                    "total_entries": { "type": "integer" },
                    "truncated": { "type": "boolean" }
                },
                "required": ["session_id", "path", "entries", "total_entries", "truncated"]
            }),
            annotations: sftp_read.clone(),
        },
        ToolDefinition {
            name: "sftp_read_file".to_owned(),
            description: format!(
                "Read a bounded, secret-redacted UTF-8 text file over an already-authenticated SSH session's multiplexed SFTP channel (max {MAX_SFTP_READ_MAX_BYTES} bytes; rejects binary files)."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Remote file path to read."
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SFTP_READ_MAX_BYTES,
                        "default": DEFAULT_SFTP_READ_MAX_BYTES,
                        "description": "Maximum UTF-8 bytes to read from the remote file."
                    }
                },
                "required": ["session_id", "path"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "bytes_read": { "type": "integer" },
                    "total_bytes": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "redacted": { "type": "boolean" }
                },
                "required": ["session_id", "path", "content", "bytes_read", "total_bytes", "truncated", "redacted"]
            }),
            annotations: sftp_read.clone(),
        },
        ToolDefinition {
            name: "read_monitor_metrics".to_owned(),
            description: "Read zero-invasive system monitor resource metrics (host info, CPU%, optional per-core CPU, memory, swap, disk mounts, block-device disk I/O, and network rates) for a local or SSH session without writing anything to the host.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a monitored local or SSH session from list_sessions."
                    },
                    "include_per_core": {
                        "type": "boolean",
                        "default": false,
                        "description": "Optional flag to include per-core CPU utilization rows when available."
                    },
                    "include_disk_io": {
                        "type": "boolean",
                        "default": true,
                        "description": "Optional flag to include block-device disk I/O throughput rows when available."
                    }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "captured_at_ms": { "type": "integer" },
                    "hostname": { "type": "string" },
                    "os_name": { "type": "string" },
                    "kernel": { "type": "string" },
                    "arch": { "type": "string" },
                    "uptime_secs": { "type": "integer" },
                    "load_avg": { "type": "array", "items": { "type": "number" } },
                    "cpu_cores": { "type": "integer" },
                    "cpu_percent": { "type": "number" },
                    "per_core_cpu": { "type": "array", "items": { "type": "object" } },
                    "per_core_status": { "type": "string" },
                    "memory": { "type": "object" },
                    "swap": { "type": "object" },
                    "disks": { "type": "array", "items": { "type": "object" } },
                    "disk_io": { "type": "array", "items": { "type": "object" } },
                    "disk_io_status": { "type": "string" },
                    "network": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["session_id", "captured_at_ms", "disks", "network"]
            }),
            annotations: sftp_read.clone(),
        },
        ToolDefinition {
            name: "list_monitor_processes".to_owned(),
            description: format!(
                "List bounded, secret-redacted running processes (pid, ppid, user, state, cpu%, mem%, rss, command line) for a monitored local or SSH session (default {DEFAULT_MONITOR_PROCESSES_LIMIT}, max {MAX_MONITOR_PROCESSES_LIMIT}; strictly read-only)."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a monitored local or SSH session from list_sessions."
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive filter matching process command, arguments, user, or PID."
                    },
                    "sort_by": {
                        "type": "string",
                        "enum": ["cpu", "memory", "pid", "name"],
                        "default": "cpu",
                        "description": "Sort order for returned processes."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_MONITOR_PROCESSES_LIMIT,
                        "default": DEFAULT_MONITOR_PROCESSES_LIMIT,
                        "description": "Maximum number of processes to return."
                    }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "captured_at_ms": { "type": "integer" },
                    "processes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "pid": { "type": "integer" },
                                "ppid": { "type": "integer" },
                                "user": { "type": "string" },
                                "state": { "type": "string" },
                                "cpu_percent": { "type": "number" },
                                "mem_percent": { "type": "number" },
                                "rss_kib": { "type": "integer" },
                                "elapsed": { "type": "string" },
                                "command": { "type": "string" },
                                "command_line": { "type": "string" }
                            },
                            "required": ["pid", "user", "state", "command", "command_line"]
                        }
                    },
                    "total_matched": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "redacted": { "type": "boolean" }
                },
                "required": ["session_id", "captured_at_ms", "processes", "total_matched", "truncated", "redacted"]
            }),
            annotations: sftp_read.clone(),
        },
        ToolDefinition {
            name: "list_monitor_runtime".to_owned(),
            description: format!(
                "Read bounded, secret-redacted runtime state (Docker/Podman containers with live stats and structured ports, listening network ports/connections, and system services) for a monitored local or SSH session with per-module graceful degradation (default {DEFAULT_MONITOR_RUNTIME_LIMIT}, max {MAX_MONITOR_RUNTIME_LIMIT} per section; strictly read-only)."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a monitored local or SSH session from list_sessions."
                    },
                    "include_containers": {
                        "type": "boolean",
                        "default": true,
                        "description": "Optional flag to include container summaries and live stats when available."
                    },
                    "include_ports": {
                        "type": "boolean",
                        "default": true,
                        "description": "Optional flag to include listening ports and network connections when available."
                    },
                    "include_services": {
                        "type": "boolean",
                        "default": true,
                        "description": "Optional flag to include system services when available."
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive filter applied across containers, ports, and services."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_MONITOR_RUNTIME_LIMIT,
                        "default": DEFAULT_MONITOR_RUNTIME_LIMIT,
                        "description": "Maximum entries returned per runtime section."
                    }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "captured_at_ms": { "type": "integer" },
                    "containers_status": { "type": "string" },
                    "containers_reason": { "type": "string" },
                    "containers_engine": { "type": "string" },
                    "containers": { "type": "array", "items": { "type": "object" } },
                    "ports_status": { "type": "string" },
                    "ports_reason": { "type": "string" },
                    "ports": { "type": "array", "items": { "type": "object" } },
                    "services_status": { "type": "string" },
                    "services_reason": { "type": "string" },
                    "services_manager": { "type": "string" },
                    "services": { "type": "array", "items": { "type": "object" } },
                    "truncated": { "type": "boolean" },
                    "redacted": { "type": "boolean" }
                },
                "required": [
                    "session_id", "captured_at_ms",
                    "containers_status", "containers",
                    "ports_status", "ports",
                    "services_status", "services",
                    "truncated", "redacted"
                ]
            }),
            annotations: sftp_read,
        },
        ToolDefinition {
            name: "insert_terminal_text".to_owned(),
            description: "Insert single-line draft text (no line breaks or control/escape characters) into an open terminal session without pressing Enter. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window. Use execute_terminal_command to run commands.".to_owned(),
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "inserted_bytes": { "type": "integer" },
                    "executed": { "type": "boolean" }
                },
                "required": ["session_id", "inserted_bytes", "executed"]
            }),
            annotations: terminal_draft,
        },
        ToolDefinition {
            name: "execute_terminal_command".to_owned(),
            description: format!(
                "Submit and execute a command in an open, live terminal session. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window. Optionally set wait_for_completion=true (up to {MAX_EXECUTE_WAIT_TIMEOUT_SECS}s) to capture exit code and redacted output."
            ),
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
                    },
                    "wait_for_completion": {
                        "type": "boolean",
                        "default": false,
                        "description": "Optional flag to wait for command completion via OSC 133/633 block or output-idle window."
                    },
                    "wait_timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_EXECUTE_WAIT_TIMEOUT_SECS,
                        "default": DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS,
                        "description": "Optional maximum seconds to wait when wait_for_completion is true (capped at 30)."
                    }
                },
                "required": ["session_id", "command"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "submitted": { "type": "boolean" },
                    "command": { "type": "string" },
                    "hint": { "type": "string" },
                    "completed": { "type": "boolean" },
                    "exit_code": { "type": "integer" },
                    "output": { "type": "string" },
                    "output_truncated": { "type": "boolean" },
                    "completion_source": { "type": "string" },
                    "timed_out": { "type": "boolean" },
                    "duration_ms": { "type": "integer" },
                    "redacted": { "type": "boolean" }
                },
                "required": ["session_id", "submitted", "command", "hint", "redacted"]
            }),
            annotations: terminal_exec,
        },
        ToolDefinition {
            name: "create_note".to_owned(),
            description: "Create a new plaintext Runbook note (never store secrets). Requires Runbook notes to be enabled. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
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
            output_schema: note_detail_schema(),
            annotations: note_write.clone(),
        },
        ToolDefinition {
            name: "update_note".to_owned(),
            description: "Replace the title, tags, and Markdown body of an existing Runbook note. Requires Runbook notes to be enabled. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": {
                        "type": "string",
                        "description": "Stable UUID of the existing note."
                    },
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Replacement note title (non-empty, no control characters)."
                    },
                    "body": {
                        "type": "string",
                        "description": "Replacement Markdown body of the note."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Replacement list of tags."
                    }
                },
                "required": ["note_id", "title", "body"],
                "additionalProperties": false
            }),
            output_schema: note_detail_schema(),
            annotations: note_write.clone(),
        },
        ToolDefinition {
            name: "append_note".to_owned(),
            description: "Append Markdown text to an existing Runbook note. Requires Runbook notes to be enabled. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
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
            output_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string" },
                    "title": { "type": "string" },
                    "appended_bytes": { "type": "integer" }
                },
                "required": ["note_id", "title", "appended_bytes"]
            }),
            annotations: note_write,
        },
        ToolDefinition {
            name: "sftp_write_file".to_owned(),
            description: format!(
                "Write UTF-8 text to a remote file over an existing SSH session's multiplexed SFTP channel (max {MAX_SFTP_WRITE_BYTES} bytes). Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Remote file path to create or overwrite."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full UTF-8 text content to write."
                    }
                },
                "required": ["session_id", "path", "content"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "path": { "type": "string" },
                    "bytes_written": { "type": "integer" },
                    "existed_before": { "type": "boolean" }
                },
                "required": ["session_id", "path", "bytes_written", "existed_before"]
            }),
            annotations: sftp_write.clone(),
        },
        ToolDefinition {
            name: "sftp_upload_file".to_owned(),
            description: "Upload a local file to a remote path over an existing SSH session's multiplexed SFTP channel. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "local_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Source file path on the local machine."
                    },
                    "remote_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Destination file path on the remote host."
                    }
                },
                "required": ["session_id", "local_path", "remote_path"],
                "additionalProperties": false
            }),
            output_schema: sftp_transfer_schema(),
            annotations: sftp_write.clone(),
        },
        ToolDefinition {
            name: "sftp_download_file".to_owned(),
            description: "Download a remote file to a local path over an existing SSH session's multiplexed SFTP channel. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "remote_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Source file path on the remote host."
                    },
                    "local_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Destination file path on the local machine."
                    }
                },
                "required": ["session_id", "remote_path", "local_path"],
                "additionalProperties": false
            }),
            output_schema: sftp_transfer_schema(),
            annotations: sftp_write.clone(),
        },
        ToolDefinition {
            name: "sftp_delete_path".to_owned(),
            description: "Delete a remote file or directory over an existing SSH session's multiplexed SFTP channel. Always flagged high-risk, so it always asks for approval in the Shellune window whatever the tool policy.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Remote file or directory path to delete."
                    },
                    "recursive": {
                        "type": "boolean",
                        "default": false,
                        "description": "Whether to recursively delete a non-empty directory."
                    }
                },
                "required": ["session_id", "path"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "path": { "type": "string" },
                    "kind": { "type": "string" },
                    "removed_paths": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["session_id", "path", "kind", "removed_paths"]
            }),
            annotations: sftp_destructive,
        },
        ToolDefinition {
            name: "sftp_rename_path".to_owned(),
            description: "Rename or move a remote file or directory over an existing SSH session's multiplexed SFTP channel. Approval follows the user's Shellune tool policy; high-risk calls always ask in the Shellune window.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Identifier of a live SSH session from list_sessions."
                    },
                    "from_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Existing remote path."
                    },
                    "to_path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "New remote path."
                    }
                },
                "required": ["session_id", "from_path", "to_path"],
                "additionalProperties": false
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "from_path": { "type": "string" },
                    "to_path": { "type": "string" }
                },
                "required": ["session_id", "from_path", "to_path"]
            }),
            annotations: sftp_write,
        },
        ToolDefinition {
            name: "connect_host".to_owned(),
            description: "Open a session to a saved Shellune host using Shellune's local Vault and authentication UI. Approval follows the user's Shellune tool policy (high-risk calls always ask in the Shellune window). Returns only a desensitized session summary (never credentials).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": {
                        "type": "string",
                        "description": "Stable UUID of the saved host from list_hosts."
                    }
                },
                "required": ["host_id"],
                "additionalProperties": false
            }),
            output_schema: session_summary_schema(),
            annotations: connect_op,
        },
    ];

    if notes_enabled {
        all
    } else {
        all.into_iter()
            .filter(|tool| !NOTE_TOOL_NAMES.contains(&tool.name.as_str()))
            .collect()
    }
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

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListSnippetsArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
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
    #[serde(default)]
    wait_for_completion: Option<bool>,
    #[serde(default)]
    wait_timeout_secs: Option<u64>,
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
struct UpdateNoteArgs {
    note_id: String,
    title: String,
    body: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendNoteArgs {
    note_id: String,
    addition: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpListDirArgs {
    session_id: String,
    path: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpReadFileArgs {
    session_id: String,
    path: String,
    #[serde(default)]
    max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpWriteFileArgs {
    session_id: String,
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpUploadFileArgs {
    session_id: String,
    local_path: String,
    remote_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpDownloadFileArgs {
    session_id: String,
    remote_path: String,
    local_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpDeletePathArgs {
    session_id: String,
    path: String,
    #[serde(default)]
    recursive: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SftpRenamePathArgs {
    session_id: String,
    from_path: String,
    to_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectHostArgs {
    host_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadMonitorMetricsArgs {
    session_id: String,
    #[serde(default)]
    include_per_core: Option<bool>,
    #[serde(default)]
    include_disk_io: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListMonitorProcessesArgs {
    session_id: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    sort_by: Option<McpMonitorProcessSort>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListMonitorRuntimeArgs {
    session_id: String,
    #[serde(default)]
    include_containers: Option<bool>,
    #[serde(default)]
    include_ports: Option<bool>,
    #[serde(default)]
    include_services: Option<bool>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

struct ToolDispatchResult {
    outcome: ToolCallOutcome,
    target_summary: Option<String>,
    audit_outcome: McpAuditOutcome,
    error_summary: Option<String>,
    high_risk: bool,
}

impl ToolDispatchResult {
    fn invalid_params(message: String) -> Self {
        Self {
            error_summary: Some(message.clone()),
            outcome: ToolCallOutcome::InvalidParams(message),
            target_summary: None,
            audit_outcome: McpAuditOutcome::Failed,
            high_risk: false,
        }
    }

    fn read_ok(payload: Value, target_summary: Option<String>) -> Self {
        Self {
            outcome: ToolCallOutcome::Result(payload),
            target_summary,
            audit_outcome: McpAuditOutcome::ReadAllowed,
            error_summary: None,
            high_risk: false,
        }
    }

    fn policy_denied(
        reason: &dyn std::fmt::Display,
        target_summary: Option<String>,
        high_risk: bool,
    ) -> Self {
        let message = format!("{POLICY_DENIED_PREFIX}{reason}");
        Self {
            outcome: ToolCallOutcome::Result(tool_structured_error(
                POLICY_DENIED_CODE,
                &message,
                None,
            )),
            target_summary,
            audit_outcome: McpAuditOutcome::Denied,
            error_summary: Some(message),
            high_risk,
        }
    }

    fn approved_ok(payload: Value, target_summary: Option<String>, high_risk: bool) -> Self {
        Self {
            outcome: ToolCallOutcome::Result(payload),
            target_summary,
            audit_outcome: McpAuditOutcome::Approved,
            error_summary: None,
            high_risk,
        }
    }

    fn backend_err(
        error: &McpBackendError,
        target_summary: Option<String>,
        high_risk: bool,
    ) -> Self {
        if let McpBackendError::PolicyDenied { reason } = error {
            return Self::policy_denied(reason, target_summary, high_risk);
        }
        Self {
            outcome: ToolCallOutcome::Result(tool_backend_error(error)),
            target_summary,
            audit_outcome: if matches!(error, McpBackendError::RequestCancelled) {
                McpAuditOutcome::Cancelled
            } else {
                McpAuditOutcome::Failed
            },
            error_summary: Some(error.to_string()),
            high_risk,
        }
    }

    fn approval_err(error: &GateError, target_summary: Option<String>, high_risk: bool) -> Self {
        let error = match error {
            GateError::Approval(error) => error,
            GateError::Policy(reason) => {
                return Self::policy_denied(reason, target_summary, high_risk);
            }
        };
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
            ApprovalError::Cancelled => (McpAuditOutcome::Cancelled, Some(error.to_string())),
            ApprovalError::Unavailable => (McpAuditOutcome::Failed, Some(error.to_string())),
        };
        Self {
            outcome: ToolCallOutcome::Result(tool_approval_error(error)),
            target_summary,
            audit_outcome,
            error_summary,
            high_risk,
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
    tool_policy: &McpToolPolicy,
    audit_observer: Option<&(dyn Fn(McpAuditEvent) + Send + Sync)>,
    active_token: &RwLock<SecretString>,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
    request_cancelled_rx: &mut watch::Receiver<bool>,
    token_epoch_rx: &mut watch::Receiver<u64>,
) -> ToolCallOutcome {
    let started = Instant::now();
    let caller_label = caller.display_label();
    let policy = PolicyCheck::new(tool_policy);

    let mut dispatched = dispatch_tool_call_inner(
        tool_name,
        raw_arguments,
        caller,
        backend,
        approval_gate,
        approval_timeout,
        &policy,
        active_token,
        shutdown_rx,
        session_closed_rx,
        request_cancelled_rx,
        token_epoch_rx,
    )
    .await;

    if policy.authorized.get().is_some_and(|auth| auth.automatic) {
        dispatched.audit_outcome = match dispatched.audit_outcome {
            McpAuditOutcome::Approved => McpAuditOutcome::PolicyApproved,
            McpAuditOutcome::Submitted => McpAuditOutcome::PolicySubmitted,
            McpAuditOutcome::CommandSucceeded => McpAuditOutcome::PolicyCommandSucceeded,
            outcome => outcome,
        };
    }

    if let Some(observer) = audit_observer {
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut event = {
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
                dispatched.high_risk,
                Some(&token_guard),
            )
        };
        // The approval, live indicator and durable outcome identify one call.
        event.id = policy.request_id;
        observer(event);
    }

    dispatched.outcome
}

fn current_active_token(active_token: &RwLock<SecretString>) -> SecretString {
    active_token
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn validate_non_empty_path(field: &str, path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if path.contains('\0') {
        return Err(format!("{field} must not contain NUL bytes"));
    }
    Ok(())
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn dispatch_tool_call_inner(
    tool_name: &str,
    raw_arguments: Value,
    caller: McpCallerInfo,
    backend: &dyn McpBackend,
    approval_gate: &dyn ApprovalGate,
    approval_timeout: Duration,
    policy: &PolicyCheck<'_>,
    active_token: &RwLock<SecretString>,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
    request_cancelled_rx: &mut watch::Receiver<bool>,
    token_epoch_rx: &mut watch::Receiver<u64>,
) -> ToolDispatchResult {
    let request = McpWriteRequest {
        authorized: Arc::clone(&policy.authorized),
        shutdown: shutdown_rx.clone(),
        closed: session_closed_rx.clone(),
        cancelled: request_cancelled_rx.clone(),
        token: token_epoch_rx.clone(),
        claimed: Arc::default(),
    };
    // Read tools never reach an approval prompt, so their capability is checked
    // here; write tools are checked with their full payload in `await_approval`.
    if let Some(reason) = read_policy_refusal(policy.handle, tool_name) {
        return ToolDispatchResult::policy_denied(&reason, None, false);
    }

    let args_value = if raw_arguments.is_null() {
        json!({})
    } else {
        raw_arguments
    };

    // Host-level MCP authorization is enforced once here, before any tool parses
    // or prompts: host ids named directly and session ids resolved through their
    // bound saved host are both checked against the current allow_mcp state (R6).
    if let Some(denied) = authorize_tool_target(tool_name, &args_value, backend).await {
        return denied;
    }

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
            let access = match backend.host_access().await {
                Ok(access) => access,
                Err(error) => return ToolDispatchResult::backend_err(&error, target, false),
            };
            match backend.list_hosts(args.query, args.group).await {
                Ok(hosts) => {
                    let hosts: Vec<_> = hosts
                        .into_iter()
                        .filter(|host| access.host_is_allowed(&host.id))
                        .collect();
                    ToolDispatchResult::read_ok(tool_ok(json!({ "hosts": hosts })), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "list_sessions" => {
            let _args: EmptyArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            let access = match backend.host_access().await {
                Ok(access) => access,
                Err(error) => return ToolDispatchResult::backend_err(&error, None, false),
            };
            match backend.list_sessions().await {
                Ok(sessions) => {
                    let sessions: Vec<_> = sessions
                        .into_iter()
                        .filter(|session| access.session_is_allowed(session))
                        .collect();
                    ToolDispatchResult::read_ok(tool_ok(json!({ "sessions": sessions })), None)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, None, false),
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
                .read_terminal_output_with_state(args.session_id.clone(), max_lines, max_bytes)
                .await
            {
                Ok(readable) => {
                    let bounded =
                        enforce_bounded_terminal_text(readable.output, max_lines, max_bytes);
                    let token = current_active_token(active_token);
                    let scrubbed = redact_sensitive_text_with_secret(&bounded.text, Some(&token));
                    let payload = McpTerminalOutput {
                        session_id: args.session_id,
                        text: scrubbed.text,
                        lines_returned: bounded.lines_returned,
                        total_lines: bounded.total_lines,
                        truncated: bounded.truncated,
                        max_lines_applied: max_lines,
                        max_bytes_applied: max_bytes,
                        is_live: readable.is_live,
                        redacted: scrubbed.redacted,
                    };
                    ToolDispatchResult::read_ok(tool_ok_serialize(&payload), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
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
                Ok(mut response) => {
                    let token = current_active_token(active_token);
                    let mut any_redacted = response.redacted;
                    for block in &mut response.blocks {
                        let cmd_redacted =
                            redact_sensitive_text_with_secret(&block.command, Some(&token));
                        if cmd_redacted.redacted {
                            block.command = cmd_redacted.text;
                            any_redacted = true;
                        }
                        let out_redacted =
                            redact_sensitive_text_with_secret(&block.output, Some(&token));
                        if out_redacted.redacted {
                            block.output = out_redacted.text;
                            any_redacted = true;
                        }
                    }
                    response.redacted = any_redacted;
                    ToolDispatchResult::read_ok(tool_ok_serialize(&response), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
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
                Ok(mut response) => {
                    let access = match backend.host_access().await {
                        Ok(access) => access,
                        Err(error) => {
                            return ToolDispatchResult::backend_err(&error, target, false);
                        }
                    };
                    let before = response.notes.len();
                    response
                        .notes
                        .retain(|note| access.note_scope_denial(&note.scope).is_none());
                    let removed = before.saturating_sub(response.notes.len());
                    response.total_matched = response.total_matched.saturating_sub(removed);
                    ToolDispatchResult::read_ok(tool_ok_serialize(&response), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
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
                    if let Some(denied) =
                        unauthorized_note_scope(backend, &detail.scope, target.clone()).await
                    {
                        return denied;
                    }
                    ToolDispatchResult::read_ok(tool_ok_serialize(&detail), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, fallback_target, false),
            }
        }
        "list_snippets" => {
            let args: ListSnippetsArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            let limit = args
                .limit
                .unwrap_or(DEFAULT_LIST_SNIPPETS_LIMIT)
                .clamp(1, MAX_LIST_SNIPPETS_LIMIT);
            let tag = args.tag.filter(|t| !t.trim().is_empty());
            let folder = args.folder.filter(|f| !f.trim().is_empty());
            let target = folder
                .as_deref()
                .map(|f| format!("folder:{f}"))
                .or_else(|| tag.as_deref().map(|t| format!("#{t}")));
            match backend.list_snippets(args.query, tag, folder, limit).await {
                Ok(response) => ToolDispatchResult::read_ok(tool_ok_serialize(&response), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "sftp_list_dir" => {
            let args: SftpListDirArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("path", &args.path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let limit = args
                .limit
                .unwrap_or(DEFAULT_SFTP_LIST_LIMIT)
                .clamp(1, MAX_SFTP_LIST_LIMIT);
            let target = Some(format!("{}:{}", args.session_id, args.path));
            match backend
                .sftp_list_dir(args.session_id, args.path, limit)
                .await
            {
                Ok(result) => ToolDispatchResult::read_ok(tool_ok_serialize(&result), target),
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "sftp_read_file" => {
            let args: SftpReadFileArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("path", &args.path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let max_bytes = args
                .max_bytes
                .unwrap_or(DEFAULT_SFTP_READ_MAX_BYTES)
                .clamp(1, MAX_SFTP_READ_MAX_BYTES);
            let target = Some(format!("{}:{}", args.session_id, args.path));
            match backend
                .sftp_read_file(args.session_id, args.path.clone(), max_bytes)
                .await
            {
                Ok(mut result) => {
                    if result.content.contains('\0') {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::BinaryFileRejected { path: args.path },
                            target,
                            false,
                        );
                    }
                    let token = current_active_token(active_token);
                    let scrubbed = redact_sensitive_text_with_secret(&result.content, Some(&token));
                    result.content = scrubbed.text;
                    result.redacted = result.redacted || scrubbed.redacted;
                    ToolDispatchResult::read_ok(tool_ok_serialize(&result), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "read_monitor_metrics" => {
            let args: ReadMonitorMetricsArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            let include_per_core = args.include_per_core.unwrap_or(false);
            let include_disk_io = args.include_disk_io.unwrap_or(true);
            let target = Some(args.session_id.clone());
            match backend
                .read_monitor_metrics(args.session_id, include_per_core, include_disk_io)
                .await
            {
                Ok(mut result) => {
                    let token = current_active_token(active_token);
                    if let Some(reason) = result.per_core_status.as_deref() {
                        result.per_core_status =
                            Some(redact_sensitive_text_with_secret(reason, Some(&token)).text);
                    }
                    if let Some(reason) = result.disk_io_status.as_deref() {
                        result.disk_io_status =
                            Some(redact_sensitive_text_with_secret(reason, Some(&token)).text);
                    }
                    ToolDispatchResult::read_ok(tool_ok_serialize(&result), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "list_monitor_processes" => {
            let args: ListMonitorProcessesArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            let sort_by = args.sort_by.unwrap_or_default();
            let limit = args
                .limit
                .unwrap_or(DEFAULT_MONITOR_PROCESSES_LIMIT)
                .clamp(1, MAX_MONITOR_PROCESSES_LIMIT);
            let query = args
                .query
                .map(|q| q.trim().to_owned())
                .filter(|q| !q.is_empty());
            let target = Some(args.session_id.clone());
            match backend
                .list_monitor_processes(args.session_id, query, sort_by, limit)
                .await
            {
                Ok(mut result) => {
                    let token = current_active_token(active_token);
                    let mut any_redacted = result.redacted;
                    for proc_entry in &mut result.processes {
                        let cmd =
                            redact_sensitive_text_with_secret(&proc_entry.command, Some(&token));
                        if cmd.redacted {
                            proc_entry.command = cmd.text;
                            any_redacted = true;
                        }
                        let cmdline = redact_sensitive_text_with_secret(
                            &proc_entry.command_line,
                            Some(&token),
                        );
                        if cmdline.redacted {
                            proc_entry.command_line = cmdline.text;
                            any_redacted = true;
                        }
                    }
                    result.redacted = any_redacted;
                    ToolDispatchResult::read_ok(tool_ok_serialize(&result), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "list_monitor_runtime" => {
            let args: ListMonitorRuntimeArgs = match parse_args(tool_name, args_value) {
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
                .unwrap_or(DEFAULT_MONITOR_RUNTIME_LIMIT)
                .clamp(1, MAX_MONITOR_RUNTIME_LIMIT);
            let query = args
                .query
                .map(|q| q.trim().to_owned())
                .filter(|q| !q.is_empty());
            let runtime_query = McpMonitorRuntimeQuery {
                include_containers: args.include_containers.unwrap_or(true),
                include_ports: args.include_ports.unwrap_or(true),
                include_services: args.include_services.unwrap_or(true),
                query,
                limit,
            };
            let target = Some(args.session_id.clone());
            match backend
                .list_monitor_runtime(args.session_id, runtime_query)
                .await
            {
                Ok(mut result) => {
                    let token = current_active_token(active_token);
                    let mut any_redacted = result.redacted;
                    let mut scrub_opt = |slot: &mut Option<String>| {
                        if let Some(raw) = slot.as_deref() {
                            let res = redact_sensitive_text_with_secret(raw, Some(&token));
                            if res.redacted {
                                *slot = Some(res.text);
                                any_redacted = true;
                            }
                        }
                    };
                    scrub_opt(&mut result.containers_reason);
                    scrub_opt(&mut result.ports_reason);
                    scrub_opt(&mut result.services_reason);
                    for container in &mut result.containers {
                        for field in [
                            &mut container.image,
                            &mut container.status,
                            &mut container.ports,
                        ] {
                            let res = redact_sensitive_text_with_secret(field, Some(&token));
                            if res.redacted {
                                *field = res.text;
                                any_redacted = true;
                            }
                        }
                    }
                    for service in &mut result.services {
                        let res =
                            redact_sensitive_text_with_secret(&service.description, Some(&token));
                        if res.redacted {
                            service.description = res.text;
                            any_redacted = true;
                        }
                    }
                    result.redacted = any_redacted;
                    ToolDispatchResult::read_ok(tool_ok_serialize(&result), target)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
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
            if let Err(msg) = validate_terminal_draft_text(&args.text) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let preflight = match backend
                .preflight_terminal_session_info(args.session_id.clone())
                .await
            {
                Ok(info) => info,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.session_id), false);
                }
            };
            let context = ApprovalContext {
                is_alternate_screen: preflight.is_alternate_screen,
            };

            let operation = ApprovalOperation::InsertTerminalText {
                session_id: args.session_id.clone(),
                session_label: preflight.label.clone(),
                text: args.text.clone(),
            };
            let target = Some(operation.target_label());
            let initial_high_risk =
                assess_approval_risk_with_context(&operation, context).is_high();

            let edited = match await_approval(
                policy,
                caller,
                operation.clone(),
                context,
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => {
                    return ToolDispatchResult::approval_err(&error, target, initial_high_risk);
                }
            };

            let (final_text, final_high_risk) = if let Some(edit) = edited {
                let updated_op = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            initial_high_risk,
                        );
                    }
                };
                let ApprovalOperation::InsertTerminalText { text, .. } = &updated_op else {
                    unreachable!("apply_edit preserves InsertTerminalText variant");
                };
                let risk = assess_approval_risk_with_context(&updated_op, context).is_high();
                if let Err(reason) = validate_terminal_draft_text(text) {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput { reason },
                        target,
                        risk,
                    );
                }
                (text.clone(), risk)
            } else {
                (args.text, initial_high_risk)
            };

            match request
                .run(backend.insert_reviewed_text(args.session_id, final_text, preflight))
                .await
            {
                Ok(result) => ToolDispatchResult::approved_ok(
                    tool_ok_serialize(&result),
                    target,
                    final_high_risk,
                ),
                Err(error) => ToolDispatchResult::backend_err(&error, target, final_high_risk),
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
            if let Err(msg) = validate_terminal_command(&args.command) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let wait_for_completion = args.wait_for_completion.unwrap_or(false);
            let wait_timeout_secs = args
                .wait_timeout_secs
                .map(|secs| secs.clamp(1, MAX_EXECUTE_WAIT_TIMEOUT_SECS));

            let preflight = match backend
                .preflight_terminal_session_info(args.session_id.clone())
                .await
            {
                Ok(info) => info,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.session_id), false);
                }
            };
            let context = ApprovalContext {
                is_alternate_screen: preflight.is_alternate_screen,
            };

            let operation = ApprovalOperation::ExecuteTerminalCommand {
                session_id: args.session_id.clone(),
                session_label: preflight.label.clone(),
                command: args.command.clone(),
            };
            let target = Some(operation.target_label());
            let initial_high_risk =
                assess_approval_risk_with_context(&operation, context).is_high();

            let edited = match await_approval(
                policy,
                caller,
                operation.clone(),
                context,
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => {
                    return ToolDispatchResult::approval_err(&error, target, initial_high_risk);
                }
            };

            let (final_command, final_high_risk) = if let Some(edit) = edited {
                let updated_op = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            initial_high_risk,
                        );
                    }
                };
                let ApprovalOperation::ExecuteTerminalCommand { command, .. } = &updated_op else {
                    unreachable!("apply_edit preserves ExecuteTerminalCommand variant");
                };
                let risk = assess_approval_risk_with_context(&updated_op, context).is_high();
                if let Err(reason) = validate_terminal_command(command) {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput { reason },
                        target,
                        risk,
                    );
                }
                (command.clone(), risk)
            } else {
                (args.command, initial_high_risk)
            };

            let options = ExecuteCommandOptions {
                wait_for_completion,
                wait_timeout_secs: wait_for_completion
                    .then_some(wait_timeout_secs.unwrap_or(DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS)),
            };
            match request
                .run(backend.execute_reviewed_command(
                    args.session_id,
                    final_command,
                    options,
                    preflight,
                    policy.request_id,
                ))
                .await
            {
                Ok(mut result) => {
                    if let Some(ref output) = result.output {
                        let token = current_active_token(active_token);
                        let scrubbed = redact_sensitive_text_with_secret(output, Some(&token));
                        result.output = Some(scrubbed.text);
                        result.redacted = result.redacted || scrubbed.redacted;
                    }
                    let mut dispatch = ToolDispatchResult::approved_ok(
                        tool_ok_serialize(&result),
                        target,
                        final_high_risk,
                    );
                    dispatch.audit_outcome = match result.command_status() {
                        CommandStatus::Submitted => McpAuditOutcome::Submitted,
                        CommandStatus::TimedOut => McpAuditOutcome::CommandTimedOut,
                        CommandStatus::WaitCancelled => McpAuditOutcome::CommandWaitCancelled,
                        CommandStatus::Unknown => McpAuditOutcome::CommandUnknown,
                        CommandStatus::Succeeded => McpAuditOutcome::CommandSucceeded,
                        CommandStatus::Failed => {
                            dispatch.error_summary = Some(result.exit_code.map_or_else(
                                || "Command submission failed".to_owned(),
                                |code| format!("Command exited with status {code}"),
                            ));
                            McpAuditOutcome::Failed
                        }
                    };
                    dispatch
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, final_high_risk),
            }
        }
        "create_note" => {
            let args: CreateNoteArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if let Err(msg) = validate_note_fields(&args.title, &args.body, &args.tags) {
                return ToolDispatchResult::invalid_params(msg);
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
                    false,
                );
            }

            let operation = ApprovalOperation::CreateNote {
                title: trimmed_title.clone(),
                tags: args.tags.clone(),
                scope: scope_label,
                body: args.body.clone(),
            };
            let target = Some(operation.target_label());
            let edited = match await_approval(
                policy,
                caller,
                operation.clone(),
                ApprovalContext::default(),
                None,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => return ToolDispatchResult::approval_err(&error, target, false),
            };

            let input = if let Some(edit) = edited {
                let updated = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            false,
                        );
                    }
                };
                let ApprovalOperation::CreateNote {
                    title, tags, body, ..
                } = updated
                else {
                    unreachable!("apply_edit preserves CreateNote variant");
                };
                if let Err(reason) = validate_note_fields(&title, &body, &tags) {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput { reason },
                        target,
                        false,
                    );
                }
                CreateNoteInput {
                    title: title.trim().to_owned(),
                    tags,
                    scope,
                    body,
                }
            } else {
                CreateNoteInput {
                    title: trimmed_title,
                    tags: args.tags,
                    scope,
                    body: args.body,
                }
            };

            match request.run(backend.create_note(input)).await {
                Ok(detail) => {
                    if let Some(denied) =
                        unauthorized_note_scope(backend, &detail.scope, target.clone()).await
                    {
                        return denied;
                    }
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&detail), target, false)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "update_note" => {
            let args: UpdateNoteArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.note_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params("note_id must not be empty".to_owned());
            }
            if let Err(msg) = validate_note_fields(&args.title, &args.body, &args.tags) {
                return ToolDispatchResult::invalid_params(msg);
            }

            let note_title = match backend.preflight_update_note(args.note_id.clone()).await {
                Ok(title) => title,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.note_id), false);
                }
            };

            let trimmed_title = args.title.trim().to_owned();
            let operation = ApprovalOperation::UpdateNote {
                note_id: args.note_id.clone(),
                note_title,
                title: trimmed_title.clone(),
                tags: args.tags.clone(),
                body: args.body.clone(),
            };
            let target = Some(operation.target_label());
            let edited = match await_approval(
                policy,
                caller,
                operation.clone(),
                ApprovalContext::default(),
                None,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => return ToolDispatchResult::approval_err(&error, target, false),
            };

            let input = if let Some(edit) = edited {
                let updated = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            false,
                        );
                    }
                };
                let ApprovalOperation::UpdateNote {
                    note_id,
                    title,
                    tags,
                    body,
                    ..
                } = updated
                else {
                    unreachable!("apply_edit preserves UpdateNote variant");
                };
                if let Err(reason) = validate_note_fields(&title, &body, &tags) {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput { reason },
                        target,
                        false,
                    );
                }
                UpdateNoteInput {
                    note_id,
                    title: title.trim().to_owned(),
                    tags,
                    body,
                }
            } else {
                UpdateNoteInput {
                    note_id: args.note_id,
                    title: trimmed_title,
                    tags: args.tags,
                    body: args.body,
                }
            };

            match request.run(backend.update_note(input)).await {
                Ok(detail) => {
                    if let Some(denied) =
                        unauthorized_note_scope(backend, &detail.scope, target.clone()).await
                    {
                        return denied;
                    }
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&detail), target, false)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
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
            if let Err(msg) = validate_note_addition(&args.addition) {
                return ToolDispatchResult::invalid_params(msg);
            }

            let note_title = match backend.preflight_append_note(args.note_id.clone()).await {
                Ok(title) => title,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.note_id), false);
                }
            };

            let operation = ApprovalOperation::AppendNote {
                note_id: args.note_id.clone(),
                note_title,
                addition: args.addition.clone(),
            };
            let target = Some(operation.target_label());
            let edited = match await_approval(
                policy,
                caller,
                operation.clone(),
                ApprovalContext::default(),
                None,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => return ToolDispatchResult::approval_err(&error, target, false),
            };

            let final_addition = if let Some(edit) = edited {
                let updated = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            false,
                        );
                    }
                };
                let ApprovalOperation::AppendNote { addition, .. } = updated else {
                    unreachable!("apply_edit preserves AppendNote variant");
                };
                if let Err(reason) = validate_note_addition(&addition) {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput { reason },
                        target,
                        false,
                    );
                }
                addition
            } else {
                args.addition
            };

            match request
                .run(backend.append_note(args.note_id, final_addition))
                .await
            {
                Ok(result) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target, false)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "sftp_write_file" => {
            let args: SftpWriteFileArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("path", &args.path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            if args.content.len() > MAX_SFTP_WRITE_BYTES {
                return ToolDispatchResult::invalid_params(format!(
                    "content exceeds the {MAX_SFTP_WRITE_BYTES}-byte limit"
                ));
            }
            let preflight = match backend.preflight_sftp_target(args.session_id.clone()).await {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(
                        &error,
                        Some(format!("{}:{}", args.session_id, args.path)),
                        false,
                    );
                }
            };
            let operation = ApprovalOperation::SftpWriteFile {
                session_id: args.session_id.clone(),
                session_label: preflight.label,
                remote_path: args.path.clone(),
                content: args.content.clone(),
            };
            let target = Some(operation.target_label());
            let initial_high_risk =
                assess_approval_risk_with_context(&operation, ApprovalContext::default()).is_high();
            let sftp_write_preview = if matches!(
                policy.handle.snapshot().decide(
                    operation.tool_name(),
                    operation.terminal_input(),
                    initial_high_risk,
                ),
                PolicyDecision::Ask
            ) {
                let Some(read_result) = while_request_active(
                    backend.sftp_read_file(
                        args.session_id.clone(),
                        args.path.clone(),
                        DEFAULT_SFTP_READ_MAX_BYTES,
                    ),
                    shutdown_rx,
                    session_closed_rx,
                    request_cancelled_rx,
                    token_epoch_rx,
                )
                .await
                else {
                    return ToolDispatchResult::approval_err(
                        &GateError::Approval(ApprovalError::Cancelled),
                        target,
                        initial_high_risk,
                    );
                };
                let token = current_active_token(active_token);
                Some(build_sftp_write_preview(
                    read_result,
                    &args.content,
                    DEFAULT_SFTP_READ_MAX_BYTES,
                    Some(&token),
                ))
            } else {
                None
            };
            let edited = match await_approval_with_preview(
                policy,
                caller,
                operation.clone(),
                ApprovalContext::default(),
                preflight.session_tag,
                sftp_write_preview,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                Ok(edit) => edit,
                Err(error) => {
                    return ToolDispatchResult::approval_err(&error, target, initial_high_risk);
                }
            };

            let (final_content, final_high_risk) = if let Some(edit) = edited {
                let updated = match operation.apply_edit(&edit) {
                    Ok(op) => op,
                    Err(reason) => {
                        return ToolDispatchResult::backend_err(
                            &McpBackendError::InvalidInput { reason },
                            target,
                            initial_high_risk,
                        );
                    }
                };
                let risk = assess_approval_risk_with_context(&updated, ApprovalContext::default())
                    .is_high();
                let ApprovalOperation::SftpWriteFile { content, .. } = updated else {
                    unreachable!("apply_edit preserves SftpWriteFile variant");
                };
                if content.len() > MAX_SFTP_WRITE_BYTES {
                    return ToolDispatchResult::backend_err(
                        &McpBackendError::InvalidInput {
                            reason: format!(
                                "content exceeds the {MAX_SFTP_WRITE_BYTES}-byte limit"
                            ),
                        },
                        target,
                        risk,
                    );
                }
                (content, risk)
            } else {
                (args.content, initial_high_risk)
            };

            match request
                .run(backend.sftp_write_file(
                    args.session_id,
                    preflight.session_tag,
                    args.path,
                    final_content,
                ))
                .await
            {
                Ok(result) => ToolDispatchResult::approved_ok(
                    tool_ok_serialize(&result),
                    target,
                    final_high_risk,
                ),
                Err(error) => ToolDispatchResult::backend_err(&error, target, final_high_risk),
            }
        }
        "sftp_upload_file" => {
            let args: SftpUploadFileArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("local_path", &args.local_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            if let Err(msg) = validate_non_empty_path("remote_path", &args.remote_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let preflight = match backend.preflight_sftp_target(args.session_id.clone()).await {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(
                        &error,
                        Some(format!("{}:{}", args.session_id, args.remote_path)),
                        false,
                    );
                }
            };
            let operation = ApprovalOperation::SftpUploadFile {
                session_id: args.session_id.clone(),
                session_label: preflight.label,
                local_path: args.local_path.clone(),
                remote_path: args.remote_path.clone(),
            };
            let target = Some(operation.target_label());
            let high_risk =
                assess_approval_risk_with_context(&operation, ApprovalContext::default()).is_high();
            if let Err(error) = await_approval(
                policy,
                caller,
                operation,
                ApprovalContext::default(),
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target, high_risk);
            }
            match request
                .run(backend.sftp_upload_file(
                    args.session_id,
                    preflight.session_tag,
                    args.local_path,
                    args.remote_path,
                ))
                .await
            {
                Ok(result) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target, high_risk)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, high_risk),
            }
        }
        "sftp_download_file" => {
            let args: SftpDownloadFileArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("remote_path", &args.remote_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            if let Err(msg) = validate_non_empty_path("local_path", &args.local_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let preflight = match backend.preflight_sftp_target(args.session_id.clone()).await {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(
                        &error,
                        Some(format!("{}:{}", args.session_id, args.remote_path)),
                        false,
                    );
                }
            };
            let operation = ApprovalOperation::SftpDownloadFile {
                session_id: args.session_id.clone(),
                session_label: preflight.label,
                remote_path: args.remote_path.clone(),
                local_path: args.local_path.clone(),
            };
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                policy,
                caller,
                operation,
                ApprovalContext::default(),
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target, false);
            }
            match request
                .run(backend.sftp_download_file(
                    args.session_id,
                    preflight.session_tag,
                    args.remote_path,
                    args.local_path,
                ))
                .await
            {
                Ok(result) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target, false)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        "sftp_delete_path" => {
            let args: SftpDeletePathArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("path", &args.path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let recursive = args.recursive.unwrap_or(false);
            let preflight = match backend.preflight_sftp_target(args.session_id.clone()).await {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(
                        &error,
                        Some(format!("{}:{}", args.session_id, args.path)),
                        true,
                    );
                }
            };
            let operation = ApprovalOperation::SftpDeletePath {
                session_id: args.session_id.clone(),
                session_label: preflight.label,
                remote_path: args.path.clone(),
                recursive,
            };
            let target = Some(operation.target_label());
            let high_risk =
                assess_approval_risk_with_context(&operation, ApprovalContext::default()).is_high();
            if let Err(error) = await_approval(
                policy,
                caller,
                operation,
                ApprovalContext::default(),
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target, high_risk);
            }
            match request
                .run(backend.sftp_delete_path(
                    args.session_id,
                    preflight.session_tag,
                    args.path,
                    recursive,
                ))
                .await
            {
                Ok(result) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target, high_risk)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, high_risk),
            }
        }
        "sftp_rename_path" => {
            let args: SftpRenamePathArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if args.session_id.trim().is_empty() {
                return ToolDispatchResult::invalid_params(
                    "session_id must not be empty".to_owned(),
                );
            }
            if let Err(msg) = validate_non_empty_path("from_path", &args.from_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            if let Err(msg) = validate_non_empty_path("to_path", &args.to_path) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let preflight = match backend.preflight_sftp_target(args.session_id.clone()).await {
                Ok(label) => label,
                Err(error) => {
                    return ToolDispatchResult::backend_err(
                        &error,
                        Some(format!("{}:{}", args.session_id, args.from_path)),
                        false,
                    );
                }
            };
            let operation = ApprovalOperation::SftpRenamePath {
                session_id: args.session_id.clone(),
                session_label: preflight.label,
                from_path: args.from_path.clone(),
                to_path: args.to_path.clone(),
            };
            let target = Some(operation.target_label());
            let high_risk =
                assess_approval_risk_with_context(&operation, ApprovalContext::default()).is_high();
            if let Err(error) = await_approval(
                policy,
                caller,
                operation,
                ApprovalContext::default(),
                preflight.session_tag,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target, high_risk);
            }
            match request
                .run(backend.sftp_rename_path(
                    args.session_id,
                    preflight.session_tag,
                    args.from_path,
                    args.to_path,
                ))
                .await
            {
                Ok(result) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&result), target, high_risk)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, high_risk),
            }
        }
        "connect_host" => {
            let args: ConnectHostArgs = match parse_args(tool_name, args_value) {
                Ok(a) => a,
                Err(msg) => return ToolDispatchResult::invalid_params(msg),
            };
            if let Err(msg) = parse_host_id(&args.host_id) {
                return ToolDispatchResult::invalid_params(msg);
            }
            let host_summary = match backend.preflight_connect_host(args.host_id.clone()).await {
                Ok(summary) => summary,
                Err(error) => {
                    return ToolDispatchResult::backend_err(&error, Some(args.host_id), false);
                }
            };
            let operation = ApprovalOperation::connect_host(host_summary.clone());
            let target = Some(operation.target_label());
            if let Err(error) = await_approval(
                policy,
                caller,
                operation,
                ApprovalContext::default(),
                None,
                approval_gate,
                approval_timeout,
                shutdown_rx,
                session_closed_rx,
                request_cancelled_rx,
                token_epoch_rx,
            )
            .await
            {
                return ToolDispatchResult::approval_err(&error, target, false);
            }
            match request.run(backend.connect_host(host_summary)).await {
                Ok(session) => {
                    ToolDispatchResult::approved_ok(tool_ok_serialize(&session), target, false)
                }
                Err(error) => ToolDispatchResult::backend_err(&error, target, false),
            }
        }
        other => ToolDispatchResult::invalid_params(format!("unknown tool '{other}'")),
    }
}

pub(crate) fn validate_terminal_draft_text(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("text must not be empty".to_owned());
    }
    if text.len() > MAX_TERMINAL_INPUT_BYTES {
        return Err(format!(
            "text exceeds the {MAX_TERMINAL_INPUT_BYTES}-byte limit"
        ));
    }
    if shellune_terminal::paste_needs_confirmation(text) {
        return Err("insert_terminal_text only accepts single-line draft text without line breaks or control/escape characters; use execute_terminal_command to execute commands".to_owned());
    }
    Ok(())
}

pub(crate) fn validate_terminal_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("command must not be empty".to_owned());
    }
    if command.len() > MAX_TERMINAL_INPUT_BYTES {
        return Err(format!(
            "command exceeds the {MAX_TERMINAL_INPUT_BYTES}-byte limit"
        ));
    }
    Ok(())
}

fn validate_note_fields(title: &str, body: &str, tags: &[String]) -> Result<(), String> {
    if let Err(problem) = check_note_title(title) {
        return Err(problem.to_string());
    }
    if let Err(problem) = check_note_body(body) {
        return Err(problem.to_string());
    }
    if tags.len() > MAX_NOTE_TAGS {
        return Err(format!("a note can have at most {MAX_NOTE_TAGS} tags"));
    }
    for tag in tags {
        if let Err(problem) = check_note_tag(tag) {
            return Err(problem.to_string());
        }
    }
    Ok(())
}

fn validate_note_addition(addition: &str) -> Result<(), String> {
    if addition.trim().is_empty() {
        return Err("addition must not be empty".to_owned());
    }
    if let Err(problem) = check_note_body(addition) {
        return Err(problem.to_string());
    }
    Ok(())
}

tokio::task_local! {
    static WRITE_REQUEST: McpWriteRequest;
}

/// Cancellation follows a write across the protocol runtime, GPUI queue and
/// SFTP channel setup. The request and the first irreversible step race for
/// the same claim. Once started, the backend must report the actual outcome.
#[derive(Clone)]
pub struct McpWriteRequest {
    authorized: Arc<OnceLock<WriteAuthorization>>,
    shutdown: watch::Receiver<bool>,
    closed: watch::Receiver<bool>,
    cancelled: watch::Receiver<bool>,
    token: watch::Receiver<u64>,
    claimed: Arc<AtomicBool>,
}

impl McpWriteRequest {
    /// Capture the current write before crossing an executor boundary.
    /// Internal AI operations and read-only MCP calls have no such request.
    #[must_use]
    pub fn current() -> Option<Self> {
        WRITE_REQUEST.try_with(Clone::clone).ok()
    }

    /// Whether the request was withdrawn, including by token rotation.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        *self.shutdown.borrow()
            || *self.closed.borrow()
            || *self.cancelled.borrow()
            || self.token.has_changed().unwrap_or(true)
            || self.shutdown.has_changed().is_err()
            || self.closed.has_changed().is_err()
            || self.cancelled.has_changed().is_err()
    }

    fn check_policy(&self) -> Result<(), McpBackendError> {
        let Some(auth) = self.authorized.get() else {
            return Err(McpBackendError::PolicyDenied {
                reason: "missing approval".to_owned(),
            });
        };
        let reason =
            match auth
                .handle
                .snapshot()
                .decide(auth.tool, auth.input.as_deref(), auth.high_risk)
            {
                PolicyDecision::Deny(reason) => reason.to_string(),
                PolicyDecision::Ask if auth.automatic => {
                    "automatic permission was revoked. Request approval again".to_owned()
                }
                PolicyDecision::Ask | PolicyDecision::Run => return Ok(()),
            };
        Err(McpBackendError::PolicyDenied { reason })
    }

    /// Claim this request immediately before the first mutation.
    ///
    /// # Errors
    /// A cancelled or already claimed request must never execute.
    pub fn begin(&self) -> Result<(), McpBackendError> {
        self.check_policy()?;
        if self.cancelled() || self.claimed.swap(true, Ordering::AcqRel) {
            return Err(McpBackendError::RequestCancelled);
        }
        Ok(())
    }

    /// Race an interruptible wait against the original request signals. This
    /// also wakes the UI when the shell produces no output.
    pub async fn while_active<T>(&self, wait: impl std::future::Future<Output = T>) -> Option<T> {
        let mut signals = self.clone();
        while_request_active(
            wait,
            &mut signals.shutdown,
            &mut signals.closed,
            &mut signals.cancelled,
            &mut signals.token,
        )
        .await
    }

    async fn run<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, McpBackendError>>,
    ) -> Result<T, McpBackendError> {
        self.check_policy()?;
        let mut operation = std::pin::pin!(WRITE_REQUEST.scope(self.clone(), operation));
        if let Some(result) = self.while_active(operation.as_mut()).await {
            return result;
        }
        if self.claimed.swap(true, Ordering::AcqRel) {
            // The backend won the race. A submitted shell command can stop
            // waiting, but its bytes cannot be recalled.
            operation.await
        } else {
            Err(McpBackendError::RequestCancelled)
        }
    }
}

/// Cancel approval or the wait for a submitted command if the requesting
/// client goes away. Dropping the backend future also closes its reply channel.
async fn while_request_active<T>(
    operation: impl std::future::Future<Output = T>,
    shutdown: &mut watch::Receiver<bool>,
    closed: &mut watch::Receiver<bool>,
    cancelled: &mut watch::Receiver<bool>,
    token: &mut watch::Receiver<u64>,
) -> Option<T> {
    use std::future::Future as _;
    if *shutdown.borrow() || *closed.borrow() || *cancelled.borrow() {
        return None;
    }
    let mut shutdown = std::pin::pin!(shutdown.changed());
    let mut closed = std::pin::pin!(closed.changed());
    let mut cancelled = std::pin::pin!(cancelled.changed());
    let mut token = std::pin::pin!(token.changed());
    let mut operation = std::pin::pin!(operation);
    std::future::poll_fn(|cx| {
        if shutdown.as_mut().poll(cx).is_ready()
            || closed.as_mut().poll(cx).is_ready()
            || cancelled.as_mut().poll(cx).is_ready()
            || token.as_mut().poll(cx).is_ready()
        {
            return std::task::Poll::Ready(None);
        }
        operation.as_mut().poll(cx).map(Some)
    })
    .await
}

fn build_sftp_write_preview(
    read_result: Result<crate::backend::McpSftpReadFileResult, McpBackendError>,
    proposed_content: &str,
    max_bytes: usize,
    active_token: Option<&SecretString>,
) -> SftpWritePreview {
    let preview = SftpWritePreview::from_read_result(read_result, proposed_content, max_bytes);
    match preview.diff {
        SftpWriteDiff::ReadFailed(reason) => {
            let scrubbed = redact_sensitive_text_with_secret(&reason, active_token);
            SftpWritePreview::read_failed(scrubbed.text)
        }
        _ => preview,
    }
}

#[allow(clippy::too_many_arguments)]
async fn await_approval(
    policy: &PolicyCheck<'_>,
    caller: McpCallerInfo,
    operation: ApprovalOperation,
    context: ApprovalContext,
    session_tag: Option<shellune_core::EventTag>,
    approval_gate: &dyn ApprovalGate,
    timeout: Duration,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
    request_cancelled_rx: &mut watch::Receiver<bool>,
    token_epoch_rx: &mut watch::Receiver<u64>,
) -> Result<Option<EditedApprovalPayload>, GateError> {
    await_approval_with_preview(
        policy,
        caller,
        operation,
        context,
        session_tag,
        None,
        approval_gate,
        timeout,
        shutdown_rx,
        session_closed_rx,
        request_cancelled_rx,
        token_epoch_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn await_approval_with_preview(
    policy: &PolicyCheck<'_>,
    caller: McpCallerInfo,
    operation: ApprovalOperation,
    context: ApprovalContext,
    session_tag: Option<shellune_core::EventTag>,
    sftp_write_preview: Option<SftpWritePreview>,
    approval_gate: &dyn ApprovalGate,
    timeout: Duration,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
    request_cancelled_rx: &mut watch::Receiver<bool>,
    token_epoch_rx: &mut watch::Receiver<u64>,
) -> Result<Option<EditedApprovalPayload>, GateError> {
    if *shutdown_rx.borrow() || *session_closed_rx.borrow() || *request_cancelled_rx.borrow() {
        return Err(ApprovalError::Cancelled.into());
    }

    let command = operation.terminal_input();
    let high_risk = assess_approval_risk_with_context(&operation, context).is_high();
    match policy
        .handle
        .snapshot()
        .decide(operation.tool_name(), command, high_risk)
    {
        PolicyDecision::Deny(reason) => return Err(GateError::Policy(reason)),
        PolicyDecision::Run => {
            policy.authorize(&operation, high_risk, true);
            return Ok(None);
        }
        PolicyDecision::Ask => {}
    }

    let timeout_secs = timeout.as_secs().max(1);
    let request = ApprovalRequest {
        request_id: policy.request_id,
        caller,
        operation: operation.clone(),
        timeout_secs,
    };

    // If both the deadline and the reply are ready, expiration wins.
    let mut approval = approval_gate.request_for_session_with_preview(
        request,
        context,
        session_tag,
        sftp_write_preview,
    );
    let mut deadline = std::pin::pin!(tokio::time::sleep(timeout));
    let decision = while_request_active(
        std::future::poll_fn(|cx| {
            use std::future::Future as _;
            if deadline.as_mut().poll(cx).is_ready() {
                std::task::Poll::Ready(Err(ApprovalError::TimedOut { timeout_secs }))
            } else {
                approval.as_mut().poll(cx)
            }
        }),
        shutdown_rx,
        session_closed_rx,
        request_cancelled_rx,
        token_epoch_rx,
    )
    .await
    .ok_or(ApprovalError::Cancelled)??;

    let edit = match decision {
        ApprovalDecision::Approved => None,
        ApprovalDecision::ApprovedWithEdit(payload) => Some(payload),
        ApprovalDecision::Denied { reason } => return Err(ApprovalError::Denied { reason }.into()),
    };
    // A human can change the command and the policy can change while the
    // prompt is open. Neither path can override an explicit denial.
    let final_op = match &edit {
        Some(payload) => operation
            .apply_edit(payload)
            .map_err(|reason| ApprovalError::Denied {
                reason: Some(reason),
            })?,
        None => operation,
    };
    let high_risk = assess_approval_risk_with_context(&final_op, context).is_high();
    if let PolicyDecision::Deny(reason) =
        policy
            .handle
            .snapshot()
            .decide(final_op.tool_name(), final_op.terminal_input(), high_risk)
    {
        return Err(GateError::Policy(reason));
    }
    policy.authorize(&final_op, high_risk, false);
    Ok(edit)
}

/// Keep only the final inputs to ToolPolicy::decide. File contents, note
/// bodies and credentials do not belong in the authorization.
struct WriteAuthorization {
    handle: McpToolPolicy,
    tool: &'static str,
    input: Option<String>,
    high_risk: bool,
    automatic: bool,
}

/// The tool policy in force for one tool call, and whether it let the call run
/// without a prompt.
struct PolicyCheck<'a> {
    request_id: Uuid,
    handle: &'a McpToolPolicy,
    authorized: Arc<OnceLock<WriteAuthorization>>,
}

impl<'a> PolicyCheck<'a> {
    fn new(handle: &'a McpToolPolicy) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            handle,
            authorized: Arc::default(),
        }
    }

    fn authorize(&self, operation: &ApprovalOperation, high_risk: bool, automatic: bool) {
        self.authorized.get_or_init(|| WriteAuthorization {
            handle: self.handle.clone(),
            tool: operation.tool_name(),
            input: operation.terminal_input().map(str::to_owned),
            high_risk,
            automatic,
        });
    }
}

/// Why the tool policy refuses the read-only tool `tool_name`, or `None` when the
/// read may run (or `tool_name` is not a read tool).
///
/// Reads never reach an approval prompt, so a read the user wants to approve one
/// by one (`Ask`) is refused rather than run silently.
fn read_policy_refusal(policy: &McpToolPolicy, tool_name: &str) -> Option<String> {
    let capability = Capability::for_tool(tool_name).filter(|c| c.is_read_only())?;
    match policy.snapshot().decide(tool_name, None, false) {
        PolicyDecision::Run => None,
        PolicyDecision::Deny(reason) => Some(reason.to_string()),
        PolicyDecision::Ask => Some(ReadAskUnsupported(capability).to_string()),
    }
}

/// The full refusal message when the tool policy forbids reading terminal content
/// the way the read tool `tool_name` does.
///
/// Used by MCP paths other than `tools/call` that expose the same content
/// (`resources/read` of session output, troubleshooting prompts), so they cannot
/// bypass the policy that guards the read tools.
pub(crate) fn terminal_read_refusal(policy: &McpToolPolicy, tool_name: &str) -> Option<String> {
    read_policy_refusal(policy, tool_name).map(|reason| format!("{POLICY_DENIED_PREFIX}{reason}"))
}

/// A read tool whose capability is set to ask: MCP clients cannot be prompted for
/// reads, so the call fails closed.
struct ReadAskUnsupported(Capability);

impl std::fmt::Display for ReadAskUnsupported {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "capability `{}` is set to ask, and MCP clients cannot be prompted for reads; \
             set it to always allow to permit this tool",
            self.0
        )
    }
}

/// Why a write tool did not get to run.
enum GateError {
    /// The approval prompt failed or was refused.
    Approval(ApprovalError),
    /// The user's tool policy refused the call before any prompt.
    Policy(DenyReason),
}

impl From<ApprovalError> for GateError {
    fn from(error: ApprovalError) -> Self {
        Self::Approval(error)
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(tool_name: &str, value: Value) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("invalid arguments for tool '{tool_name}': {error}"))
}

fn string_arg<'a>(args: &'a Value, field: &str) -> Option<&'a str> {
    args.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Extracts the `(session_id, host_id)` authorization targets a tool names.
///
/// `create_note` carries a `host:<uuid>` scope string rather than a host_id
/// field; every other host/session-targeting tool names its target in the
/// conventional argument.
fn tool_authorization_targets<'a>(
    tool_name: &str,
    args: &'a Value,
) -> (Option<&'a str>, Option<&'a str>) {
    let session = match tool_name {
        "read_terminal_output"
        | "read_command_blocks"
        | "insert_terminal_text"
        | "execute_terminal_command"
        | "sftp_list_dir"
        | "sftp_read_file"
        | "sftp_write_file"
        | "sftp_upload_file"
        | "sftp_download_file"
        | "sftp_delete_path"
        | "sftp_rename_path"
        | "read_monitor_metrics"
        | "list_monitor_processes"
        | "list_monitor_runtime" => string_arg(args, "session_id"),
        _ => None,
    };
    let host = match tool_name {
        "connect_host" | "search_notes" => string_arg(args, "host_id"),
        "create_note" => string_arg(args, "scope").and_then(|scope| scope.strip_prefix("host:")),
        _ => None,
    };
    (session, host)
}

/// Returns a refusal when a returned note's `host:<uuid>` scope names a host
/// that has not authorized MCP/AI use (R6).
async fn unauthorized_note_scope(
    backend: &dyn McpBackend,
    scope: &str,
    target: Option<String>,
) -> Option<ToolDispatchResult> {
    let access = match backend.host_access().await {
        Ok(access) => access,
        Err(error) => return Some(ToolDispatchResult::backend_err(&error, target, false)),
    };
    access
        .note_scope_denial(scope)
        .map(|error| ToolDispatchResult::backend_err(&error, target, false))
}

/// Returns a refusal when the tool targets an unauthorized host or a session
/// bound to one (R6). Unknown sessions and host ids pass through so the normal
/// dispatch returns the existing not-found error.
async fn authorize_tool_target(
    tool_name: &str,
    args: &Value,
    backend: &dyn McpBackend,
) -> Option<ToolDispatchResult> {
    let (session_id, host_id) = tool_authorization_targets(tool_name, args);
    if session_id.is_none() && host_id.is_none() {
        return None;
    }
    let canonical = |raw: &str| {
        Uuid::parse_str(raw.trim())
            .map(|id| id.to_string())
            .unwrap_or_else(|_| raw.to_owned())
    };
    let target = session_id.or(host_id).map(canonical);
    let access = match backend.host_access().await {
        Ok(access) => access,
        Err(error) => return Some(ToolDispatchResult::backend_err(&error, target, false)),
    };
    if let Some(session_id) = session_id
        && let Some(host_id) = access.session_host(session_id)
        && !access.host_is_allowed(host_id)
    {
        let error = McpBackendError::HostNotAuthorized {
            host_id: canonical(host_id),
            session_id: Some(canonical(session_id)),
        };
        return Some(ToolDispatchResult::backend_err(&error, target, false));
    }
    if let Some(host_id) = host_id
        && access.host_is_known(host_id)
        && !access.host_is_allowed(host_id)
    {
        let host_id = canonical(host_id);
        let error = McpBackendError::HostNotAuthorized {
            host_id: host_id.clone(),
            session_id: None,
        };
        return Some(ToolDispatchResult::backend_err(
            &error,
            Some(host_id),
            false,
        ));
    }
    None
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

#[cfg(test)]
mod execution_policy_tests {
    use super::*;
    use shellune_core::tool_policy::{Grant, ToolPolicy};

    #[test]
    fn the_final_write_requires_live_authority_for_the_exact_reviewed_input() {
        let mut grants = ToolPolicy::default();
        grants.set_grant(Capability::ExecuteCommand, Grant::Always);
        let handle = McpToolPolicy::new(grants);
        let (_stop, active) = watch::channel(false);
        let (_rotate, token) = watch::channel(0);
        let authorize = |automatic| {
            let policy = PolicyCheck::new(&handle);
            policy.authorize(
                &ApprovalOperation::ExecuteTerminalCommand {
                    session_id: "session".into(),
                    session_label: "web".into(),
                    command: "echo edited".into(),
                },
                false,
                automatic,
            );
            McpWriteRequest {
                authorized: policy.authorized,
                shutdown: active.clone(),
                closed: active.clone(),
                cancelled: active.clone(),
                token: token.clone(),
                claimed: Arc::default(),
            }
        };

        let automatic = authorize(true);
        handle.set(ToolPolicy::default());
        assert!(matches!(
            automatic.begin(),
            Err(McpBackendError::PolicyDenied { .. })
        ));
        assert!(authorize(false).begin().is_ok());

        let reviewed = authorize(false);
        handle.set(ToolPolicy {
            deny: vec!["echo edited".to_owned()],
            ..ToolPolicy::default()
        });
        assert!(matches!(
            reviewed.begin(),
            Err(McpBackendError::PolicyDenied { .. })
        ));
    }
}
