//! Secret-free, bounded tool-call audit records for the local MCP Server (R7, R9).
//!
//! Every `tools/call` dispatch produces one [`McpAuditEvent`] delivered to an
//! optional [`McpAuditObserver`] configured on [`crate::McpServerConfig`].
//! Events stay strictly device-local (persisted only in device-local
//! `mcp_audit.json`, never synced) and structurally omit Bearer Tokens,
//! passwords, private keys, raw terminal scrollback, command bodies, and note
//! bodies.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use shellune_core::SecretString;
use uuid::Uuid;

use crate::backend::truncate_head_utf8;
use crate::redact::redact_sensitive_text_with_secret;

/// Maximum UTF-8 byte length for [`McpAuditEvent::caller`].
pub const MAX_AUDIT_CALLER_BYTES: usize = 96;

/// Maximum UTF-8 byte length for [`McpAuditEvent::tool_name`].
pub const MAX_AUDIT_TOOL_NAME_BYTES: usize = 64;

/// Maximum UTF-8 byte length for [`McpAuditEvent::target_summary`].
pub const MAX_AUDIT_TARGET_BYTES: usize = 160;

/// Maximum UTF-8 byte length for [`McpAuditEvent::error_summary`].
pub const MAX_AUDIT_ERROR_BYTES: usize = 160;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Outcome recorded for one MCP tool invocation (R7, R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuditOutcome {
    /// Read-only tool executed and succeeded without requiring approval.
    ReadAllowed,
    /// Approval-gated tool received explicit user approval and succeeded.
    Approved,
    /// Approval-gated tool was explicitly denied (or dismissed) by the user.
    Denied,
    /// Approval-gated tool timed out waiting for a user decision.
    TimedOut,
    /// Pending approval or in-flight request was cancelled (`notifications/cancelled`,
    /// session revocation/close, server stop, or Bearer Token rotation).
    Cancelled,
    /// Tool call failed parameter validation, preflight, or execution.
    Failed,
    /// Approval-gated tool ran without a prompt because the user's tool policy
    /// allowed it (capability set to always, or an allow-list hit), and succeeded (R4).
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

/// Bounded, secret-free audit record for one local MCP tool invocation (R7, R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuditEvent {
    /// Unique identifier for this audit record.
    pub id: Uuid,
    /// Unix epoch timestamp (seconds) when the tool call finished.
    pub timestamp_unix: u64,
    /// Bounded caller display label (from MCP `initialize` `clientInfo`).
    pub caller: String,
    /// Invoked MCP tool name.
    pub tool_name: String,
    /// Bounded, secret-free summary of the target session, note, path, host, or scope filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_summary: Option<String>,
    /// Final disposition of the tool call.
    pub outcome: McpAuditOutcome,
    /// Total elapsed wall-clock duration in milliseconds (including approval wait).
    pub duration_ms: u64,
    /// Bounded, secret-redacted error or denial detail when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    /// Whether the tool call triggered a high-risk or alternate-screen TUI warning.
    #[serde(default, skip_serializing_if = "is_false")]
    pub high_risk: bool,
}

/// Callback invoked synchronously after each MCP `tools/call` completes.
///
/// Implementations should be fast and non-blocking (for example, pushing into
/// a mutex-guarded ring buffer or unbounded channel).
pub type McpAuditObserver = Arc<dyn Fn(McpAuditEvent) + Send + Sync>;

impl McpAuditEvent {
    /// Constructs a bounded, secret-redacted [`McpAuditEvent`].
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub(crate) fn build(
        caller: &str,
        tool_name: &str,
        target_summary: Option<&str>,
        outcome: McpAuditOutcome,
        duration_ms: u64,
        error_summary: Option<&str>,
        high_risk: bool,
        active_token: Option<&SecretString>,
    ) -> Self {
        let timestamp_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let caller_clean = sanitize_audit_text(caller, MAX_AUDIT_CALLER_BYTES, active_token);
        let caller = if caller_clean.is_empty() {
            "mcp-client".to_owned()
        } else {
            caller_clean
        };

        let tool_name = sanitize_audit_text(tool_name, MAX_AUDIT_TOOL_NAME_BYTES, active_token);

        let target_summary = target_summary
            .map(|raw| sanitize_audit_text(raw, MAX_AUDIT_TARGET_BYTES, active_token))
            .filter(|s| !s.is_empty());

        let error_summary = error_summary
            .map(|raw| sanitize_audit_text(raw, MAX_AUDIT_ERROR_BYTES, active_token))
            .filter(|s| !s.is_empty());

        Self {
            id: Uuid::new_v4(),
            timestamp_unix,
            caller,
            tool_name,
            target_summary,
            outcome,
            duration_ms,
            error_summary,
            high_risk,
        }
    }
}

/// Normalizes `raw` to a single bounded UTF-8 line while redacting `active_token`
/// and common credential patterns via [`crate::redact::redact_sensitive_text`].
#[must_use]
pub(crate) fn sanitize_audit_text(
    raw: &str,
    max_bytes: usize,
    active_token: Option<&SecretString>,
) -> String {
    if raw.is_empty() || max_bytes == 0 {
        return String::new();
    }

    let redacted = redact_sensitive_text_with_secret(raw, active_token).text;

    // Collapse all control characters (newlines, tabs, ESC, NUL, etc.) and runs
    // of whitespace into single ASCII spaces so audit records remain single-line.
    let mut cleaned = String::with_capacity(redacted.len());
    let mut prev_space = true;
    for ch in redacted.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    bound_utf8_with_ellipsis(trimmed, max_bytes)
}

fn bound_utf8_with_ellipsis(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= 3 {
        return truncate_head_utf8(text, max_bytes).0.to_owned();
    }
    let (prefix, _) = truncate_head_utf8(text, max_bytes - 3);
    format!("{prefix}...")
}
