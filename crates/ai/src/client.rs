//! Streaming OpenAI-compatible, OpenAI Responses and Anthropic LLM client on `ureq 3.5.2`.
//!
//! This client deliberately implements only text completion / messages streaming
//! with explicitly provided context chips. It contains zero external MCP Client
//! functionality (R9).

use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use shellune_core::{AiProtocol, AiProviderConfig, SecretString};

use crate::context::{ChatMessage, ChatRole, ExplicitContext, assemble_user_prompt};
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
    /// Any other provider-specific stop reason.
    Other(String),
}

impl FinishReason {
    fn parse(raw: &str) -> Self {
        match raw.trim() {
            "stop" | "end_turn" | "stop_sequence" => Self::Stop,
            "length" | "max_tokens" => Self::Length,
            "content_filter" => Self::ContentFilter,
            other => Self::Other(other.to_owned()),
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
    /// Optional output token cap.
    pub max_tokens: Option<u32>,
    /// Optional sampling temperature.
    pub temperature: Option<f32>,
}

impl ChatRequest {
    /// Creates a new chat request with an empty [`ExplicitContext`].
    #[must_use]
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            system_prompt: None,
            history: Vec::new(),
            prompt: prompt.into(),
            context: ExplicitContext::new(),
            max_tokens: None,
            temperature: None,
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
}

/// Blocking, render-independent streaming AI client (R5, R6, R9).
#[derive(Clone, Debug, Default)]
pub struct AiClient {
    timeouts: AiTimeouts,
}

fn wire_message(role: ChatRole, content: String) -> Value {
    Value::Object(Map::from_iter([
        ("role".into(), Value::from(role.as_str())),
        ("content".into(), Value::String(content)),
    ]))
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
    /// # Errors
    ///
    /// Returns [`AiError::InsecureHttpNotConfirmed`] when the provider targets a
    /// non-loopback `http://` URL without confirmation, [`AiError::InvalidConfig`]
    /// on invalid provider fields, or [`AiError::EmptyRequest`] when no user or
    /// assistant messages are present.
    pub fn build_payload(
        provider: &AiProviderConfig,
        request: &ChatRequest,
    ) -> Result<Value, AiError> {
        // Validate provider URL + insecure HTTP guard before building payload.
        let _ = resolve_endpoint_url(provider)?;

        let system_text = match request.system_prompt.as_deref() {
            Some(custom) => custom.trim(),
            None => DEFAULT_SYSTEM_PROMPT,
        };

        let mut messages = Vec::with_capacity(request.history.len() + 2);
        if provider.protocol() == AiProtocol::OpenAiCompatible && !system_text.is_empty() {
            messages.push(wire_message(ChatRole::System, system_text.to_owned()));
        }
        let system_messages = messages.len();
        for msg in &request.history {
            if msg.role != ChatRole::System && !msg.content.trim().is_empty() {
                messages.push(wire_message(msg.role, msg.content.clone()));
            }
        }
        let current_user = assemble_user_prompt(&request.prompt, &request.context);
        if !current_user.is_empty() {
            messages.push(wire_message(ChatRole::User, current_user));
        }
        if messages.len() == system_messages {
            return Err(AiError::EmptyRequest);
        }

        match provider.protocol() {
            AiProtocol::OpenAiCompatible => {
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(provider.model().to_owned()),
                );
                body.insert("stream".to_owned(), Value::Bool(true));
                body.insert("messages".to_owned(), Value::Array(messages));
                if let Some(max_tokens) = request.max_tokens {
                    body.insert("max_tokens".to_owned(), json!(max_tokens));
                }
                if let Some(temperature) = request.temperature {
                    body.insert("temperature".to_owned(), json!(temperature));
                }
                Ok(Value::Object(body))
            }
            AiProtocol::OpenAiResponses => {
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(provider.model().to_owned()),
                );
                body.insert("stream".to_owned(), Value::Bool(true));
                body.insert("input".to_owned(), Value::Array(messages));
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
                Ok(Value::Object(body))
            }
            AiProtocol::Anthropic => {
                let mut body = Map::new();
                body.insert(
                    "model".to_owned(),
                    Value::String(provider.model().to_owned()),
                );
                body.insert(
                    "max_tokens".to_owned(),
                    json!(request.max_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS)),
                );
                body.insert("stream".to_owned(), Value::Bool(true));
                if !system_text.is_empty() {
                    body.insert("system".to_owned(), Value::String(system_text.to_owned()));
                }
                body.insert("messages".to_owned(), Value::Array(messages));
                if let Some(temperature) = request.temperature {
                    body.insert("temperature".to_owned(), json!(temperature));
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
    let mut full_content = String::new();
    let mut full_thinking = String::new();
    let mut finish_reason: Option<FinishReason> = None;
    let mut model: Option<String> = None;
    let mut seen_protocol_event = false;
    let mut responses_completed = false;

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
            AiProtocol::OpenAiCompatible => handle_openai_event(
                data,
                api_key,
                &mut full_content,
                &mut full_thinking,
                &mut finish_reason,
                &mut model,
                &mut seen_protocol_event,
                &mut on_event,
            )?,
            AiProtocol::OpenAiResponses => handle_responses_event(
                event.event.as_deref(),
                data,
                api_key,
                mode,
                &mut full_content,
                &mut full_thinking,
                &mut finish_reason,
                &mut model,
                &mut seen_protocol_event,
                &mut responses_completed,
                &mut on_event,
            )?,
            AiProtocol::Anthropic => handle_anthropic_event(
                event.event.as_deref(),
                data,
                api_key,
                &mut full_content,
                &mut full_thinking,
                &mut finish_reason,
                &mut model,
                &mut seen_protocol_event,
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

    if protocol == AiProtocol::OpenAiResponses {
        if !responses_completed {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses SSE stream ended before response.completed".to_owned(),
            });
        }
        if mode == ResponseMode::Chat && full_content.trim().is_empty() {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses completed without any output text".to_owned(),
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
        content: full_content,
        thinking: full_thinking,
        finish_reason,
        model,
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_openai_event<F>(
    data: &str,
    api_key: Option<&SecretString>,
    full_content: &mut String,
    full_thinking: &mut String,
    finish_reason: &mut Option<FinishReason>,
    model: &mut Option<String>,
    seen_protocol_event: &mut bool,
    on_event: &mut F,
) -> Result<bool, AiError>
where
    F: FnMut(StreamEvent),
{
    if data == "[DONE]" {
        *seen_protocol_event = true;
        return Ok(true);
    }

    let value: Value = serde_json::from_str(data).map_err(|error| AiError::InvalidResponse {
        reason: redact_secret(&format!("invalid OpenAI SSE JSON: {error}"), api_key),
    })?;

    if let Some(error_obj) = value.get("error").filter(|v| !v.is_null()) {
        return Err(classify_inline_error(error_obj, api_key));
    }

    if model.is_none()
        && let Some(m) = value.get("model").and_then(Value::as_str)
    {
        *model = Some(m.to_owned());
    }

    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        *seen_protocol_event = true;
        if let Some(choice) = choices.first() {
            if let Some(delta) = choice.get("delta") {
                if let Some(thinking_text) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    && !thinking_text.is_empty()
                {
                    full_thinking.push_str(thinking_text);
                    on_event(StreamEvent::ThinkingDelta(thinking_text.to_owned()));
                }
                if let Some(delta_text) = delta.get("content").and_then(Value::as_str)
                    && !delta_text.is_empty()
                {
                    full_content.push_str(delta_text);
                    on_event(StreamEvent::TextDelta(delta_text.to_owned()));
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                *finish_reason = Some(FinishReason::parse(reason));
            }
        }
    }

    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn handle_responses_event<F>(
    event_name: Option<&str>,
    data: &str,
    api_key: Option<&SecretString>,
    mode: ResponseMode,
    full_content: &mut String,
    full_thinking: &mut String,
    finish_reason: &mut Option<FinishReason>,
    model: &mut Option<String>,
    seen_protocol_event: &mut bool,
    completed: &mut bool,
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
            *seen_protocol_event = true;
            if let Some(delta) = value.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                full_thinking.push_str(delta);
                on_event(StreamEvent::ThinkingDelta(delta.to_owned()));
            }
        }
        "response.output_text.delta" => {
            *seen_protocol_event = true;
            let delta = value.get("delta").and_then(Value::as_str).ok_or_else(|| {
                AiError::InvalidResponse {
                    reason: "OpenAI Responses text delta did not contain a string delta".to_owned(),
                }
            })?;
            if !delta.is_empty() {
                full_content.push_str(delta);
                on_event(StreamEvent::TextDelta(delta.to_owned()));
            }
        }
        "response.completed" => {
            *seen_protocol_event = true;
            *completed = true;
            *finish_reason = Some(FinishReason::Stop);
            if model.is_none() {
                *model = value
                    .get("response")
                    .and_then(|response| response.get("model"))
                    .or_else(|| value.get("model"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            // The completed event carries the full output too. Deltas already
            // emitted above are the sole source of content, so it is not repeated.
            return Ok(true);
        }
        "response.incomplete"
            if mode == ResponseMode::ConnectionProbe
                && responses_incomplete_reason(&value) == Some("max_output_tokens") =>
        {
            *seen_protocol_event = true;
            *completed = true;
            *finish_reason = Some(FinishReason::Length);
            return Ok(true);
        }
        "response.failed" | "response.incomplete" | "error" => {
            *seen_protocol_event = true;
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

fn responses_json_text(value: &Value) -> Result<String, AiError> {
    match value.get("output_text") {
        Some(Value::String(text)) => return Ok(text.clone()),
        Some(Value::Null) | None => {}
        Some(_) => {
            return Err(AiError::InvalidResponse {
                reason: "OpenAI Responses output_text was not a string".to_owned(),
            });
        }
    }

    let output = value
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| AiError::InvalidResponse {
            reason: "OpenAI Responses did not contain output_text or an output array".to_owned(),
        })?;
    let mut text = String::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let content = item
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| AiError::InvalidResponse {
                reason: "OpenAI Responses message did not contain a content array".to_owned(),
            })?;
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("output_text") {
                let piece = block.get("text").and_then(Value::as_str).ok_or_else(|| {
                    AiError::InvalidResponse {
                        reason: "OpenAI Responses output_text block did not contain text"
                            .to_owned(),
                    }
                })?;
                text.push_str(piece);
            }
        }
    }
    Ok(text)
}

#[allow(clippy::too_many_arguments)]
fn handle_anthropic_event<F>(
    event_name: Option<&str>,
    data: &str,
    api_key: Option<&SecretString>,
    full_content: &mut String,
    full_thinking: &mut String,
    finish_reason: &mut Option<FinishReason>,
    model: &mut Option<String>,
    seen_protocol_event: &mut bool,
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
            *seen_protocol_event = true;
            if model.is_none()
                && let Some(m) = value
                    .get("message")
                    .and_then(|msg| msg.get("model"))
                    .and_then(Value::as_str)
            {
                *model = Some(m.to_owned());
            }
        }
        "content_block_start" => {
            *seen_protocol_event = true;
            if let Some(block) = value.get("content_block") {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            full_content.push_str(text);
                            on_event(StreamEvent::TextDelta(text.to_owned()));
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            full_thinking.push_str(thinking);
                            on_event(StreamEvent::ThinkingDelta(thinking.to_owned()));
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_delta" => {
            *seen_protocol_event = true;
            if let Some(delta) = value.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            full_content.push_str(text);
                            on_event(StreamEvent::TextDelta(text.to_owned()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            full_thinking.push_str(thinking);
                            on_event(StreamEvent::ThinkingDelta(thinking.to_owned()));
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            *seen_protocol_event = true;
        }
        "message_delta" => {
            *seen_protocol_event = true;
            if let Some(reason) = value
                .get("delta")
                .and_then(|delta| delta.get("stop_reason"))
                .and_then(Value::as_str)
            {
                *finish_reason = Some(FinishReason::parse(reason));
            }
        }
        "message_stop" => {
            *seen_protocol_event = true;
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
    let (content, thinking, finish_reason) = match protocol {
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
            let reason = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .map(FinishReason::parse);
            (text, thinking, reason)
        }
        AiProtocol::OpenAiResponses => {
            let status = value.get("status").and_then(Value::as_str);
            if status == Some("incomplete")
                && mode == ResponseMode::ConnectionProbe
                && responses_incomplete_reason(&value) == Some("max_output_tokens")
            {
                (String::new(), String::new(), Some(FinishReason::Length))
            } else {
                if let Some(status) = status
                    && status != "completed"
                {
                    return Err(classify_responses_status(&value, status, api_key));
                }
                let text = responses_json_text(&value)?;
                (text, String::new(), Some(FinishReason::Stop))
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
                    }
                    _ => {}
                }
            }
            let reason = value
                .get("stop_reason")
                .and_then(Value::as_str)
                .map(FinishReason::parse);
            (text, thinking, reason)
        }
    };

    if protocol == AiProtocol::OpenAiResponses
        && mode == ResponseMode::Chat
        && content.trim().is_empty()
    {
        return Err(AiError::InvalidResponse {
            reason: "OpenAI Responses completed without any output text".to_owned(),
        });
    }

    if !thinking.is_empty() {
        on_event(StreamEvent::ThinkingDelta(thinking.clone()));
    }
    if !content.is_empty() {
        on_event(StreamEvent::TextDelta(content.clone()));
    }
    on_event(StreamEvent::Done {
        finish_reason: finish_reason.clone(),
    });

    Ok(StreamResponse {
        content,
        thinking,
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
