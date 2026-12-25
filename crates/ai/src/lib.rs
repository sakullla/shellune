//! Render-independent streaming LLM client and explicit context builder for Shellune (R5, R6, R9).
//!
//! This crate has zero GPUI dependency and zero external MCP Client functionality (R9):
//!
//! * [`AiClient`] streams OpenAI Chat Completions, OpenAI Responses, and Anthropic
//!   SSE responses and runs secret-safe connection probes ([`AiClient::test_connection`])
//!   over `ureq 3.5.2` (rustls + platform-verifier
//!   + socks-proxy), honoring real-time [`std::sync::atomic::AtomicBool`] cancellation;
//! * [`ExplicitContext`] and [`ContextChip`] assemble only user-selected chips
//!   (selected terminal text, OSC 133/633 command blocks, desensitized host metadata,
//!   and Runbook notes) — empty context emits zero terminal scrollback or secret fields,
//!   and terminal-text chips are secret-redacted before sending unless lifted per chip;
//! * [`inline_command_system_prompt`] and [`parse_inline_command_response`] drive the
//!   single-shot terminal inline command generator;
//! * [`resolve_endpoint_url`] enforces the non-loopback plaintext `http://` risk guard
//!   before opening any connection;
//! * [`AiError`] keeps every error structured and redacts API keys.

mod client;
mod context;
mod error;
mod http;
mod inline_command;
mod sse;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

#[cfg(test)]
mod tests;

pub use client::{
    AiClient, AiTokenUsage, ChatRequest, DEFAULT_ANTHROPIC_MAX_TOKENS, DEFAULT_SYSTEM_PROMPT,
    FinishReason, StreamEvent, StreamResponse,
};
pub use context::{
    AiToolCall, AiToolSpec, ChatMessage, ChatRole, CommandBlockContext, ContextChip,
    ExplicitContext, FileContext, FileContextError, FileContextSource, HostMetadataContext,
    ImageAttachment, MAX_CONTEXT_CHIP_CHARS, MAX_IMAGE_ATTACHMENT_BYTES, MAX_IMAGES_PER_TURN,
    MonitorContext, MonitorContextKind, NoteContext, SnippetContext, assemble_user_prompt,
};
pub use error::AiError;
pub use http::{
    ANTHROPIC_API_VERSION, AiTimeouts, DEFAULT_CONNECT_TIMEOUT, DEFAULT_IDLE_READ_TIMEOUT,
    DEFAULT_RESPONSE_TIMEOUT, DEFAULT_TEST_CONNECTION_TIMEOUT, resolve_endpoint_url,
    resolve_models_url,
};
pub use inline_command::{
    InlineCommandContext, InlineCommandParseError, InlineCommandRisk, InlineCommandSuggestion,
    inline_command_system_prompt, parse_inline_command_response,
};
pub use shellune_core::AiReasoningEffort;
