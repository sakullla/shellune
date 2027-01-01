//! Structured error types for the local MCP server, backend, approval gate,
//! and stdio bridge (R7, R8, R10).
//!
//! No error variant ever stores or formats a Bearer Token or host credential.

use std::net::SocketAddr;

use shellune_core::SecretString;

/// Why the local MCP HTTP server could not start or update its configuration.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum McpServerError {
    /// The requested bind address is not the IPv4 loopback address `127.0.0.1` (R7).
    #[error("local MCP server can only bind to 127.0.0.1, refusing {addr}")]
    NonLoopbackBind {
        /// The rejected socket address.
        addr: SocketAddr,
    },
    /// The supplied Bearer Token was empty or whitespace-only.
    #[error("local MCP server requires a non-empty Bearer Token")]
    EmptyToken,
    /// Random bytes could not be obtained from the operating system CSPRNG.
    #[error("could not generate a random MCP Bearer Token: {reason}")]
    RandomUnavailable {
        /// Underlying OS entropy failure description.
        reason: String,
    },
    /// The requested loopback port is already in use by another process (R7).
    #[error(
        "loopback port {port} is already in use; choose another port or use 0 for automatic selection"
    )]
    PortInUse {
        /// The colliding TCP port.
        port: u16,
    },
    /// Binding the loopback TCP listener failed for another I/O reason.
    #[error("failed to bind local MCP server on {addr}: {reason}")]
    BindFailed {
        /// Address attempted.
        addr: SocketAddr,
        /// Sanitized I/O error text.
        reason: String,
    },
}

/// Why an approval-gated MCP tool call did not receive user approval (R8).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalError {
    /// The user explicitly rejected the operation in the Shellune window.
    #[error("the operation was denied by the user")]
    Denied {
        /// Optional human-readable rejection reason.
        reason: Option<String>,
    },
    /// The approval prompt was not answered before the timeout elapsed.
    #[error("approval timed out after {timeout_secs} seconds without a decision")]
    TimedOut {
        /// Timeout that elapsed.
        timeout_secs: u64,
    },
    /// The server stopped or the MCP session was terminated while awaiting approval.
    #[error("approval was cancelled because the MCP session closed or the server stopped")]
    Cancelled,
    /// No Shellune window approval receiver is attached to handle interactive approval.
    #[error("interactive approval is currently unavailable in the Shellune window")]
    Unavailable,
}

impl ApprovalError {
    /// Stable machine-readable error code exposed in structured MCP tool errors.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Denied { .. } => "approval_denied",
            Self::TimedOut { .. } => "approval_timed_out",
            Self::Cancelled => "approval_cancelled",
            Self::Unavailable => "approval_unavailable",
        }
    }
}

/// Domain or operational error returned by [`crate::McpBackend`] implementations (R8).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum McpBackendError {
    /// The policy no longer permits the reviewed operation.
    #[error("the tool policy changed before execution: {reason}")]
    PolicyDenied {
        /// Why this request needs to be refused or reviewed again.
        reason: String,
    },
    /// A queued side effect had not begun when the request was cancelled.
    #[error("the request was cancelled before execution")]
    RequestCancelled,
    /// The Runbook Notes module is disabled in Shellune settings (R1, R8).
    #[error("Runbook notes are disabled in Shellune settings")]
    NotesDisabled,
    /// No open session matches `session_id`.
    #[error("session '{session_id}' was not found")]
    SessionNotFound {
        /// Requested session identifier.
        session_id: String,
    },
    /// The target session exists in history/tab state but is no longer live (R8).
    #[error("session '{session_id}' is closed and no longer accepts terminal operations")]
    SessionClosed {
        /// Closed session identifier.
        session_id: String,
    },
    /// The target session is a non-terminal pane (such as RDP or VNC).
    #[error("session '{session_id}' does not support terminal text or command operations")]
    SessionNotTerminal {
        /// Non-terminal session identifier.
        session_id: String,
    },
    /// No saved note matches `note_id`.
    #[error("runbook note '{note_id}' was not found")]
    NoteNotFound {
        /// Requested note identifier.
        note_id: String,
    },
    /// No saved host matches `host_id`.
    #[error("saved host '{host_id}' was not found")]
    HostNotFound {
        /// Requested host identifier.
        host_id: String,
    },
    /// The target host has not authorized MCP/AI agent use (R6).
    #[error("{}", host_not_authorized_message(host_id, session_id.as_deref()))]
    HostNotAuthorized {
        /// Saved host identifier whose MCP permission is off.
        host_id: String,
        /// Session identifier that resolved to that host, when applicable.
        session_id: Option<String>,
    },
    /// The saved host's protocol is not supported by this MCP operation.
    #[error("protocol '{protocol}' is not supported by this MCP operation")]
    UnsupportedProtocol {
        /// Wire protocol name.
        protocol: String,
    },
    /// SFTP is unavailable on the target session (for example non-SSH or subsystem disabled).
    #[error("SFTP is unavailable for session '{session_id}': {reason}")]
    SftpUnavailable {
        /// Target session identifier.
        session_id: String,
        /// Sanitized unavailability reason.
        reason: String,
    },
    /// Remote file appears to be binary (for example contains NUL bytes or invalid UTF-8).
    #[error("remote file '{path}' appears to be binary and cannot be read as UTF-8 text")]
    BinaryFileRejected {
        /// Remote path rejected.
        path: String,
    },
    /// Connecting to a saved host failed or timed out.
    #[error("failed to connect to host '{host_id}': {reason}")]
    ConnectFailed {
        /// Requested host identifier.
        host_id: String,
        /// Sanitized connection failure detail (never includes secrets).
        reason: String,
    },
    /// Domain validation failed (for example invalid title, tag, scope, or body limit).
    #[error("invalid input: {reason}")]
    InvalidInput {
        /// Validation failure reason.
        reason: String,
    },
    /// An internal or storage operation failed.
    #[error("backend operation failed: {reason}")]
    Internal {
        /// Sanitized failure detail (never includes secrets).
        reason: String,
    },
}

fn host_not_authorized_message(host_id: &str, session_id: Option<&str>) -> String {
    match session_id {
        Some(session_id) => format!(
            "session '{session_id}' belongs to host '{host_id}', which is not authorized for MCP or AI agent use; enable 'Allow MCP/AI agent use' for that host"
        ),
        None => format!(
            "host '{host_id}' is not authorized for MCP or AI agent use; enable 'Allow MCP/AI agent use' for that host"
        ),
    }
}

impl McpBackendError {
    /// Stable machine-readable error code exposed in structured MCP tool errors.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::PolicyDenied { .. } => "policy_denied",
            Self::RequestCancelled => "request_cancelled",
            Self::NotesDisabled => "notes_disabled",
            Self::SessionNotFound { .. } => "session_not_found",
            Self::SessionClosed { .. } => "session_closed",
            Self::SessionNotTerminal { .. } => "session_not_terminal",
            Self::NoteNotFound { .. } => "note_not_found",
            Self::HostNotFound { .. } => "host_not_found",
            Self::HostNotAuthorized { .. } => "host_not_authorized",
            Self::UnsupportedProtocol { .. } => "unsupported_protocol",
            Self::SftpUnavailable { .. } => "sftp_unavailable",
            Self::BinaryFileRejected { .. } => "binary_file_rejected",
            Self::ConnectFailed { .. } => "connect_failed",
            Self::InvalidInput { .. } => "invalid_input",
            Self::Internal { .. } => "internal_error",
        }
    }
}

/// Errors from parsing CLI arguments or running the `stdio` bridge (R7).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StdioBridgeError {
    /// CLI argument parsing failed.
    #[error("invalid mcp-stdio arguments: {reason}")]
    InvalidArgs {
        /// Actionable usage detail.
        reason: String,
    },
    /// The bridge refused a non-loopback endpoint URL so the Bearer Token cannot leak.
    #[error(
        "mcp-stdio only connects to loopback URLs (127.0.0.1, localhost, or [::1]); refused '{url}'"
    )]
    NonLoopbackUrl {
        /// The rejected URL.
        url: String,
    },
    /// The required Bearer Token environment variable was unset or empty.
    #[error("missing Bearer Token in environment variable '{env_var}'")]
    MissingToken {
        /// Name of the environment variable that was checked.
        env_var: String,
    },
    /// Standard input/output failure while reading or writing JSON-RPC lines.
    #[error("stdio transport I/O failed: {reason}")]
    Io {
        /// Sanitized I/O failure message.
        reason: String,
    },
}

/// Errors returned by [`crate::probe_local_mcp_endpoint`] during a loopback
/// `127.0.0.1` health self-test (R7).
///
/// No variant ever stores or formats the Bearer Token.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum McpProbeError {
    /// The probe refused a URL that does not target IPv4 loopback `127.0.0.1`.
    #[error("local MCP self-test only probes http://127.0.0.1 endpoints; refused '{url}'")]
    NonLoopbackUrl {
        /// The rejected endpoint URL.
        url: String,
    },
    /// The supplied Bearer Token was empty or whitespace-only.
    #[error("local MCP self-test requires a non-empty Bearer Token")]
    EmptyToken,
    /// The server rejected the Bearer Token with HTTP `401 Unauthorized`.
    #[error("local MCP endpoint rejected the Bearer Token (HTTP 401)")]
    Unauthorized,
    /// The server rejected the request headers with HTTP `403 Forbidden`.
    #[error("local MCP endpoint rejected the request origin or host (HTTP 403)")]
    Forbidden,
    /// The server returned an unexpected HTTP status code.
    #[error("local MCP endpoint returned unexpected HTTP {status}")]
    HttpStatus {
        /// HTTP status code received.
        status: u16,
    },
    /// The endpoint did not complete `initialize` + `ping` within the probe timeout.
    #[error("local MCP self-test timed out after {timeout_ms} ms")]
    TimedOut {
        /// Timeout budget in milliseconds.
        timeout_ms: u64,
    },
    /// The endpoint could not be reached over `127.0.0.1`.
    #[error("could not reach local MCP endpoint: {reason}")]
    Transport {
        /// Secret-redacted transport error text.
        reason: String,
    },
    /// The endpoint responded with malformed or non-MCP JSON-RPC data.
    #[error("local MCP endpoint returned an invalid MCP response: {reason}")]
    InvalidResponse {
        /// Secret-redacted validation failure description.
        reason: String,
    },
}

/// Replaces any literal occurrence of `secret` inside `text` with `<redacted>`.
#[must_use]
pub(crate) fn redact_secret(text: &str, secret: &SecretString) -> String {
    let raw = secret.expose();
    if raw.is_empty() || !text.contains(raw) {
        return text.to_owned();
    }
    text.replace(raw, "<redacted>")
}
