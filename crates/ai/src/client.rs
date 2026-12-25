//! Streaming OpenAI-compatible, OpenAI Responses and Anthropic LLM client on `ureq 3.5.2`.
//!
//! Supports Pure Chat (zero tool definitions) and built-in internal tool calling
//! across all three protocols, with explicit context chips, token usage, reasoning
//! deltas, and real-time cancellation. Contains zero external MCP Client
//! functionality (R9, R11).

use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shellune_core::{
    AiProtocol, AiProviderConfig, AiReasoningEffort, SecretString, check_ai_model,
};

use crate::context::{
    AiToolCall, AiToolSpec, ChatMessage, ChatRole, ExplicitContext, assemble_user_prompt,
};
use crate::error::{AiError, redact_secret};
use crate::http::{
    ANTHROPIC_API_VERSION, AiTimeouts, DEFAULT_TEST_CONNECTION_TIMEOUT, agent_for,
    classify_transport_error, resolve_endpoint_url, resolve_models_url,
};
use crate::sse::SseReader;

/// Default system prompt used when [`ChatRequest::system_prompt`] is `None`.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are the built-in AI assistant inside Shellune, a terminal and operations client. \
Answer clearly and concisely based only on the user's request and any explicitly attached context. \
When suggesting shell commands, place them inside fenced Markdown code blocks (e.g. ```sh) \
so the user can review and insert or confirm-run them safely. \
Never ask the user to paste passwords, private keys, or API tokens.";

/// Default `max_tokens` sent to Anthropic when [`ChatRequest::max_tokens`] is `None`.
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 4096;

/// Maximum error response body size read from a failing HTTP response (64 KiB).
const MAX_ERROR_BODY_BYTES: u64 = 64 * 1024;

/// Maximum non-streaming JSON fallback body size (4 MiB).
const MAX_JSON_BODY_BYTES: u64 = 4 * 1024 * 1024;

/// Poll interval used by the background cancellation watcher to interrupt a
/// blocked socket via `ureq::Agent::shutdown()`.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Minimal user prompt sent by [`AiClient::test_connection`].
const TEST_CONNECTION_PROMPT: &str = "ping";

/// Minimal output token cap sent by [`AiClient::test_connection`] for
/// OpenAI Chat Completions and Anthropic protocols.
const TEST_CONNECTION_MAX_TOKENS: u32 = 1;

/// Minimal output token cap sent by [`AiClient::test_connection`] for
/// OpenAI Responses (which enforces a minimum of 16 output tokens).
const TEST_CONNECTION_RESPONSES_MAX_OUTPUT_TOKENS: u32 = 16;

/// Controls response validation strictness between full chat turns and
/// minimal connection-probe requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseMode {
    Chat,
    ConnectionProbe,
}

/// Why the model stopped generating tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishReason {
    /// Natural stop / end of turn.
    Stop,
    /// Output token limit reached.
    Length,
    /// Filtered by provider safety policy.
    ContentFilter,
    /// The model paused to invoke one or more tools.
    ToolCalls,
    /// Any other provider-specific stop reason.
    Other(String),
}

impl FinishReason {
    /// Stable lowercase identifier suitable for persistence and diagnostics.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::ToolCalls => "tool_calls",
            Self::Other(other) => other.as_str(),
        }
    }

    fn parse(raw: &str) -> Self {
        match raw.trim() {
            "stop" | "end_turn" | "stop_sequence" => Self::Stop,
            "length" | "max_tokens" | "max_output_tokens" => Self::Length,
            "content_filter" => Self::ContentFilter,
            "tool_calls" | "tool_use" | "function_call" => Self::ToolCalls,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// Token usage counts reported by the provider for one completion turn (R2, R4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiTokenUsage {
    /// Prompt / input token count.
    pub input_tokens: u64,
    /// Completion / output token count.
    pub output_tokens: u64,
    /// Total token count (`input_tokens + output_tokens` when omitted by the provider).
    pub total_tokens: u64,
}

impl AiTokenUsage {
    /// Builds a token usage record, filling `total_tokens` from
    /// `input_tokens + output_tokens` when omitted or zero while inputs/outputs
    /// are non-zero.
    #[must_use]
    pub fn new(input_tokens: u64, output_tokens: u64, total_tokens: Option<u64>) -> Self {
        let sum = input_tokens.saturating_add(output_tokens);
        let total = total_tokens.filter(|&v| v > 0 || sum == 0).unwrap_or(sum);
        Self {
            input_tokens,
            output_tokens,
            total_tokens: total,
        }
    }
}

/// Incremental event delivered while streaming a response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// One incremental reasoning/thinking delta from a reasoning-capable model.
    ThinkingDelta(String),
    /// One incremental text delta from the assistant.
    TextDelta(String),
    /// One incremental tool-call fragment emitted while streaming a tool invocation.
    ToolCallDelta {
        /// Zero-based tool-call slot index within this assistant turn.
        index: usize,
        /// Provider-assigned call identifier, when announced.
        id: Option<String>,
        /// Tool name, when announced.
        name: Option<String>,
        /// Incremental JSON arguments fragment.
        arguments_delta: String,
    },
    /// The stream finished cleanly.
    Done {
        /// Optional finish reason reported by the provider.
        finish_reason: Option<FinishReason>,
    },
}

/// Complete result of a finished streaming request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamResponse {
    /// Full concatenated assistant reply text.
    pub content: String,
    /// Full concatenated reasoning/thinking text emitted by the model, if any.
    pub thinking: String,
    /// Optional cryptographic signature for Anthropic thinking blocks (needed on tool-loop replay).
    pub thinking_signature: Option<String>,
    /// Completed tool calls requested by the model during this turn, if any.
    pub tool_calls: Vec<AiToolCall>,
    /// Token usage counts reported by the provider, if any.
    pub usage: Option<AiTokenUsage>,
    /// Finish reason reported by the provider, if any.
    pub finish_reason: Option<FinishReason>,
    /// Model identifier echoed by the provider, if any.
    pub model: Option<String>,
}

/// Parameters for one streaming chat completion turn.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    /// Optional system instructions (`None` uses [`DEFAULT_SYSTEM_PROMPT`];
    /// `Some("")` omits the system prompt).
    pub system_prompt: Option<String>,
    /// Prior conversation turns (oldest first).
    pub history: Vec<ChatMessage>,
    /// Current user prompt text.
    pub prompt: String,
    /// User-attached explicit context chips for this turn (default: empty).
    pub context: ExplicitContext,
    /// Whether terminal-text chips in [`Self::context`] are scrubbed of secrets
    /// before sending (R5). Defaults to `true`; chips marked unredacted are
    /// always sent verbatim.
    pub redact_context: bool,
    /// Optional model identifier overriding `provider.model()` for this turn.
    pub model_override: Option<String>,
    /// Optional output token cap.
    pub max_tokens: Option<u32>,
    /// Optional sampling temperature.
    pub temperature: Option<f32>,
    /// Optional reasoning effort hint for reasoning-capable models.
    pub reasoning_effort: Option<AiReasoningEffort>,
    /// Optional built-in tool specifications available in Assistant mode.
    ///
    /// Empty in Pure Chat mode — when empty, wire payloads omit `"tools"` entirely.
    pub tools: Vec<AiToolSpec>,
}

impl ChatRequest {
    /// Creates a new chat request with an empty [`ExplicitContext`] and zero tools.
    #[must_use]
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            system_prompt: None,
            history: Vec::new(),
            prompt: prompt.into(),
            context: ExplicitContext::new(),
            redact_context: true,
            model_override: None,
            max_tokens: None,
            temperature: None,
            reasoning_effort: None,
            tools: Vec::new(),
        }
    }

    /// Overrides the system prompt.
    #[must_use]
    pub fn with_system_prompt(mut self, system_prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(system_prompt.into());
        self
    }

    /// Sets prior conversation turns.
    #[must_use]
    pub fn with_history(mut self, history: Vec<ChatMessage>) -> Self {
        self.history = history;
        self
    }

    /// Sets the explicit context chips attached to this turn.
    #[must_use]
    pub fn with_context(mut self, context: ExplicitContext) -> Self {
        self.context = context;
        self
    }

    /// Sets the global pre-send redaction switch for attached context (R5).
    #[must_use]
    pub fn with_redact_context(mut self, redact: bool) -> Self {
        self.redact_context = redact;
        self
    }

    /// Overrides the model identifier for this request instead of `provider.model()`.
    #[must_use]
    pub fn with_model_override(mut self, model: impl Into<String>) -> Self {
        self.model_override = Some(model.into());
        self
    }

    /// Sets the maximum output tokens.
    #[must_use]
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Sets the sampling temperature.
    #[must_use]
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Sets the requested reasoning effort hint.
    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: AiReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Attaches built-in tool specifications for Assistant mode.
    ///
    /// Passing an empty list keeps the request in Pure Chat mode (zero `"tools"` key).
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<AiToolSpec>) -> Self {
        self.tools = tools;
        self
    }
}

/// Blocking, render-independent streaming AI client (R2, R3, R5, R6, R9).
#[derive(Clone, Debug, Default)]
pub struct AiClient {
    timeouts: AiTimeouts,
}

const fn anthropic_thinking_budget(effort: AiReasoningEffort) -> u32 {
    match effort {
        AiReasoningEffort::Low => 1_024,
        AiReasoningEffort::Medium => 4_096,
        AiReasoningEffort::High => 10_240,
    }
}

fn wire_message(role: ChatRole, content: String) -> Value {
    Value::Object(Map::from_iter([
        ("role".into(), Value::from(role.as_str())),
        ("content".into(), Value::String(content)),
    ]))
}

fn build_openai_messages(
    system_text: &str,
    history: &[ChatMessage],
    current_user: &str,
) -> Result<Vec<Value>, AiError> {
    let mut messages = Vec::with_capacity(history.len() + 2);
    if !system_text.is_empty() {
        messages.push(wire_message(ChatRole::System, system_text.to_owned()));
    }
    let system_messages = messages.len();
    for msg in history {
        match msg.role {
            ChatRole::System => {}
            ChatRole::User => {
                if !msg.images.is_empty() {
                    let mut parts = Vec::with_capacity(msg.images.len() + 1);
                    if !msg.content.trim().is_empty() {
                        parts.push(json!({ "type": "text", "text": msg.content }));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": img.data_url() },
                        }));
                    }
                    messages.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                } else if !msg.content.trim().is_empty() {
                    messages.push(wire_message(ChatRole::User, msg.content.clone()));
                }
            }
            ChatRole::Assistant => {
                if !msg.tool_calls.is_empty() {
                    let mut obj = Map::new();
                    obj.insert("role".to_owned(), Value::String("assistant".to_owned()));
                    let content_val = if msg.content.is_empty() {
                        Value::Null
                    } else {
                        Value::String(msg.content.clone())
                    };
                    obj.insert("content".to_owned(), content_val);
                    let calls: Vec<Value> = msg
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": tc.arguments,
                                }
                            })
                        })
                        .collect();
                    obj.insert("tool_calls".to_owned(), Value::Array(calls));
                    messages.push(Value::Object(obj));
                } else if !msg.content.trim().is_empty() {
                    messages.push(wire_message(ChatRole::Assistant, msg.content.clone()));
                }
            }
            ChatRole::Tool => {
                if let Some(call_id) = msg
                    .tool_call_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": msg.content,
                    }));
                }
            }
        }
    }
    if !current_user.is_empty() {
        messages.push(wire_message(ChatRole::User, current_user.to_owned()));
    }
    if messages.len() == system_messages {
        return Err(AiError::EmptyRequest);
    }
    Ok(messages)
}

fn build_responses_input(
    history: &[ChatMessage],
    current_user: &str,
) -> Result<Vec<Value>, AiError> {
    let mut items = Vec::with_capacity(history.len() + 1);
    for msg in history {
        match msg.role {
            ChatRole::System => {}
            ChatRole::User => {
                if !msg.images.is_empty() {
                    let mut parts = Vec::with_capacity(msg.images.len() + 1);
                    if !msg.content.trim().is_empty() {
                        parts.push(json!({ "type": "input_text", "text": msg.content }));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "type": "input_image",
                            "image_url": img.data_url(),
                        }));
                    }
                    items.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                } else if !msg.content.trim().is_empty() {
                    items.push(wire_message(ChatRole::User, msg.content.clone()));
                }
            }
            ChatRole::Assistant => {
                if !msg.content.trim().is_empty() {
                    items.push(wire_message(ChatRole::Assistant, msg.content.clone()));
                }
                for tc in &msg.tool_calls {
                    items.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }));
                }
            }
            ChatRole::Tool => {
                if let Some(call_id) = msg
                    .tool_call_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    items.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": msg.content,
                    }));
                }
            }
        }
    }
    if !current_user.is_empty() {
        items.push(wire_message(ChatRole::User, current_user.to_owned()));
    }
    if items.is_empty() {
        return Err(AiError::EmptyRequest);
    }
    Ok(items)
}

fn push_anthropic_user_text(messages: &mut Vec<Value>, text: String) {
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
        && let Some(Value::Array(blocks)) = last.get_mut("content")
    {
        blocks.push(json!({ "type": "text", "text": text }));
        return;
    }
    messages.push(wire_message(ChatRole::User, text));
}

fn push_anthropic_tool_result(messages: &mut Vec<Value>, block: Value) {
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
    {
        match last.get_mut("content") {
            Some(Value::Array(blocks)) => {
                blocks.push(block);
                return;
            }
            Some(Value::String(existing)) => {
                let text = std::mem::take(existing);
                let mut blocks = Vec::with_capacity(2);
                if !text.trim().is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                blocks.push(block);
                if let Some(obj) = last.as_object_mut() {
                    obj.insert("content".to_owned(), Value::Array(blocks));
                }
                return;
            }
            _ => {}
        }
    }
    messages.push(json!({
        "role": "user",
        "content": [block],
    }));
}

fn push_anthropic_user_blocks(messages: &mut Vec<Value>, new_blocks: Vec<Value>) {
    if new_blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
    {
        match last.get_mut("content") {
            Some(Value::Array(blocks)) => {
                blocks.extend(new_blocks);
                return;
            }
            Some(Value::String(existing)) => {
                let text = std::mem::take(existing);
                let mut blocks = Vec::with_capacity(new_blocks.len() + 1);
                if !text.trim().is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                blocks.extend(new_blocks);
                if let Some(obj) = last.as_object_mut() {
                    obj.insert("content".to_owned(), Value::Array(blocks));
                }
                return;
            }
            _ => {}
        }
    }
    messages.push(json!({
        "role": "user",
        "content": new_blocks,
    }));
}

fn build_anthropic_messages(
    history: &[ChatMessage],
    current_user: &str,
) -> Result<Vec<Value>, AiError> {
    let mut messages = Vec::with_capacity(history.len() + 1);
    for msg in history {
        match msg.role {
            ChatRole::System => {}
            ChatRole::User => {
                if !msg.images.is_empty() {
                    let mut blocks = Vec::with_capacity(msg.images.len() + 1);
                    for img in &msg.images {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": img.media_type,
                                "data": img.base64_data,
                            }
                        }));
                    }
                    if !msg.content.trim().is_empty() {
                        blocks.push(json!({ "type": "text", "text": msg.content }));
                    }
                    push_anthropic_user_blocks(&mut messages, blocks);
                } else if !msg.content.trim().is_empty() {
                    push_anthropic_user_text(&mut messages, msg.content.clone());
                }
            }
            ChatRole::Assistant => {
                if !msg.tool_calls.is_empty() {
                    let mut blocks = Vec::with_capacity(msg.tool_calls.len() + 2);
                    if let (Some(thinking), Some(signature)) = (
                        msg.thinking.as_deref().filter(|s| !s.is_empty()),
                        msg.thinking_signature.as_deref().filter(|s| !s.is_empty()),
                    ) {
                        blocks.push(json!({
                            "type": "thinking",
                            "thinking": thinking,
                            "signature": signature,
                        }));
                    }
                    if !msg.content.trim().is_empty() {
                        blocks.push(json!({ "type": "text", "text": msg.content }));
                    }
                    for tc in &msg.tool_calls {
                        let input = match tc.parsed_arguments() {
                            Ok(Value::Object(map)) => Value::Object(map),
                            _ => Value::Object(Map::new()),
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": input,
                        }));
                    }
                    messages.push(json!({
                        "role": "assistant",
                        "content": blocks,
                    }));
                } else if !msg.content.trim().is_empty() {
                    messages.push(wire_message(ChatRole::Assistant, msg.content.clone()));
                }
            }
            ChatRole::Tool => {
                if let Some(call_id) = msg
                    .tool_call_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let mut block = Map::new();
                    block.insert("type".to_owned(), Value::String("tool_result".to_owned()));
                    block.insert("tool_use_id".to_owned(), Value::String(call_id.to_owned()));
                    block.insert("content".to_owned(), Value::String(msg.content.clone()));
                    if msg.is_error {
                        block.insert("is_error".to_owned(), Value::Bool(true));
                    }
                    push_anthropic_tool_result(&mut messages, Value::Object(block));
                }
            }
        }
    }
    if !current_user.is_empty() {
        push_anthropic_user_text(&mut messages, current_user.to_owned());
    }
    if messages.is_empty() {
        return Err(AiError::EmptyRequest);
    }
    Ok(messages)
}

impl AiClient {
    /// Creates a client with default timeouts.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a client with custom timeouts.
    #[must_use]
    pub const fn with_timeouts(timeouts: AiTimeouts) -> Self {
        Self { timeouts }
    }

    /// Builds and validates the protocol-specific JSON request payload without
    /// opening a network connection.
    ///
    /// When `request.tools` is empty (Pure Chat mode), the serialized JSON
    /// payload omits `"tools"` completely and never emits `"mcp_servers"` (R11).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InsecureHttpNotConfirmed`] when the provider targets a
    /// non-loopback `http://` URL without confirmation, [`AiError::InvalidConfig`]
    /// on invalid provider or model fields, or [`AiError::EmptyRequest`] when no
    /// user, assistant, or tool messages are present.
    pub fn build_payload(
        provider: &AiProviderConfig,
        request: &ChatRequest,
    ) -> Result<Value, AiError> {
        // Validate provider URL + insecure HTTP guard before building payload.
        let _ = resolve_endpoint_url(provider)?;

        let effective_model = match request.model_override.as_deref() {
            Some(override_model) => {
                let trimmed = override_model.trim();
                if trimmed.is_empty() {
                    provider.model()
                } else {
                    check_ai_model(trimmed).map_err(|problem| AiError::InvalidConfig {
                        reason: problem.to_string(),
                    })?;
                    trimmed
                }
            }
            None => provider.model(),
        };

        let system_text = match request.system_prompt.as_deref() {
            Some(custom) => custom.trim(),
            None => DEFAULT_SYSTEM_PROMPT,
        };
        let current_user =
            assemble_user_prompt(&request.prompt, &request.context, request.redact_context);

        match provider.protocol() {
            AiProtocol::OpenAiCompatible => {
                let messages = build_openai_messages(system_text, &request.history, &current_user)?;
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(effective_model.to_owned()),
                );
                body.insert("stream".to_owned(), Value::Bool(true));
                body.insert(
                    "stream_options".to_owned(),
                    json!({ "include_usage": true }),
                );
                body.insert("messages".to_owned(), Value::Array(messages));
                if let Some(max_tokens) = request.max_tokens {
                    body.insert("max_tokens".to_owned(), json!(max_tokens));
                }
                if let Some(temperature) = request.temperature {
                    body.insert("temperature".to_owned(), json!(temperature));
                }
                if let Some(effort) = request.reasoning_effort {
                    body.insert(
                        "reasoning_effort".to_owned(),
                        Value::String(effort.as_str().to_owned()),
                    );
                }
                if !request.tools.is_empty() {
                    let tools: Vec<Value> = request
                        .tools
                        .iter()
                        .map(|tool| {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": tool.name,
                                    "description": tool.description,
                                    "parameters": tool.input_schema,
                                }
                            })
                        })
                        .collect();
                    body.insert("tools".to_owned(), Value::Array(tools));
                }
                Ok(Value::Object(body))
            }
            AiProtocol::OpenAiResponses => {
                let input = build_responses_input(&request.history, &current_user)?;
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(effective_model.to_owned()),
                );
                body.insert("stream".to_owned(), Value::Bool(true));
                body.insert("input".to_owned(), Value::Array(input));
                if !system_text.is_empty() {
                    body.insert(
                        "instructions".to_owned(),
                        Value::String(system_text.to_owned()),
                    );
                }
                if let Some(max_tokens) = request.max_tokens {
                    body.insert("max_output_tokens".to_owned(), json!(max_tokens));
                }
                if let Some(temperature) = request.temperature {
                    body.insert("temperature".to_owned(), json!(temperature));
                }
                if let Some(effort) = request.reasoning_effort {
                    body.insert("reasoning".to_owned(), json!({ "effort": effort.as_str() }));
                }
                if !request.tools.is_empty() {
                    let tools: Vec<Value> = request
                        .tools
                        .iter()
                        .map(|tool| {
                            json!({
                                "type": "function",
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema,
                            })
                        })
                        .collect();
                    body.insert("tools".to_owned(), Value::Array(tools));
                }
                Ok(Value::Object(body))
            }
            AiProtocol::Anthropic => {
                let messages = build_anthropic_messages(&request.history, &current_user)?;
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(effective_model.to_owned()),
                );
                let base_max_tokens = request.max_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS);
                if let Some(effort) = request.reasoning_effort {
                    let budget_tokens = anthropic_thinking_budget(effort);
                    let effective_max = base_max_tokens.max(budget_tokens.saturating_add(1_024));
                    body.insert("max_tokens".to_owned(), json!(effective_max));
                    body.insert(
                        "thinking".to_owned(),
                        json!({
                            "type": "enabled",
                            "budget_tokens": budget_tokens,
                        }),
                    );
                } else {
                    body.insert("max_tokens".to_owned(), json!(base_max_tokens));
                    if let Some(temperature) = request.temperature {
                        body.insert("temperature".to_owned(), json!(temperature));
                    }
                }
                body.insert("stream".to_owned(), Value::Bool(true));
                if !system_text.is_empty() {
                    body.insert("system".to_owned(), Value::String(system_text.to_owned()));
                }
                body.insert("messages".to_owned(), Value::Array(messages));
                if !request.tools.is_empty() {
                    let last_idx = request.tools.len() - 1;
                    let tools: Vec<Value> = request
                        .tools
                        .iter()
                        .enumerate()
                        .map(|(idx, tool)| {
                            let mut entry = json!({
                                "name": tool.name,
                                "description": tool.description,
                                "input_schema": tool.input_schema,
                            });
                            if idx == last_idx
                                && let Some(obj) = entry.as_object_mut()
                            {
                                obj.insert(
                                    "cache_control".to_owned(),
                                    json!({ "type": "ephemeral" }),
                                );
                            }
                            entry
                        })
                        .collect();
                    body.insert("tools".to_owned(), Value::Array(tools));
                }
                Ok(Value::Object(body))
            }
        }
    }

    /// Sends a streaming chat request and invokes `on_event` for each text delta
    /// and final completion.
    ///
    /// Setting `cancel` to `true` from another thread aborts the active socket
    /// and returns [`AiError::Cancelled`] promptly.
    ///
    /// # Errors
    ///
    /// Returns a secret-safe [`AiError`] on validation failure, unconfirmed
    /// non-loopback `http://`, cancellation, authentication/rate-limit/provider
    /// error, timeout, network error, or malformed response.
    pub fn stream_chat<F>(
        &self,
        provider: &AiProviderConfig,
        api_key: Option<&SecretString>,
        request: &ChatRequest,
        cancel: Arc<AtomicBool>,
        on_event: F,
    ) -> Result<StreamResponse, AiError>
    where
        F: FnMut(StreamEvent),
    {
        if cancel.load(Ordering::Acquire) {
            return Err(AiError::Cancelled);
        }

        let url = resolve_endpoint_url(provider).map_err(|err| scrub_error(err, api_key))?;
        let payload =
            Self::build_payload(provider, request).map_err(|err| scrub_error(err, api_key))?;
        let body_bytes = serde_json::to_vec(&payload).map_err(|error| AiError::InvalidConfig {
            reason: redact_secret(
                &format!("could not serialize request body: {error}"),
                api_key,
            ),
        })?;

        drop(payload);
        let agent = agent_for(&url, self.timeouts, Arc::clone(&cancel))
            .map_err(|err| scrub_error(err, api_key))?;
        let _cancel_guard = CancelGuard::start(agent.clone(), Arc::clone(&cancel));

        send_and_read_response(
            &agent,
            provider.protocol(),
            &url,
            body_bytes,
            api_key,
            &cancel,
            ResponseMode::Chat,
            on_event,
        )
        .map_err(|err| {
            if cancel.load(Ordering::Acquire) {
                AiError::Cancelled
            } else {
                scrub_error(err, api_key)
            }
        })
    }

    /// Probes endpoint reachability, authentication, and model configuration
    /// using a minimal request (`"ping"`, `max_tokens: 1` or
    /// `max_output_tokens: 16`) with connect/header/read timeouts capped at
    /// [`DEFAULT_TEST_CONNECTION_TIMEOUT`] (10s).
    ///
    /// Honors the non-loopback plaintext `http://` guard and real-time
    /// `cancel` flag, returning the elapsed round-trip duration in milliseconds
    /// or a secret-redacted [`AiError`].
    ///
    /// # Errors
    ///
    /// Returns a secret-safe [`AiError`] on validation failure, unconfirmed
    /// non-loopback `http://`, cancellation, authentication/rate-limit/provider
    /// error, timeout, network error, or malformed response.
    pub fn test_connection(
        &self,
        provider: &AiProviderConfig,
        api_key: Option<&SecretString>,
        cancel: &AtomicBool,
    ) -> Result<u64, AiError> {
        if cancel.load(Ordering::Acquire) {
            return Err(AiError::Cancelled);
        }

        let url = resolve_endpoint_url(provider).map_err(|err| scrub_error(err, api_key))?;
        let max_tokens = match provider.protocol() {
            AiProtocol::OpenAiResponses => TEST_CONNECTION_RESPONSES_MAX_OUTPUT_TOKENS,
            AiProtocol::OpenAiCompatible | AiProtocol::Anthropic => TEST_CONNECTION_MAX_TOKENS,
        };
        let request = ChatRequest::new(TEST_CONNECTION_PROMPT)
            .with_system_prompt("")
            .with_max_tokens(max_tokens);
        let payload =
            Self::build_payload(provider, &request).map_err(|err| scrub_error(err, api_key))?;
        let body_bytes = serde_json::to_vec(&payload).map_err(|error| AiError::InvalidConfig {
            reason: redact_secret(
                &format!("could not serialize request body: {error}"),
                api_key,
            ),
        })?;

        drop(payload);
        let probe_timeouts = AiTimeouts {
            connect: self.timeouts.connect.min(DEFAULT_TEST_CONNECTION_TIMEOUT),
            response_headers: self
                .timeouts
                .response_headers
                .min(DEFAULT_TEST_CONNECTION_TIMEOUT),
            idle_read: self.timeouts.idle_read.min(DEFAULT_TEST_CONNECTION_TIMEOUT),
        };

        let internal_cancel = Arc::new(AtomicBool::new(cancel.load(Ordering::Acquire)));
        let agent = agent_for(&url, probe_timeouts, Arc::clone(&internal_cancel))
            .map_err(|err| scrub_error(err, api_key))?;

        let started = Instant::now();
        let done = (Mutex::new(false), Condvar::new());
        let result = std::thread::scope(|scope| {
            let agent_cancel = agent.clone();
            let internal_cancel_bg = Arc::clone(&internal_cancel);
            let done_ref = &done;
            scope.spawn(move || {
                let (lock, cvar) = done_ref;
                let mut finished = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*finished {
                    if cancel.load(Ordering::Acquire) {
                        internal_cancel_bg.store(true, Ordering::Release);
                        drop(finished);
                        agent_cancel.shutdown();
                        return;
                    }
                    let (next, _) = cvar
                        .wait_timeout(finished, CANCEL_POLL_INTERVAL)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    finished = next;
                }
            });
            let _finish_guard = ScopeNotifyGuard(&done);

            send_and_read_response(
                &agent,
                provider.protocol(),
                &url,
                body_bytes,
                api_key,
                cancel,
                ResponseMode::ConnectionProbe,
                |_| {},
            )
        });

        match result {
            Ok(_) => {
                if cancel.load(Ordering::Acquire) {
                    return Err(AiError::Cancelled);
                }
                Ok(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
            }
            Err(err) => {
                if cancel.load(Ordering::Acquire) {
                    Err(AiError::Cancelled)
                } else {
                    Err(scrub_error(err, api_key))
                }
            }
        }
    }

    /// Queries the provider's models listing endpoint (`GET .../models`) and
    /// returns sorted, deduplicated model identifiers.
    ///
    /// Honors the non-loopback plaintext `http://` guard, 10s probe timeout cap,
    /// and real-time `cancel` flag.
    ///
    /// # Errors
    ///
    /// Returns a secret-safe [`AiError`] on validation failure, unconfirmed
    /// non-loopback `http://`, cancellation, authentication/rate-limit/provider
    /// error, timeout, network error, or malformed response.
    pub fn list_models(
        &self,
        protocol: AiProtocol,
        base_url: &str,
        allow_insecure_http: bool,
        api_key: Option<&SecretString>,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>, AiError> {
        if cancel.load(Ordering::Acquire) {
            return Err(AiError::Cancelled);
        }
        let url = resolve_models_url(protocol, base_url, allow_insecure_http)
            .map_err(|err| scrub_error(err, api_key))?;
        let probe_timeouts = AiTimeouts {
            connect: self.timeouts.connect.min(DEFAULT_TEST_CONNECTION_TIMEOUT),
            response_headers: self
                .timeouts
                .response_headers
                .min(DEFAULT_TEST_CONNECTION_TIMEOUT),
            idle_read: self.timeouts.idle_read.min(DEFAULT_TEST_CONNECTION_TIMEOUT),
        };
        let internal_cancel = Arc::new(AtomicBool::new(cancel.load(Ordering::Acquire)));
        let agent = agent_for(&url, probe_timeouts, Arc::clone(&internal_cancel))
            .map_err(|err| scrub_error(err, api_key))?;

        let done = (Mutex::new(false), Condvar::new());
        let result = std::thread::scope(|scope| {
            let agent_cancel = agent.clone();
            let internal_cancel_bg = Arc::clone(&internal_cancel);
            let done_ref = &done;
            scope.spawn(move || {
                let (lock, cvar) = done_ref;
                let mut finished = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*finished {
                    if cancel.load(Ordering::Acquire) {
                        internal_cancel_bg.store(true, Ordering::Release);
                        drop(finished);
                        agent_cancel.shutdown();
                        return;
                    }
                    let (next, _) = cvar
                        .wait_timeout(finished, CANCEL_POLL_INTERVAL)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    finished = next;
                }
            });
            let _finish_guard = ScopeNotifyGuard(&done);

            let mut req = agent.get(&url).header("Accept", "application/json");
            let non_empty_key = api_key
                .map(|secret| secret.expose().trim())
                .filter(|value| !value.is_empty());
            match protocol {
                AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses => {
                    if let Some(key) = non_empty_key {
                        req = req.header("Authorization", &format!("Bearer {key}"));
                    }
                }
                AiProtocol::Anthropic => {
                    req = req.header("anthropic-version", ANTHROPIC_API_VERSION);
                    if let Some(key) = non_empty_key {
                        req = req.header("x-api-key", key);
                    }
                }
            }
            let mut response = req.call().map_err(|error| {
                if cancel.load(Ordering::Acquire) {
                    AiError::Cancelled
                } else {
                    classify_transport_error(error, api_key)
                }
            })?;
            if cancel.load(Ordering::Acquire) {
                return Err(AiError::Cancelled);
            }
            let status = response.status().as_u16();
            let retry_after_secs = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|raw| raw.trim().parse::<u64>().ok());
            if !(200..300).contains(&status) {
                return Err(read_http_error(
                    status,
                    retry_after_secs,
                    response,
                    api_key,
                    cancel,
                ));
            }
            let bytes = response
                .body_mut()
                .with_config()
                .limit(MAX_JSON_BODY_BYTES)
                .read_to_vec()
                .map_err(|error| {
                    if cancel.load(Ordering::Acquire) {
                        AiError::Cancelled
                    } else {
                        classify_transport_error(error, api_key)
                    }
                })?;
            if cancel.load(Ordering::Acquire) {
                return Err(AiError::Cancelled);
            }
            let value: Value =
                serde_json::from_slice(&bytes).map_err(|error| AiError::InvalidResponse {
                    reason: redact_secret(&format!("invalid models JSON: {error}"), api_key),
                })?;
            if let Some(error_obj) = value.get("error").filter(|v| !v.is_null()) {
                return Err(classify_inline_error(error_obj, api_key));
            }
            parse_model_ids(&value).ok_or_else(|| AiError::InvalidResponse {
                reason: "models response did not contain a data or models list".to_owned(),
            })
        });

        match result {
            Ok(models) => {
                if cancel.load(Ordering::Acquire) {
                    Err(AiError::Cancelled)
                } else {
                    Ok(models)
                }
            }
            Err(err) => {
                if cancel.load(Ordering::Acquire) {
                    Err(AiError::Cancelled)
                } else {
                    Err(scrub_error(err, api_key))
                }
            }
        }
    }
}

fn parse_model_ids(value: &Value) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    if let Some(items) = value.get("data").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ids.push(id.to_owned());
            }
        }
    } else {
        let items = value.get("models").and_then(Value::as_array)?;
        for item in items {
            if let Some(id) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ids.push(id.to_owned());
            }
        }
    }
    ids.sort();
    ids.dedup();
    Some(ids)
}

#[derive(Default)]
struct ToolCallSlot {
    id: String,
    name: String,
    arguments: String,
    item_id: Option<String>,
    provider_index: Option<usize>,
}

#[derive(Default)]
struct StreamState {
    full_content: String,
    full_thinking: String,
    thinking_signature: String,
    tool_calls: Vec<ToolCallSlot>,
    usage: Option<AiTokenUsage>,
    finish_reason: Option<FinishReason>,
    model: Option<String>,
    seen_protocol_event: bool,
    responses_completed: bool,
}

struct FinalizedStream {
    content: String,
    thinking: String,
    thinking_signature: Option<String>,
    tool_calls: Vec<AiToolCall>,
    usage: Option<AiTokenUsage>,
    finish_reason: Option<FinishReason>,
    model: Option<String>,
}

impl StreamState {
    fn slot_by_provider_index(&mut self, provider_index: usize) -> usize {
        if let Some(pos) = self
            .tool_calls
            .iter()
            .position(|slot| slot.provider_index == Some(provider_index))
        {
            return pos;
        }
        let pos = self.tool_calls.len();
        self.tool_calls.push(ToolCallSlot {
            provider_index: Some(provider_index),
            ..ToolCallSlot::default()
        });
        pos
    }

    fn slot_for_responses_item(
        &mut self,
        item_id: Option<&str>,
        output_index: Option<usize>,
    ) -> usize {
        if let Some(id) = item_id.filter(|s| !s.is_empty())
            && let Some(pos) = self
                .tool_calls
                .iter()
                .position(|slot| slot.item_id.as_deref() == Some(id))
        {
            return pos;
        }
        if let Some(out_idx) = output_index
            && let Some(pos) = self
                .tool_calls
                .iter()
                .position(|slot| slot.provider_index == Some(out_idx))
        {
            if let Some(id) = item_id.filter(|s| !s.is_empty())
                && self.tool_calls[pos].item_id.is_none()
            {
                self.tool_calls[pos].item_id = Some(id.to_owned());
            }
            return pos;
        }
        let pos = self.tool_calls.len();
        self.tool_calls.push(ToolCallSlot {
            item_id: item_id.filter(|s| !s.is_empty()).map(str::to_owned),
            provider_index: output_index,
            ..ToolCallSlot::default()
        });
        pos
    }

    fn finalize_tool_calls(self) -> FinalizedStream {
        let mut finalized = Vec::with_capacity(self.tool_calls.len());
        for (idx, slot) in self.tool_calls.into_iter().enumerate() {
            let name = slot.name.trim().to_owned();
            if name.is_empty() {
                continue;
            }
            let id = if slot.id.trim().is_empty() {
                format!("call_{idx}")
            } else {
                slot.id
            };
            let arguments = if slot.arguments.trim().is_empty() {
                "{}".to_owned()
            } else {
                slot.arguments
            };
            finalized.push(AiToolCall {
                id,
                name,
                arguments,
            });
        }
        let finish_reason = match self.finish_reason {
            None if !finalized.is_empty() => Some(FinishReason::ToolCalls),
            other => other,
        };
        let thinking_signature =
            (!self.thinking_signature.is_empty()).then_some(self.thinking_signature);
        FinalizedStream {
            content: self.full_content,
            thinking: self.full_thinking,
            thinking_signature,
            tool_calls: finalized,
            usage: self.usage,
            finish_reason,
            model: self.model,
        }
    }
}

fn parse_usage_object(value: &Value) -> Option<AiTokenUsage> {
    let obj = value.as_object()?;
    let input = obj
        .get("prompt_tokens")
        .or_else(|| obj.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = obj
        .get("completion_tokens")
        .or_else(|| obj.get("output_tokens"))
        .and_then(Value::as_u64);
    let total = obj.get("total_tokens").and_then(Value::as_u64);
    if input.is_none() && output.is_none() && total.is_none() {
        return None;
    }
    Some(AiTokenUsage::new(
        input.unwrap_or(0),
        output.unwrap_or(0),
        total,
    ))
}

fn merge_anthropic_usage(current: &mut Option<AiTokenUsage>, value: &Value) {
    let Some(obj) = value.as_object() else {
        return;
    };
    let input_opt = obj.get("input_tokens").and_then(Value::as_u64);
    let output_opt = obj.get("output_tokens").and_then(Value::as_u64);
    if input_opt.is_none() && output_opt.is_none() {
        return;
    }
    let input = input_opt.unwrap_or_else(|| current.map_or(0, |u| u.input_tokens));
    let output = output_opt.unwrap_or_else(|| current.map_or(0, |u| u.output_tokens));
    *current = Some(AiTokenUsage::new(input, output, None));
}

fn json_arguments_to_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(other) if !other.is_null() => {
            serde_json::to_string(other).unwrap_or_else(|_| "{}".to_owned())
        }
        _ => "{}".to_owned(),
    }
}

fn append_reasoning_line(target: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if !target.is_empty() && !target.ends_with('\n') && !piece.starts_with('\n') {
        target.push('\n');
    }
    target.push_str(piece);
}

#[allow(clippy::too_many_arguments)]
fn send_and_read_response<F>(
    agent: &ureq::Agent,
    protocol: AiProtocol,
    url: &str,
    body_bytes: Vec<u8>,
    api_key: Option<&SecretString>,
    cancel: &AtomicBool,
    mode: ResponseMode,
    mut on_event: F,
) -> Result<StreamResponse, AiError>
where
    F: FnMut(StreamEvent),
{
    if cancel.load(Ordering::Acquire) {
        return Err(AiError::Cancelled);
    }

    let mut req = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream");

    let non_empty_key = api_key
        .map(|secret| secret.expose().trim())
        .filter(|value| !value.is_empty());

    match protocol {
        AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses => {
            if let Some(key) = non_empty_key {
                req = req.header("Authorization", &format!("Bearer {key}"));
            }
        }
        AiProtocol::Anthropic => {
            req = req.header("anthropic-version", ANTHROPIC_API_VERSION);
            if let Some(key) = non_empty_key {
                req = req.header("x-api-key", key);
            }
        }
    }

    let response = match req.send(body_bytes.as_slice()) {
        Ok(response) => response,
        Err(error) => {
            if cancel.load(Ordering::Acquire) {
                return Err(AiError::Cancelled);
            }
            return Err(classify_transport_error(error, api_key));
        }
    };

    drop(body_bytes);

    if cancel.load(Ordering::Acquire) {
        return Err(AiError::Cancelled);
    }

    let status = response.status().as_u16();
    let retry_after_secs = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok());

    if !(200..300).contains(&status) {
        return Err(read_http_error(
            status,
            retry_after_secs,
            response,
            api_key,
            cancel,
        ));
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if media_type == "application/json" {
        return parse_non_streaming_json(protocol, response, api_key, cancel, mode, &mut on_event);
    }
    if !media_type.is_empty() && media_type != "text/event-stream" {
        return Err(AiError::InvalidResponse {
            reason: redact_secret(
                &format!("unexpected response content-type \"{media_type}\""),
                api_key,
            ),
        });
    }

    let reader = BufReader::new(response.into_body().into_reader());
    let mut sse = SseReader::new(reader);
    let mut state = StreamState::default();

    while let Some(event) = sse
        .next_event(cancel)
        .map_err(|err| scrub_error(err, api_key))?
    {
        if cancel.load(Ordering::Acquire) {
            return Err(AiError::Cancelled);
        }
        let data = event.data.trim();
        if data.is_empty() {
            continue;
        }

        let done = match protocol {
            AiProtocol::OpenAiCompatible => {
                handle_openai_event(data, api_key, &mut state, &mut on_event)?
            }
            AiProtocol::OpenAiResponses => handle_responses_event(
                event.event.as_deref(),
                data,
                api_key,
                mode,
                &mut state,
                &mut on_event,
            )?,
            AiProtocol::Anthropic => handle_anthropic_event(
                event.event.as_deref(),
                data,
                api_key,
                &mut state,
                &mut on_event,
            )?,
        };

        if done {
            break;
        }
    }

    if cancel.load(Ordering::Acquire) {
        return Err(AiError::Cancelled);
    }

    let seen_protocol_event = state.seen_protocol_event;
    let responses_completed = state.responses_completed;
    let FinalizedStream {
        content,
        thinking,
        thinking_signature,
        tool_calls,
        usage,
        finish_reason,
        model,
    } = state.finalize_tool_calls();

    if protocol == AiProtocol::OpenAiResponses {
        if !responses_completed {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses SSE stream ended before response.completed".to_owned(),
            });
        }
        if mode == ResponseMode::Chat && content.trim().is_empty() && tool_calls.is_empty() {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses completed without any output text or tool calls"
                    .to_owned(),
            });
        }
    }

    if !seen_protocol_event {
        return Err(AiError::InvalidResponse {
            reason: "SSE stream ended without any valid provider events".to_owned(),
        });
    }

    on_event(StreamEvent::Done {
        finish_reason: finish_reason.clone(),
    });

    Ok(StreamResponse {
        content,
        thinking,
        thinking_signature,
        tool_calls,
        usage,
        finish_reason,
        model,
    })
}

fn handle_openai_event<F>(
    data: &str,
    api_key: Option<&SecretString>,
    state: &mut StreamState,
    on_event: &mut F,
) -> Result<bool, AiError>
where
    F: FnMut(StreamEvent),
{
    if data == "[DONE]" {
        state.seen_protocol_event = true;
        return Ok(true);
    }

    let value: Value = serde_json::from_str(data).map_err(|error| AiError::InvalidResponse {
        reason: redact_secret(&format!("invalid OpenAI SSE JSON: {error}"), api_key),
    })?;

    if let Some(error_obj) = value.get("error").filter(|v| !v.is_null()) {
        return Err(classify_inline_error(error_obj, api_key));
    }

    if state.model.is_none()
        && let Some(m) = value.get("model").and_then(Value::as_str)
    {
        state.model = Some(m.to_owned());
    }

    if let Some(usage) = value.get("usage").and_then(parse_usage_object) {
        state.usage = Some(usage);
        state.seen_protocol_event = true;
    }

    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        state.seen_protocol_event = true;
        if let Some(choice) = choices.first() {
            if let Some(delta) = choice.get("delta") {
                if let Some(thinking_text) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    && !thinking_text.is_empty()
                {
                    state.full_thinking.push_str(thinking_text);
                    on_event(StreamEvent::ThinkingDelta(thinking_text.to_owned()));
                }
                if let Some(delta_text) = delta.get("content").and_then(Value::as_str)
                    && !delta_text.is_empty()
                {
                    state.full_content.push_str(delta_text);
                    on_event(StreamEvent::TextDelta(delta_text.to_owned()));
                }
                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let provider_idx = call
                            .get("index")
                            .and_then(Value::as_u64)
                            .and_then(|v| usize::try_from(v).ok())
                            .unwrap_or(0);
                        let slot_idx = state.slot_by_provider_index(provider_idx);
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let function = call.get("function");
                        let name = function
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let args_delta = function
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str)
                            .unwrap_or("");

                        let slot = &mut state.tool_calls[slot_idx];
                        if let Some(id_val) = id {
                            slot.id = id_val.to_owned();
                        }
                        if let Some(name_val) = name
                            && slot.name != name_val
                        {
                            slot.name.push_str(name_val);
                        }
                        if !args_delta.is_empty() {
                            slot.arguments.push_str(args_delta);
                        }
                        if id.is_some() || name.is_some() || !args_delta.is_empty() {
                            on_event(StreamEvent::ToolCallDelta {
                                index: slot_idx,
                                id: id.map(str::to_owned),
                                name: name.map(str::to_owned),
                                arguments_delta: args_delta.to_owned(),
                            });
                        }
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                state.finish_reason = Some(FinishReason::parse(reason));
            }
        }
    }

    Ok(false)
}

fn responses_incomplete_finish_reason(reason: &str) -> Option<FinishReason> {
    match reason.trim() {
        "max_output_tokens" => Some(FinishReason::Length),
        "content_filter" => Some(FinishReason::ContentFilter),
        _ => None,
    }
}

fn handle_responses_event<F>(
    event_name: Option<&str>,
    data: &str,
    api_key: Option<&SecretString>,
    mode: ResponseMode,
    state: &mut StreamState,
    on_event: &mut F,
) -> Result<bool, AiError>
where
    F: FnMut(StreamEvent),
{
    let value: Value = serde_json::from_str(data).map_err(|error| AiError::InvalidResponse {
        reason: redact_secret(
            &format!("invalid OpenAI Responses SSE JSON: {error}"),
            api_key,
        ),
    })?;
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .or(event_name)
        .unwrap_or("");

    match kind {
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            state.seen_protocol_event = true;
            if let Some(delta) = value.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                state.full_thinking.push_str(delta);
                on_event(StreamEvent::ThinkingDelta(delta.to_owned()));
            }
        }
        "response.output_text.delta" => {
            state.seen_protocol_event = true;
            let delta = value.get("delta").and_then(Value::as_str).ok_or_else(|| {
                AiError::InvalidResponse {
                    reason: "OpenAI Responses text delta did not contain a string delta".to_owned(),
                }
            })?;
            if !delta.is_empty() {
                state.full_content.push_str(delta);
                on_event(StreamEvent::TextDelta(delta.to_owned()));
            }
        }
        "response.output_item.added" | "response.output_item.done" => {
            state.seen_protocol_event = true;
            let output_index = value
                .get("output_index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if let Some(item) = value.get("item")
                && item.get("type").and_then(Value::as_str) == Some("function_call")
            {
                let item_id = item.get("id").and_then(Value::as_str);
                let call_id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or("");

                let slot_idx = state.slot_for_responses_item(item_id, output_index);
                let slot = &mut state.tool_calls[slot_idx];
                let announced_id = if let Some(cid) = call_id
                    && slot.id != cid
                {
                    slot.id = cid.to_owned();
                    Some(cid.to_owned())
                } else {
                    None
                };
                let announced_name = if let Some(n) = name
                    && slot.name != n
                {
                    slot.name = n.to_owned();
                    Some(n.to_owned())
                } else {
                    None
                };
                let args_delta = if slot.arguments.is_empty() && !arguments.is_empty() {
                    slot.arguments = arguments.to_owned();
                    arguments.to_owned()
                } else {
                    String::new()
                };
                if announced_id.is_some() || announced_name.is_some() || !args_delta.is_empty() {
                    on_event(StreamEvent::ToolCallDelta {
                        index: slot_idx,
                        id: announced_id,
                        name: announced_name,
                        arguments_delta: args_delta,
                    });
                }
            }
        }
        "response.function_call_arguments.delta" => {
            state.seen_protocol_event = true;
            let item_id = value.get("item_id").and_then(Value::as_str);
            let output_index = value
                .get("output_index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if let Some(delta) = value.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let slot_idx = state.slot_for_responses_item(item_id, output_index);
                state.tool_calls[slot_idx].arguments.push_str(delta);
                on_event(StreamEvent::ToolCallDelta {
                    index: slot_idx,
                    id: None,
                    name: None,
                    arguments_delta: delta.to_owned(),
                });
            }
        }
        "response.function_call_arguments.done" => {
            state.seen_protocol_event = true;
            let item_id = value.get("item_id").and_then(Value::as_str);
            let output_index = value
                .get("output_index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let arguments = value.get("arguments").and_then(Value::as_str).unwrap_or("");
            if item_id.is_some() || output_index.is_some() || !arguments.is_empty() {
                let slot_idx = state.slot_for_responses_item(item_id, output_index);
                let slot = &mut state.tool_calls[slot_idx];
                let announced_name = if let Some(n) = name
                    && slot.name.is_empty()
                {
                    slot.name = n.to_owned();
                    Some(n.to_owned())
                } else {
                    None
                };
                let args_delta = if slot.arguments.is_empty() && !arguments.is_empty() {
                    slot.arguments = arguments.to_owned();
                    arguments.to_owned()
                } else {
                    String::new()
                };
                if announced_name.is_some() || !args_delta.is_empty() {
                    on_event(StreamEvent::ToolCallDelta {
                        index: slot_idx,
                        id: None,
                        name: announced_name,
                        arguments_delta: args_delta,
                    });
                }
            }
        }
        "response.completed" => {
            state.seen_protocol_event = true;
            state.responses_completed = true;
            let response = value.get("response").unwrap_or(&value);
            if state.model.is_none() {
                state.model = response
                    .get("model")
                    .or_else(|| value.get("model"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if let Some(usage) = response
                .get("usage")
                .or_else(|| value.get("usage"))
                .and_then(parse_usage_object)
            {
                state.usage = Some(usage);
            }
            if state.tool_calls.is_empty()
                && let Some(output) = response.get("output").and_then(Value::as_array)
            {
                for item in output {
                    if item.get("type").and_then(Value::as_str) == Some("function_call")
                        && let Some(name) = item
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let args = json_arguments_to_string(item.get("arguments"));
                        let slot_idx = state.tool_calls.len();
                        state.tool_calls.push(ToolCallSlot {
                            id: call_id.clone(),
                            name: name.to_owned(),
                            arguments: args.clone(),
                            item_id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                            provider_index: None,
                        });
                        on_event(StreamEvent::ToolCallDelta {
                            index: slot_idx,
                            id: (!call_id.is_empty()).then_some(call_id),
                            name: Some(name.to_owned()),
                            arguments_delta: args,
                        });
                    }
                }
            }
            state.finish_reason = if !state.tool_calls.is_empty() {
                Some(FinishReason::ToolCalls)
            } else {
                Some(FinishReason::Stop)
            };
            // The completed event carries the full output too. Text deltas already
            // emitted above are the sole source of text content, so it is not repeated.
            return Ok(true);
        }
        "response.incomplete" => {
            state.seen_protocol_event = true;
            let reason = responses_incomplete_reason(&value);
            if mode == ResponseMode::ConnectionProbe && reason == Some("max_output_tokens") {
                state.responses_completed = true;
                state.finish_reason = Some(FinishReason::Length);
                return Ok(true);
            }
            let has_output = !state.full_content.trim().is_empty() || !state.tool_calls.is_empty();
            if mode == ResponseMode::Chat
                && has_output
                && let Some(mapped) = reason.and_then(responses_incomplete_finish_reason)
            {
                let response = value.get("response").unwrap_or(&value);
                if state.model.is_none() {
                    state.model = response
                        .get("model")
                        .or_else(|| value.get("model"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                if let Some(usage) = response
                    .get("usage")
                    .or_else(|| value.get("usage"))
                    .and_then(parse_usage_object)
                {
                    state.usage = Some(usage);
                }
                state.responses_completed = true;
                state.finish_reason = Some(mapped);
                return Ok(true);
            }
            return Err(classify_responses_event_error(&value, kind, api_key));
        }
        "response.failed" | "error" => {
            state.seen_protocol_event = true;
            return Err(classify_responses_event_error(&value, kind, api_key));
        }
        _ => {}
    }

    Ok(false)
}

fn responses_incomplete_reason(value: &Value) -> Option<&str> {
    let response = value.get("response").unwrap_or(value);
    response
        .get("incomplete_details")
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
}

fn classify_responses_event_error(
    value: &Value,
    kind: &str,
    api_key: Option<&SecretString>,
) -> AiError {
    let response = value.get("response").unwrap_or(value);
    if let Some(error) = response
        .get("error")
        .or_else(|| value.get("error"))
        .filter(|error| !error.is_null())
    {
        return classify_inline_error(error, api_key);
    }
    let detail = response
        .get("incomplete_details")
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("provider stream error");
    AiError::Provider {
        status: 0,
        message: redact_secret(&format!("OpenAI Responses event {kind}: {detail}"), api_key),
    }
}

fn classify_responses_status(
    value: &Value,
    status: &str,
    api_key: Option<&SecretString>,
) -> AiError {
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        return classify_inline_error(error, api_key);
    }
    if matches!(status, "failed" | "incomplete") {
        let detail = value
            .get("incomplete_details")
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("provider returned an unsuccessful response");
        AiError::Provider {
            status: 0,
            message: redact_secret(
                &format!("OpenAI Responses status {status}: {detail}"),
                api_key,
            ),
        }
    } else {
        AiError::InvalidResponse {
            reason: format!("OpenAI Responses returned unexpected status {status:?}"),
        }
    }
}

fn extract_responses_reasoning_item(item: &Value, thinking: &mut String) {
    if let Some(summary) = item.get("summary") {
        match summary {
            Value::String(s) => append_reasoning_line(thinking, s),
            Value::Array(entries) => {
                for entry in entries {
                    if let Some(s) = entry.as_str() {
                        append_reasoning_line(thinking, s);
                    } else if let Some(s) = entry.get("text").and_then(Value::as_str) {
                        append_reasoning_line(thinking, s);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(content) = item.get("content").and_then(Value::as_array) {
        for entry in content {
            if let Some(s) = entry.get("text").and_then(Value::as_str) {
                append_reasoning_line(thinking, s);
            }
        }
    }
}

fn responses_json_parts(value: &Value) -> Result<(String, String, Vec<AiToolCall>), AiError> {
    let aggregate_text = match value.get("output_text") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Null) | None => None,
        Some(_) => {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses output_text was not a string".to_owned(),
            });
        }
    };

    let output = value.get("output").and_then(Value::as_array);
    if aggregate_text.is_none() && output.is_none() {
        return Err(AiError::InvalidResponse {
            reason: "OpenAI Responses did not contain output_text or an output array".to_owned(),
        });
    }

    let mut message_text = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();

    if let Some(items) = output {
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    extract_responses_reasoning_item(item, &mut thinking);
                }
                Some("function_call") => {
                    if let Some(name) = item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        let raw_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let id = if raw_id.trim().is_empty() {
                            format!("call_{}", tool_calls.len())
                        } else {
                            raw_id.to_owned()
                        };
                        let arguments = json_arguments_to_string(item.get("arguments"));
                        tool_calls.push(AiToolCall {
                            id,
                            name: name.to_owned(),
                            arguments,
                        });
                    }
                }
                Some("message") if aggregate_text.is_none() => {
                    let content =
                        item.get("content")
                            .and_then(Value::as_array)
                            .ok_or_else(|| AiError::InvalidResponse {
                                reason: "OpenAI Responses message did not contain a content array"
                                    .to_owned(),
                            })?;
                    for block in content {
                        if block.get("type").and_then(Value::as_str) == Some("output_text") {
                            let piece =
                                block.get("text").and_then(Value::as_str).ok_or_else(|| {
                                    AiError::InvalidResponse {
                                    reason:
                                        "OpenAI Responses output_text block did not contain text"
                                            .to_owned(),
                                }
                                })?;
                            message_text.push_str(piece);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let text = aggregate_text.unwrap_or(message_text);
    Ok((text, thinking, tool_calls))
}

fn handle_anthropic_event<F>(
    event_name: Option<&str>,
    data: &str,
    api_key: Option<&SecretString>,
    state: &mut StreamState,
    on_event: &mut F,
) -> Result<bool, AiError>
where
    F: FnMut(StreamEvent),
{
    let value: Value = serde_json::from_str(data).map_err(|error| AiError::InvalidResponse {
        reason: redact_secret(&format!("invalid Anthropic SSE JSON: {error}"), api_key),
    })?;

    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .or(event_name)
        .unwrap_or("");

    match kind {
        "message_start" => {
            state.seen_protocol_event = true;
            if let Some(message) = value.get("message") {
                if state.model.is_none()
                    && let Some(m) = message.get("model").and_then(Value::as_str)
                {
                    state.model = Some(m.to_owned());
                }
                if let Some(usage) = message.get("usage") {
                    merge_anthropic_usage(&mut state.usage, usage);
                }
            }
        }
        "content_block_start" => {
            state.seen_protocol_event = true;
            let block_index = value
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(state.tool_calls.len());
            if let Some(block) = value.get("content_block") {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            state.full_content.push_str(text);
                            on_event(StreamEvent::TextDelta(text.to_owned()));
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            state.full_thinking.push_str(thinking);
                            on_event(StreamEvent::ThinkingDelta(thinking.to_owned()));
                        }
                    }
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        // Anthropic sends `"input": {}` in content_block_start before streaming
                        // `input_json_delta` fragments; only seed arguments when non-empty.
                        let initial_args = match block.get("input") {
                            Some(Value::Object(map)) if !map.is_empty() => {
                                serde_json::to_string(map).unwrap_or_default()
                            }
                            _ => String::new(),
                        };
                        let slot_idx = state.slot_by_provider_index(block_index);
                        let slot = &mut state.tool_calls[slot_idx];
                        if let Some(id_val) = id {
                            slot.id = id_val.to_owned();
                        }
                        if let Some(name_val) = name {
                            slot.name = name_val.to_owned();
                        }
                        if !initial_args.is_empty() {
                            slot.arguments.push_str(&initial_args);
                        }
                        if id.is_some() || name.is_some() || !initial_args.is_empty() {
                            on_event(StreamEvent::ToolCallDelta {
                                index: slot_idx,
                                id: id.map(str::to_owned),
                                name: name.map(str::to_owned),
                                arguments_delta: initial_args,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_delta" => {
            state.seen_protocol_event = true;
            let block_index = value
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if let Some(delta) = value.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            state.full_content.push_str(text);
                            on_event(StreamEvent::TextDelta(text.to_owned()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            state.full_thinking.push_str(thinking);
                            on_event(StreamEvent::ThinkingDelta(thinking.to_owned()));
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            state.thinking_signature.push_str(sig);
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            && !partial.is_empty()
                        {
                            let slot_idx = match block_index {
                                Some(idx) => state.slot_by_provider_index(idx),
                                None if !state.tool_calls.is_empty() => state.tool_calls.len() - 1,
                                None => state.slot_by_provider_index(0),
                            };
                            state.tool_calls[slot_idx].arguments.push_str(partial);
                            on_event(StreamEvent::ToolCallDelta {
                                index: slot_idx,
                                id: None,
                                name: None,
                                arguments_delta: partial.to_owned(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            state.seen_protocol_event = true;
        }
        "message_delta" => {
            state.seen_protocol_event = true;
            if let Some(reason) = value
                .get("delta")
                .and_then(|delta| delta.get("stop_reason"))
                .and_then(Value::as_str)
            {
                state.finish_reason = Some(FinishReason::parse(reason));
            }
            if let Some(usage) = value.get("usage") {
                merge_anthropic_usage(&mut state.usage, usage);
            }
        }
        "message_stop" => {
            state.seen_protocol_event = true;
            return Ok(true);
        }
        "error" => {
            let error_obj = value
                .get("error")
                .filter(|v| !v.is_null())
                .unwrap_or(&value);
            return Err(classify_inline_error(error_obj, api_key));
        }
        // ping and any future informational events do not by themselves prove
        // a valid completion stream.
        _ => {}
    }

    Ok(false)
}

fn parse_non_streaming_json<F>(
    protocol: AiProtocol,
    mut response: ureq::http::Response<ureq::Body>,
    api_key: Option<&SecretString>,
    cancel: &AtomicBool,
    mode: ResponseMode,
    on_event: &mut F,
) -> Result<StreamResponse, AiError>
where
    F: FnMut(StreamEvent),
{
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BODY_BYTES)
        .read_to_vec()
        .map_err(|error| {
            if cancel.load(Ordering::Acquire) {
                AiError::Cancelled
            } else {
                classify_transport_error(error, api_key)
            }
        })?;

    if cancel.load(Ordering::Acquire) {
        return Err(AiError::Cancelled);
    }

    let value: Value =
        serde_json::from_slice(&bytes).map_err(|error| AiError::InvalidResponse {
            reason: redact_secret(&format!("invalid JSON response: {error}"), api_key),
        })?;

    if let Some(error_obj) = value.get("error").filter(|v| !v.is_null()) {
        return Err(classify_inline_error(error_obj, api_key));
    }

    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let usage = value.get("usage").and_then(parse_usage_object);
    let (content, thinking, thinking_signature, tool_calls, finish_reason) = match protocol {
        AiProtocol::OpenAiCompatible => {
            let choice = value
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .ok_or_else(|| AiError::InvalidResponse {
                    reason: "OpenAI response did not contain choices".to_owned(),
                })?;
            let message = choice
                .get("message")
                .and_then(Value::as_object)
                .ok_or_else(|| AiError::InvalidResponse {
                    reason: "OpenAI response choice did not contain a message object".to_owned(),
                })?;
            let text = message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let thinking = message
                .get("reasoning_content")
                .or_else(|| message.get("reasoning"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let mut tool_calls = Vec::new();
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let function = call.get("function");
                    let Some(name) = function
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    let raw_id = call.get("id").and_then(Value::as_str).unwrap_or("");
                    let id = if raw_id.trim().is_empty() {
                        format!("call_{}", tool_calls.len())
                    } else {
                        raw_id.to_owned()
                    };
                    let arguments =
                        json_arguments_to_string(function.and_then(|f| f.get("arguments")));
                    tool_calls.push(AiToolCall {
                        id,
                        name: name.to_owned(),
                        arguments,
                    });
                }
            }
            let reason = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .map(FinishReason::parse)
                .or_else(|| (!tool_calls.is_empty()).then_some(FinishReason::ToolCalls));
            (text, thinking, None, tool_calls, reason)
        }
        AiProtocol::OpenAiResponses => {
            let status = value.get("status").and_then(Value::as_str);
            if status == Some("incomplete") {
                let reason = responses_incomplete_reason(&value);
                if mode == ResponseMode::ConnectionProbe && reason == Some("max_output_tokens") {
                    (
                        String::new(),
                        String::new(),
                        None,
                        Vec::new(),
                        Some(FinishReason::Length),
                    )
                } else if mode == ResponseMode::Chat
                    && let Some(mapped) = reason.and_then(responses_incomplete_finish_reason)
                    && let Ok((text, thinking, tool_calls)) = responses_json_parts(&value)
                    && (!text.trim().is_empty() || !tool_calls.is_empty())
                {
                    (text, thinking, None, tool_calls, Some(mapped))
                } else {
                    return Err(classify_responses_status(&value, "incomplete", api_key));
                }
            } else {
                if let Some(status) = status
                    && status != "completed"
                {
                    return Err(classify_responses_status(&value, status, api_key));
                }
                let (text, thinking, tool_calls) = responses_json_parts(&value)?;
                let reason = if !tool_calls.is_empty() {
                    Some(FinishReason::ToolCalls)
                } else {
                    Some(FinishReason::Stop)
                };
                (text, thinking, None, tool_calls, reason)
            }
        }
        AiProtocol::Anthropic => {
            let blocks = value
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| AiError::InvalidResponse {
                    reason: "Anthropic response did not contain a content array".to_owned(),
                })?;
            let mut text = String::new();
            let mut thinking = String::new();
            let mut thinking_signature = None;
            let mut tool_calls = Vec::new();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(piece) = block.get("text").and_then(Value::as_str) {
                            text.push_str(piece);
                        }
                    }
                    Some("thinking") => {
                        if let Some(piece) = block.get("thinking").and_then(Value::as_str) {
                            thinking.push_str(piece);
                        }
                        if let Some(sig) = block.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            thinking_signature = Some(sig.to_owned());
                        }
                    }
                    Some("tool_use") => {
                        if let Some(name) = block
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            let raw_id = block.get("id").and_then(Value::as_str).unwrap_or("");
                            let id = if raw_id.trim().is_empty() {
                                format!("call_{}", tool_calls.len())
                            } else {
                                raw_id.to_owned()
                            };
                            let arguments = json_arguments_to_string(block.get("input"));
                            tool_calls.push(AiToolCall {
                                id,
                                name: name.to_owned(),
                                arguments,
                            });
                        }
                    }
                    _ => {}
                }
            }
            let reason = value
                .get("stop_reason")
                .and_then(Value::as_str)
                .map(FinishReason::parse)
                .or_else(|| (!tool_calls.is_empty()).then_some(FinishReason::ToolCalls));
            (text, thinking, thinking_signature, tool_calls, reason)
        }
    };

    if protocol == AiProtocol::OpenAiResponses
        && mode == ResponseMode::Chat
        && content.trim().is_empty()
        && tool_calls.is_empty()
    {
        return Err(AiError::InvalidResponse {
            reason: "OpenAI Responses completed without any output text or tool calls".to_owned(),
        });
    }

    if !thinking.is_empty() {
        on_event(StreamEvent::ThinkingDelta(thinking.clone()));
    }
    if !content.is_empty() {
        on_event(StreamEvent::TextDelta(content.clone()));
    }
    for (index, tc) in tool_calls.iter().enumerate() {
        on_event(StreamEvent::ToolCallDelta {
            index,
            id: Some(tc.id.clone()),
            name: Some(tc.name.clone()),
            arguments_delta: tc.arguments.clone(),
        });
    }
    on_event(StreamEvent::Done {
        finish_reason: finish_reason.clone(),
    });

    Ok(StreamResponse {
        content,
        thinking,
        thinking_signature,
        tool_calls,
        usage,
        finish_reason,
        model,
    })
}

fn read_http_error(
    status: u16,
    retry_after_secs: Option<u64>,
    mut response: ureq::http::Response<ureq::Body>,
    api_key: Option<&SecretString>,
    cancel: &AtomicBool,
) -> AiError {
    let raw_bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_ERROR_BODY_BYTES)
        .read_to_vec()
        .unwrap_or_default();

    if cancel.load(Ordering::Acquire) {
        return AiError::Cancelled;
    }

    let raw_text =
        extract_error_message(&raw_bytes).unwrap_or_else(|| format!("HTTP status {status}"));
    let message = redact_secret(&raw_text, api_key);
    let message = if message.is_empty() {
        format!("HTTP status {status}")
    } else {
        message
    };

    match status {
        401 | 403 => AiError::Authentication { status, message },
        429 | 529 => AiError::RateLimited {
            status,
            retry_after_secs,
            message,
        },
        _ => AiError::Provider { status, message },
    }
}

fn extract_error_message(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        if let Some(msg) = value
            .get("error")
            .and_then(|err| err.get("message").or(Some(err)))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(msg.to_owned());
        }
        if let Some(msg) = value
            .get("message")
            .or_else(|| value.get("detail"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(msg.to_owned());
        }
    }
    let text = String::from_utf8_lossy(bytes).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn classify_inline_error(error_obj: &Value, api_key: Option<&SecretString>) -> AiError {
    let kind = error_obj
        .get("type")
        .or_else(|| error_obj.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_msg = error_obj
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error_obj.as_str())
        .unwrap_or("provider stream error");
    let message = redact_secret(raw_msg, api_key);

    match kind {
        "authentication_error" | "permission_error" | "invalid_api_key" => {
            AiError::Authentication {
                status: 401,
                message,
            }
        }
        "rate_limit_error" | "overloaded_error" | "rate_limit_exceeded" | "insufficient_quota" => {
            AiError::RateLimited {
                status: 429,
                retry_after_secs: None,
                message,
            }
        }
        _ => AiError::Provider { status: 0, message },
    }
}

fn scrub_error(error: AiError, api_key: Option<&SecretString>) -> AiError {
    match error {
        AiError::InvalidConfig { reason } => AiError::InvalidConfig {
            reason: redact_secret(&reason, api_key),
        },
        AiError::InsecureHttpNotConfirmed { host } => AiError::InsecureHttpNotConfirmed {
            host: redact_secret(&host, api_key),
        },
        AiError::Authentication { status, message } => AiError::Authentication {
            status,
            message: redact_secret(&message, api_key),
        },
        AiError::RateLimited {
            status,
            retry_after_secs,
            message,
        } => AiError::RateLimited {
            status,
            retry_after_secs,
            message: redact_secret(&message, api_key),
        },
        AiError::Provider { status, message } => AiError::Provider {
            status,
            message: redact_secret(&message, api_key),
        },
        AiError::Network { reason } => AiError::Network {
            reason: redact_secret(&reason, api_key),
        },
        AiError::InvalidResponse { reason } => AiError::InvalidResponse {
            reason: redact_secret(&reason, api_key),
        },
        AiError::EmptyRequest | AiError::Cancelled | AiError::Timeout => error,
    }
}

/// Signals the scoped cancellation watcher condvar on normal return or unwind
/// so `std::thread::scope` joins it immediately.
struct ScopeNotifyGuard<'a>(&'a (Mutex<bool>, Condvar));

impl Drop for ScopeNotifyGuard<'_> {
    fn drop(&mut self) {
        let (lock, cvar) = self.0;
        let mut finished = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *finished = true;
        cvar.notify_all();
    }
}

/// Watches an [`AtomicBool`] cancellation flag while a request is in flight and
/// calls [`ureq::Agent::shutdown`] immediately when set so blocking connect,
/// header, and streaming body reads wake up without waiting for idle timeouts.
struct CancelGuard {
    done: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl CancelGuard {
    fn start(agent: ureq::Agent, cancel: Arc<AtomicBool>) -> Self {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let done_bg = Arc::clone(&done);
        let thread = std::thread::Builder::new()
            .name("shellune-ai-cancel".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*done_bg;
                let mut finished = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*finished {
                    if cancel.load(Ordering::Acquire) {
                        drop(finished);
                        agent.shutdown();
                        return;
                    }
                    let (next, _) = cvar
                        .wait_timeout(finished, CANCEL_POLL_INTERVAL)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    finished = next;
                }
            })
            .ok();
        Self { done, thread }
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        let mut finished = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *finished = true;
        cvar.notify_all();
        drop(finished);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
