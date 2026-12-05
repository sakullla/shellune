//! Render-independent local MCP Server (`127.0.0.1` Streamable HTTP) and
//! `stdio` bridge for Shellune (R7, R8, R10, R11).
//!
//! This crate has zero GPUI dependency so protocol transport, authentication,
//! anti-DNS-rebinding `Origin` checks, bounded terminal output truncation,
//! desensitized metadata, and interactive approval gating can all be verified
//! headlessly on real loopback sockets.
//!
//! Key security guarantees:
//! * [`McpServer`] binds strictly to `127.0.0.1` and rejects non-loopback addresses.
//! * Every HTTP request validates `Origin` and `Host` (`403 Forbidden`) and checks
//!   `Authorization: Bearer <token>` in constant time (`401 Unauthorized`).
//! * [`tool_catalog`] exposes exactly 6 read-only desensitized tools and 4
//!   approval-gated write/exec tools, excluding auto-connect, SFTP mutations,
//!   credential reads, and auto-run bypass parameters (R10).
//! * [`run_stdio_bridge`] forwards JSON-RPC strictly over `stdin`/`stdout` (with
//!   redacted diagnostics on `stderr`) to a loopback Streamable HTTP endpoint.

mod approval;
mod audit;
mod backend;
mod error;
mod protocol;
mod security;
mod server;
mod stdio;
mod tools;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use approval::{
    ApprovalDecision, ApprovalGate, ApprovalOperation, ApprovalReceiver, ApprovalRequest,
    ApprovalRiskAssessment, ApprovalRiskLevel, ApprovalRiskReason, BoxFuture, ChannelApprovalGate,
    McpCallerInfo, PendingApproval, approval_channel, assess_approval_risk,
};
pub use audit::{
    MAX_AUDIT_CALLER_BYTES, MAX_AUDIT_ERROR_BYTES, MAX_AUDIT_TARGET_BYTES,
    MAX_AUDIT_TOOL_NAME_BYTES, McpAuditEvent, McpAuditObserver, McpAuditOutcome,
};
pub use backend::{
    AppendNoteResult, CreateNoteInput, DEFAULT_BLOCK_MAX_OUTPUT_BYTES,
    DEFAULT_COMMAND_BLOCKS_LIMIT, DEFAULT_READ_MAX_BYTES, DEFAULT_READ_MAX_LINES,
    DEFAULT_SEARCH_NOTES_LIMIT, ExecuteCommandResult, InsertTerminalResult,
    MAX_BLOCK_MAX_OUTPUT_BYTES, MAX_COMMAND_BLOCKS_LIMIT, MAX_NOTE_EXCERPT_BYTES,
    MAX_READ_MAX_BYTES, MAX_READ_MAX_LINES, MAX_SEARCH_NOTES_LIMIT, MAX_TERMINAL_INPUT_BYTES,
    McpBackend, McpCodeBlock, McpCommandBlock, McpCommandBlocksResponse, McpHostSummary,
    McpNoteDetail, McpNoteSearchResponse, McpNoteSummary, McpSessionSummary, McpTerminalOutput,
    SearchNotesQuery, enforce_bounded_terminal_text, truncate_head_utf8, truncate_tail_utf8,
};
pub use error::{ApprovalError, McpBackendError, McpProbeError, McpServerError, StdioBridgeError};
pub use protocol::MCP_PROTOCOL_VERSION;
pub use security::{
    constant_time_token_eq, generate_token, is_allowed_host_header, is_allowed_origin,
    is_ipv4_loopback_http_url, is_loopback_http_url, validate_loopback_bind, verify_bearer_header,
};
pub use server::{MCP_ENDPOINT_PATH, McpServer, McpServerConfig, McpServerHandle};
pub use stdio::{
    DEFAULT_PROBE_TIMEOUT, DEFAULT_STDIO_REQUEST_TIMEOUT, DEFAULT_TOKEN_ENV, McpClientPreset,
    StdioBridgeConfig, client_config_snippet, parse_stdio_bridge_args,
    parse_stdio_bridge_args_with_env, probe_local_mcp_endpoint,
    probe_local_mcp_endpoint_with_timeout, run_stdio_bridge, run_stdio_bridge_with_io,
    stdio_client_config_json, streamable_http_client_config_json,
};
pub use tools::{
    APPROVAL_GATED_TOOL_NAMES, DEFAULT_APPROVAL_TIMEOUT, EXPOSED_TOOL_NAMES, ToolAnnotations,
    ToolDefinition, tool_catalog,
};
