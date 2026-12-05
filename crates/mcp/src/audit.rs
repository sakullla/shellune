//! Secret-free, bounded tool-call audit records for the local MCP Server (R7, R9).
//!
//! Every `tools/call` dispatch produces one [`McpAuditEvent`] delivered to an
//! optional [`McpAuditObserver`] configured on [`crate::McpServerConfig`].
//! Events stay strictly device-local (in-memory or app-owned ring buffer, never
//! synced) and structurally omit Bearer Tokens, passwords, private keys, raw
//! terminal scrollback, command bodies, and note bodies.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use shellune_core::SecretString;
use uuid::Uuid;

use crate::backend::truncate_head_utf8;
use crate::error::redact_secret;

/// Maximum UTF-8 byte length for [`McpAuditEvent::caller`].
pub const MAX_AUDIT_CALLER_BYTES: usize = 96;

/// Maximum UTF-8 byte length for [`McpAuditEvent::tool_name`].
pub const MAX_AUDIT_TOOL_NAME_BYTES: usize = 64;

/// Maximum UTF-8 byte length for [`McpAuditEvent::target_summary`].
pub const MAX_AUDIT_TARGET_BYTES: usize = 160;

/// Maximum UTF-8 byte length for [`McpAuditEvent::error_summary`].
pub const MAX_AUDIT_ERROR_BYTES: usize = 160;

/// Outcome recorded for one MCP tool invocation (R7).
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
    /// Tool call failed parameter validation, preflight, execution, or was cancelled.
    Failed,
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
    /// Bounded, secret-free summary of the target session, note, or scope filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_summary: Option<String>,
    /// Final disposition of the tool call.
    pub outcome: McpAuditOutcome,
    /// Total elapsed wall-clock duration in milliseconds (including approval wait).
    pub duration_ms: u64,
    /// Bounded, secret-redacted error or denial detail when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
}

/// Callback invoked synchronously after each MCP `tools/call` completes.
///
/// Implementations should be fast and non-blocking (for example, pushing into
/// a mutex-guarded ring buffer or unbounded channel).
pub type McpAuditObserver = Arc<dyn Fn(McpAuditEvent) + Send + Sync>;

impl McpAuditEvent {
    /// Constructs a bounded, secret-redacted [`McpAuditEvent`].
    #[must_use]
    pub(crate) fn build(
        caller: &str,
        tool_name: &str,
        target_summary: Option<&str>,
        outcome: McpAuditOutcome,
        duration_ms: u64,
        error_summary: Option<&str>,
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
        }
    }
}

/// Normalizes `raw` to a single bounded UTF-8 line while redacting `active_token`
/// and common credential patterns (Bearer tokens, `shl_mcp_*`, `sk-*`, PEM
/// private key blocks, and inline `password=`/`token=`/`secret=`/`api_key=` pairs).
#[must_use]
pub(crate) fn sanitize_audit_text(
    raw: &str,
    max_bytes: usize,
    active_token: Option<&SecretString>,
) -> String {
    if raw.is_empty() || max_bytes == 0 {
        return String::new();
    }

    let step1 = match active_token {
        Some(secret) => redact_secret(raw, secret),
        None => raw.to_owned(),
    };

    let step2 = scrub_pem_private_keys(&step1);

    // Collapse all control characters (newlines, tabs, ESC, NUL, etc.) into spaces.
    let single_line: String = step2
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();

    let mut out_tokens: Vec<String> = Vec::new();
    let mut redact_next = false;

    for token in single_line.split_whitespace() {
        if redact_next {
            redact_next = false;
            out_tokens.push("<redacted>".to_owned());
            continue;
        }
        if token.eq_ignore_ascii_case("bearer") {
            redact_next = true;
            out_tokens.push(token.to_owned());
            continue;
        }
        out_tokens.push(scrub_token(token));
    }

    let cleaned = out_tokens.join(" ");
    bound_utf8_with_ellipsis(&cleaned, max_bytes)
}

fn scrub_pem_private_keys(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("-----BEGIN ") {
        let after_begin = &rest[start..];
        let Some(header_end_rel) = after_begin.find("-----") else {
            break;
        };
        let after_first = &after_begin[header_end_rel + 5..];
        let Some(second_marker_rel) = after_first.find("-----") else {
            break;
        };
        let label = &after_first[..second_marker_rel];
        if label.to_ascii_uppercase().contains("PRIVATE KEY") {
            result.push_str(&rest[..start]);
            result.push_str("<redacted>");
            let after_header = &after_first[second_marker_rel + 5..];
            if let Some(end_begin) = after_header.find("-----END ") {
                let tail = &after_header[end_begin + 9..];
                if let Some(end_finish) = tail.find("-----") {
                    rest = &tail[end_finish + 5..];
                    continue;
                }
            }
            // Unclosed PEM private key block: redact through the end of the string.
            return result;
        }
        let advance = start + 11;
        result.push_str(&rest[..advance]);
        rest = &rest[advance..];
    }

    result.push_str(rest);
    result
}

fn scrub_token(token: &str) -> String {
    // Handle inline key=value pairs (e.g. password=..., api_key=..., token=...).
    if let Some((lhs, rhs)) = token.split_once('=') {
        let key_lower = lhs
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .to_ascii_lowercase();
        if is_sensitive_key(&key_lower) && !rhs.is_empty() {
            return format!("{lhs}=<redacted>");
        }
        if contains_secret_prefix(rhs) {
            return format!("{lhs}=<redacted>");
        }
    }

    if contains_secret_prefix(token) {
        return "<redacted>".to_owned();
    }

    token.to_owned()
}

fn is_sensitive_key(key_lower: &str) -> bool {
    matches!(
        key_lower,
        "password"
            | "passwd"
            | "passphrase"
            | "token"
            | "bearer"
            | "secret"
            | "api_key"
            | "apikey"
            | "api-key"
            | "access_token"
            | "refresh_token"
            | "authorization"
            | "private_key"
            | "shellune_mcp_token"
    )
}

fn contains_secret_prefix(value: &str) -> bool {
    let trimmed =
        value.trim_matches(|c: char| matches!(c, '\'' | '"' | ',' | ';' | ')' | '(' | ']'));
    if trimmed.contains("shl_mcp_") {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("sk-")
        && rest.len() >= 12
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return true;
    }
    false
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
