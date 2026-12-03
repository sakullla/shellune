//! Structured, secret-safe errors for [`crate::AiClient`] (R5, R6).
//!
//! No variant carries a raw API key, and every server- or transport-originated
//! message is passed through [`redact_secret`] before it enters an [`AiError`].

use shellune_core::SecretString;

/// Maximum length of a sanitized diagnostic message kept inside [`AiError`].
const MAX_ERROR_MESSAGE_CHARS: usize = 512;

/// Structured failure returned by the AI client.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    /// The provider configuration or base URL is invalid.
    #[error("invalid AI provider configuration: {reason}")]
    InvalidConfig {
        /// Human-readable validation problem.
        reason: String,
    },

    /// Plaintext `http://` to a non-loopback host was not explicitly confirmed (R5).
    #[error(
        "plain http:// to non-loopback host \"{host}\" requires explicit insecure-HTTP confirmation"
    )]
    InsecureHttpNotConfirmed {
        /// The non-loopback host extracted from the base URL.
        host: String,
    },

    /// The chat request had neither a non-empty prompt nor prior messages.
    #[error("the AI request has no messages to send")]
    EmptyRequest,

    /// The request was cancelled via the cancellation flag (R1, R5).
    #[error("AI request was cancelled")]
    Cancelled,

    /// The provider rejected authentication or permissions (HTTP 401/403).
    #[error("AI authentication failed (HTTP {status}): {message}")]
    Authentication {
        /// HTTP status code (or 401/403).
        status: u16,
        /// Sanitized provider message, never containing the raw API key.
        message: String,
    },

    /// The provider rate-limited or overloaded the request (HTTP 429/529).
    #[error("AI provider rate limit or overload (HTTP {status}): {message}")]
    RateLimited {
        /// HTTP status code.
        status: u16,
        /// Optional `Retry-After` hint in seconds.
        retry_after_secs: Option<u64>,
        /// Sanitized provider message.
        message: String,
    },

    /// The provider returned another non-success HTTP status or in-stream error.
    #[error("AI provider returned an error (HTTP {status}): {message}")]
    Provider {
        /// HTTP status code (or 0 for an in-stream error event).
        status: u16,
        /// Sanitized provider message.
        message: String,
    },

    /// Connecting, waiting for headers, or waiting for the next stream chunk timed out.
    #[error("AI request timed out")]
    Timeout,

    /// Transport, DNS, TLS, proxy, or socket I/O failure.
    #[error("could not reach AI provider: {reason}")]
    Network {
        /// Sanitized transport reason.
        reason: String,
    },

    /// The provider returned an unreadable body or malformed SSE/JSON payload.
    #[error("unexpected response from AI provider: {reason}")]
    InvalidResponse {
        /// Sanitized parse error detail.
        reason: String,
    },
}

impl AiError {
    /// Whether this failure represents explicit cancellation.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// Removes any occurrence of `api_key` from `text`, collapses control characters
/// into single spaces, and caps the output length.
#[must_use]
pub(crate) fn redact_secret(text: &str, api_key: Option<&SecretString>) -> String {
    let mut sanitized = text.to_owned();
    if let Some(secret) = api_key {
        let raw = secret.expose();
        if !raw.is_empty() {
            sanitized = sanitized.replace(raw, "[REDACTED]");
        }
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != raw {
            sanitized = sanitized.replace(trimmed, "[REDACTED]");
        }
    }

    let mut clean = String::with_capacity(sanitized.len().min(MAX_ERROR_MESSAGE_CHARS));
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in sanitized.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if prev_space || clean.is_empty() {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= MAX_ERROR_MESSAGE_CHARS {
            clean.push('…');
            break;
        }
        clean.push(mapped);
        count += 1;
    }

    while clean.ends_with(' ') {
        clean.pop();
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secret_scrubs_raw_and_trimmed_keys_and_controls() {
        let key = SecretString::new("  sk-test-secret-12345  ");
        let raw = "invalid key: sk-test-secret-12345\nheader: Bearer   sk-test-secret-12345  ";
        let scrubbed = redact_secret(raw, Some(&key));
        assert!(!scrubbed.contains("sk-test-secret-12345"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED]"), "{scrubbed}");
        assert!(!scrubbed.contains('\n'), "{scrubbed}");
    }

    #[test]
    fn redact_secret_caps_length_on_utf8_boundaries() {
        let long = "错误".repeat(400);
        let scrubbed = redact_secret(&long, None);
        assert!(scrubbed.chars().count() <= MAX_ERROR_MESSAGE_CHARS + 1);
        assert!(scrubbed.ends_with('…'));
    }
}
