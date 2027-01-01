//! Render-independent local MCP `2025-06-18` Server (`127.0.0.1` Streamable HTTP)
//! and concurrent `stdio` bridge for Shellune (R3, R7, R8, R9, R10, R11).
//!
//! This crate has zero GPUI dependency so protocol transport, authentication,
//! anti-DNS-rebinding `Origin` checks, shared secret redaction, deterministic
//! high-risk and alternate-screen TUI classification, bounded terminal output
//! truncation, Resources/Prompts, SFTP & approval-gated host connection
//! dispatch, and interactive approval gating can all be verified headlessly
//! on real loopback sockets.
//!
//! Key security guarantees:
//! * [`McpServer`] binds strictly to `127.0.0.1` and rejects non-loopback addresses.
//! * Every HTTP request validates `Origin` and `Host` (`403 Forbidden`) and checks
//!   `Authorization: Bearer <token>` in constant time (`401 Unauthorized`).
//! * [`redact_sensitive_text`] scrubs active tokens, PEM private keys, Bearer/API
//!   tokens, and inline credential assignments across terminal reads, command blocks,
//!   SFTP text reads, and audit records.
//! * [`tool_catalog`] exposes 12 read-only desensitized tools (including 3 zero-invasive
//!   system monitor tools) and 11 approval-gated write/exec/SFTP/connect tools with zero
//!   Vault credential access and zero auto-approve bypass parameters (R5, R10, R11).
//! * [`run_stdio_bridge`] forwards JSON-RPC concurrently over `stdin`/`stdout` (with
//!   redacted diagnostics on `stderr`) and transparently recovers from stale sessions.
//! * [`ExternalMcpClient`] connects built-in AI Assistant mode to external `stdio` and
//!   `Streamable HTTP` MCP servers with strict timeouts, secret scrubbing, and crash isolation.

mod approval;
mod audit;
mod backend;
mod client;
mod error;
mod protocol;
mod redact;
mod security;
mod server;
mod stdio;
mod tools;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use approval::{
    ApprovalContext, ApprovalDecision, ApprovalGate, ApprovalOperation, ApprovalReceiver,
    ApprovalRequest, ApprovalRiskAssessment, ApprovalRiskLevel, ApprovalRiskReason, BoxFuture,
    ChannelApprovalGate, EditedApprovalPayload, McpCallerInfo, McpToolPolicy, PendingApproval,
    SftpWriteDiff, SftpWritePreview, approval_channel, assess_approval_risk,
    assess_approval_risk_with_context,
};
pub use audit::{
    MAX_AUDIT_CALLER_BYTES, MAX_AUDIT_ERROR_BYTES, MAX_AUDIT_TARGET_BYTES,
    MAX_AUDIT_TOOL_NAME_BYTES, McpAuditEvent, McpAuditObserver, McpAuditOutcome,
};
pub use backend::{
    AppendNoteResult, CommandStatus, CreateNoteInput, DEFAULT_BLOCK_MAX_OUTPUT_BYTES,
    DEFAULT_COMMAND_BLOCKS_LIMIT, DEFAULT_EXECUTE_WAIT_TIMEOUT_SECS, DEFAULT_LIST_SNIPPETS_LIMIT,
    DEFAULT_MONITOR_PROCESSES_LIMIT, DEFAULT_MONITOR_RUNTIME_LIMIT, DEFAULT_READ_MAX_BYTES,
    DEFAULT_READ_MAX_LINES, DEFAULT_SEARCH_NOTES_LIMIT, DEFAULT_SFTP_LIST_LIMIT,
    DEFAULT_SFTP_READ_MAX_BYTES, ExecuteCommandOptions, ExecuteCommandResult, InsertTerminalResult,
    MAX_BLOCK_MAX_OUTPUT_BYTES, MAX_COMMAND_BLOCKS_LIMIT, MAX_EXECUTE_WAIT_TIMEOUT_SECS,
    MAX_LIST_SNIPPETS_LIMIT, MAX_MONITOR_PROCESSES_LIMIT, MAX_MONITOR_RUNTIME_LIMIT,
    MAX_NOTE_EXCERPT_BYTES, MAX_READ_MAX_BYTES, MAX_READ_MAX_LINES, MAX_SEARCH_NOTES_LIMIT,
    MAX_SFTP_LIST_LIMIT, MAX_SFTP_READ_MAX_BYTES, MAX_SFTP_WRITE_BYTES, MAX_TERMINAL_INPUT_BYTES,
    McpBackend, McpCodeBlock, McpCommandBlock, McpCommandBlocksResponse, McpCpuCoreMetric,
    McpDiskIoMetric, McpDiskMountMetric, McpHostAccess, McpHostSummary, McpMemoryMetric,
    McpMonitorContainerEntry, McpMonitorContainerPort, McpMonitorMetricsResult,
    McpMonitorPortEntry, McpMonitorProcessEntry, McpMonitorProcessSort, McpMonitorProcessesResult,
    McpMonitorRuntimeQuery, McpMonitorRuntimeResult, McpMonitorServiceEntry, McpNetInterfaceMetric,
    McpNoteDetail, McpNoteSearchResponse, McpNoteSummary, McpSessionSummary, McpSftpDeleteResult,
    McpSftpEntry, McpSftpListDirResult, McpSftpReadFileResult, McpSftpRenameResult,
    McpSftpTransferResult, McpSftpWriteFileResult, McpSnippetListResponse, McpSnippetSummary,
    McpSwapMetric, McpTerminalOutput, ReadableTerminalOutput, SearchNotesQuery,
    TerminalSessionPreflight, UpdateNoteInput, enforce_bounded_terminal_text, truncate_head_utf8,
    truncate_tail_utf8,
};
pub use client::{
    DEFAULT_EXTERNAL_CLIENT_TIMEOUT, ExternalMcpClient, ExternalMcpClientConfig,
    ExternalMcpClientError, ExternalMcpClientTransport, ExternalMcpServerInfo, ExternalMcpTool,
    ExternalMcpToolCallResult, MAX_EXTERNAL_RESPONSE_BYTES, MAX_EXTERNAL_STDERR_BYTES,
};
pub use error::{ApprovalError, McpBackendError, McpProbeError, McpServerError, StdioBridgeError};
pub use protocol::{ActiveMcpSession, MCP_PROTOCOL_VERSION};
pub use redact::{
    REDACTED_PLACEHOLDER, RedactResult, redact_sensitive_text, redact_sensitive_text_with_secret,
};
pub use security::{
    constant_time_token_eq, generate_token, is_allowed_host_header, is_allowed_origin,
    is_ipv4_loopback_http_url, is_loopback_http_url, validate_loopback_bind, verify_bearer_header,
};
pub use server::{MCP_ENDPOINT_PATH, McpServer, McpServerConfig, McpServerHandle};
pub use stdio::{
    DEFAULT_PROBE_TIMEOUT, DEFAULT_STDIO_REQUEST_TIMEOUT, DEFAULT_TOKEN_ENV, McpClientPreset,
    StdioBridgeConfig, TOKEN_ENV_TEMPLATE, TokenEmbedMode, client_config_snippet,
    client_config_snippet_with_mode, parse_stdio_bridge_args, parse_stdio_bridge_args_with_env,
    probe_local_mcp_endpoint, probe_local_mcp_endpoint_with_timeout, run_stdio_bridge,
    run_stdio_bridge_with_io, stdio_client_config_json, streamable_http_client_config_json,
};
pub use tools::{
    APPROVAL_GATED_TOOL_NAMES, DEFAULT_APPROVAL_TIMEOUT, EXPOSED_TOOL_NAMES, McpWriteRequest,
    POLICY_DENIED_CODE, ToolAnnotations, ToolDefinition, tool_catalog, tool_catalog_for,
};
