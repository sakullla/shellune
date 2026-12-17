//! Shared secret redaction engine for MCP tool outputs, SFTP text reads,
//! built-in AI tool cards, and persistent audit logs (R3, R8, R9, R11).
//!
//! The engine lives in [`shellune_core::redact`] so that crates without an MCP
//! dependency (such as the AI context assembler) can share it; this module
//! re-exports it to keep the established `shellune_mcp` paths stable.

pub use shellune_core::redact::{
    REDACTED_PLACEHOLDER, RedactResult, redact_sensitive_text, redact_sensitive_text_with_secret,
};
