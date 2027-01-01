//! MCP `2025-06-18` Streamable HTTP JSON-RPC 2.0 session, cancellation,
//! Tools, Resources, and Prompts dispatcher (R7, R8, R9).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shellune_core::{SecretString, extract_template_var_specs, substitute_template_vars};
use tokio::sync::watch;
use uuid::Uuid;

use crate::approval::{ApprovalGate, McpCallerInfo, McpToolPolicy};
use crate::audit::McpAuditObserver;
use crate::audit::{McpAuditEvent, McpAuditOutcome};
use crate::backend::{
    DEFAULT_BLOCK_MAX_OUTPUT_BYTES, DEFAULT_COMMAND_BLOCKS_LIMIT, DEFAULT_READ_MAX_BYTES,
    DEFAULT_READ_MAX_LINES, MAX_LIST_SNIPPETS_LIMIT, MAX_SEARCH_NOTES_LIMIT, McpBackend,
    SearchNotesQuery, enforce_bounded_terminal_text,
};
use crate::error::McpBackendError;
use crate::redact::redact_sensitive_text_with_secret;
use crate::tools::{
    POLICY_DENIED_CODE, ToolCallOutcome, dispatch_tool_call, terminal_read_refusal,
    tool_catalog_for,
};

/// Preferred MCP protocol version advertised by this server (MCP `2025-06-18`).
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// MCP protocol versions accepted during `initialize` negotiation and in `MCP-Protocol-Version` headers.
pub(crate) const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Server instructions included in `initialize` responses.
const SERVER_INSTRUCTIONS: &str = "Shellune local MCP server. Read-only tools and resources return desensitized metadata, secret-redacted terminal output, and read-only SFTP/snippet views. Write, SFTP mutation, host connection, and command execution tools follow the user's Shellune tool policy: a call may be refused, run, or wait for approval in the Shellune window, and high-risk calls always ask.";

/// Maximum concurrent MCP sessions retained in memory before LRU eviction.
pub(crate) const MAX_SESSIONS: usize = 128;

/// Maximum Runbook notes materialized as dynamic `runbook/{note_id}` prompts.
const MAX_RUNBOOK_PROMPTS: usize = 50;

// Standard JSON-RPC 2.0 and MCP error codes.
const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;
const MCP_RESOURCE_NOT_FOUND: i64 = -32002;
/// The user's tool policy refused a `resources/read` or `prompts/get` request.
const MCP_POLICY_DENIED: i64 = -32001;
/// The target session's saved host has not authorized MCP/AI agent use (R6).
const MCP_HOST_NOT_AUTHORIZED: i64 = -32003;

/// Checks whether a client-supplied `MCP-Protocol-Version` header value is supported.
#[must_use]
pub(crate) fn is_supported_protocol_version(version: &str) -> bool {
    SUPPORTED_PROTOCOL_VERSIONS.contains(&version.trim())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Snapshot of one active connected MCP client session (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveMcpSession {
    /// Server-issued `Mcp-Session-Id`.
    pub session_id: String,
    /// Client name reported during MCP `initialize`.
    pub client_name: String,
    /// Optional client version reported during MCP `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// Negotiated MCP protocol version (e.g. `"2025-06-18"`).
    pub protocol_version: String,
    /// Whether `notifications/initialized` has been received.
    pub initialized: bool,
    /// Unix epoch timestamp (seconds) when the session was established.
    pub created_unix: u64,
    /// Unix epoch timestamp (seconds) when the session last sent a request.
    pub last_active_unix: u64,
}

impl ActiveMcpSession {
    /// Concise human-readable client label (e.g. `"cursor 0.50.0"`).
    #[must_use]
    pub fn display_label(&self) -> String {
        match self
            .client_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(version) => format!("{} {version}", self.client_name),
            None => self.client_name.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SessionRecord {
    pub(crate) id: String,
    pub(crate) client_name: String,
    pub(crate) client_version: Option<String>,
    pub(crate) protocol_version: String,
    pub(crate) initialized: bool,
    pub(crate) created_unix: u64,
    pub(crate) last_active: Instant,
    pub(crate) last_active_unix: u64,
    pub(crate) closed_tx: watch::Sender<bool>,
}

impl SessionRecord {
    fn to_active_snapshot(&self) -> ActiveMcpSession {
        ActiveMcpSession {
            session_id: self.id.clone(),
            client_name: self.client_name.clone(),
            client_version: self.client_version.clone(),
            protocol_version: self.protocol_version.clone(),
            initialized: self.initialized,
            created_unix: self.created_unix,
            last_active_unix: self.last_active_unix,
        }
    }
}

/// Active MCP session table keyed by `Mcp-Session-Id` with LRU eviction (R9).
#[derive(Default)]
pub(crate) struct SessionStore {
    sessions: Mutex<HashMap<String, SessionRecord>>,
}

impl SessionStore {
    pub(crate) fn create(
        &self,
        client_name: String,
        client_version: Option<String>,
        protocol_version: String,
    ) -> SessionRecord {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_SESSIONS
            && let Some(lru_id) = guard
                .iter()
                .min_by_key(|(_, rec)| rec.last_active)
                .map(|(id, _)| id.clone())
            && let Some(evicted) = guard.remove(&lru_id)
        {
            let _ = evicted.closed_tx.send(true);
        }

        let id = Uuid::new_v4().to_string();
        let (closed_tx, _) = watch::channel(false);
        let now = Instant::now();
        let unix = now_unix();
        let record = SessionRecord {
            id: id.clone(),
            client_name,
            client_version,
            protocol_version,
            initialized: false,
            created_unix: unix,
            last_active: now,
            last_active_unix: unix,
            closed_tx,
        };
        guard.insert(id, record.clone());
        record
    }

    pub(crate) fn get(&self, session_id: &str) -> Option<SessionRecord> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = guard.get_mut(session_id)?;
        record.last_active = Instant::now();
        record.last_active_unix = now_unix();
        Some(record.clone())
    }

    pub(crate) fn mark_initialized(&self, session_id: &str) -> bool {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(record) = guard.get_mut(session_id) {
            record.initialized = true;
            record.last_active = Instant::now();
            record.last_active_unix = now_unix();
            true
        } else {
            false
        }
    }

    pub(crate) fn subscribe_closed(&self, session_id: &str) -> Option<watch::Receiver<bool>> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = guard.get_mut(session_id)?;
        record.last_active = Instant::now();
        record.last_active_unix = now_unix();
        Some(record.closed_tx.subscribe())
    }

    pub(crate) fn active_sessions(&self) -> Vec<ActiveMcpSession> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entries: Vec<(&SessionRecord, ActiveMcpSession)> = guard
            .values()
            .map(|rec| (rec, rec.to_active_snapshot()))
            .collect();
        entries.sort_by_key(|(a, _)| std::cmp::Reverse(a.last_active));
        entries.into_iter().map(|(_, snap)| snap).collect()
    }

    pub(crate) fn remove(&self, session_id: &str) -> bool {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(removed) = guard.remove(session_id) {
            let _ = removed.closed_tx.send(true);
            true
        } else {
            false
        }
    }

    pub(crate) fn close_all(&self) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, session) in guard.drain() {
            let _ = session.closed_tx.send(true);
        }
    }
}

/// HTTP-level result produced by handling one `POST /mcp` JSON-RPC body.
pub(crate) enum PostOutcome {
    /// Reply with HTTP 200 and JSON-RPC body (or SSE if requested by `Accept`).
    JsonResponse {
        body: Value,
        session_id: Option<String>,
        protocol_version: Option<String>,
    },
    /// Request contained only notifications/responses -> HTTP 202 Accepted.
    Accepted {
        session_id: Option<String>,
        protocol_version: Option<String>,
    },
    /// Malformed JSON -> HTTP 400 with JSON-RPC parse error.
    BadJson(Value),
    /// Non-initialize request omitted `Mcp-Session-Id` -> HTTP 400.
    MissingSessionId,
    /// Unknown or terminated `Mcp-Session-Id` -> HTTP 404.
    UnknownSessionId,
}

type InFlightMap = Mutex<HashMap<(String, String), watch::Sender<bool>>>;

pub(crate) struct DispatchContext {
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) in_flight: Arc<InFlightMap>,
    pub(crate) backend: Arc<dyn McpBackend>,
    pub(crate) approval_gate: Arc<dyn ApprovalGate>,
    pub(crate) approval_timeout: Arc<RwLock<Duration>>,
    pub(crate) audit_observer: Option<McpAuditObserver>,
    pub(crate) tool_policy: McpToolPolicy,
    pub(crate) active_token: Arc<RwLock<SecretString>>,
    pub(crate) token_epoch_tx: watch::Sender<u64>,
}

struct InFlightGuard {
    map: Arc<InFlightMap>,
    key: (String, String),
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&self.key);
    }
}

fn canonical_request_id(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        Value::Number(n) => format!("n:{n}"),
        other => format!("v:{other}"),
    }
}

/// Handles one `POST /mcp` JSON-RPC payload (single message or batch array).
pub(crate) async fn handle_post_jsonrpc(
    body_bytes: Vec<u8>,
    header_session_id: Option<&str>,
    header_protocol_version: Option<&str>,
    ctx: &DispatchContext,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> PostOutcome {
    let parsed: Value = match serde_json::from_slice(&body_bytes) {
        Ok(value) => value,
        Err(error) => {
            return PostOutcome::BadJson(jsonrpc_error(
                Value::Null,
                JSONRPC_PARSE_ERROR,
                &format!("Parse error: {error}"),
            ));
        }
    };

    drop(body_bytes);

    match parsed {
        Value::Object(_) => {
            handle_single_message(
                parsed,
                header_session_id,
                header_protocol_version,
                ctx,
                shutdown_rx,
            )
            .await
        }
        Value::Array(items) => {
            if items.is_empty() {
                return PostOutcome::JsonResponse {
                    body: jsonrpc_error(
                        Value::Null,
                        JSONRPC_INVALID_REQUEST,
                        "Invalid Request: empty JSON-RPC batch",
                    ),
                    session_id: header_session_id.map(str::to_owned),
                    protocol_version: header_protocol_version.map(str::to_owned),
                };
            }
            let mut active_session_id = header_session_id.map(str::to_owned);
            let mut active_protocol = header_protocol_version.map(str::to_owned);
            let mut responses = Vec::new();
            for item in items {
                match handle_single_message(
                    item,
                    active_session_id.as_deref(),
                    active_protocol.as_deref(),
                    ctx,
                    shutdown_rx,
                )
                .await
                {
                    PostOutcome::JsonResponse {
                        body,
                        session_id,
                        protocol_version,
                    } => {
                        if let Some(sid) = session_id {
                            active_session_id = Some(sid);
                        }
                        if let Some(proto) = protocol_version {
                            active_protocol = Some(proto);
                        }
                        responses.push(body);
                    }
                    PostOutcome::Accepted {
                        session_id,
                        protocol_version,
                    } => {
                        if let Some(sid) = session_id {
                            active_session_id = Some(sid);
                        }
                        if let Some(proto) = protocol_version {
                            active_protocol = Some(proto);
                        }
                    }
                    PostOutcome::MissingSessionId => return PostOutcome::MissingSessionId,
                    PostOutcome::UnknownSessionId => return PostOutcome::UnknownSessionId,
                    PostOutcome::BadJson(err) => responses.push(err),
                }
            }
            if responses.is_empty() {
                PostOutcome::Accepted {
                    session_id: active_session_id,
                    protocol_version: active_protocol,
                }
            } else {
                PostOutcome::JsonResponse {
                    body: Value::Array(responses),
                    session_id: active_session_id,
                    protocol_version: active_protocol,
                }
            }
        }
        _ => PostOutcome::JsonResponse {
            body: jsonrpc_error(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: expected a JSON-RPC object or batch array",
            ),
            session_id: header_session_id.map(str::to_owned),
            protocol_version: header_protocol_version.map(str::to_owned),
        },
    }
}

#[allow(clippy::too_many_lines)]
async fn handle_single_message(
    msg: Value,
    header_session_id: Option<&str>,
    header_protocol_version: Option<&str>,
    ctx: &DispatchContext,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> PostOutcome {
    let Value::Object(mut obj) = msg else {
        return PostOutcome::JsonResponse {
            body: jsonrpc_error(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: expected JSON object",
            ),
            session_id: header_session_id.map(str::to_owned),
            protocol_version: header_protocol_version.map(str::to_owned),
        };
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        let id = obj.remove("id").unwrap_or(Value::Null);
        return PostOutcome::JsonResponse {
            body: jsonrpc_error(
                id,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
            ),
            session_id: header_session_id.map(str::to_owned),
            protocol_version: header_protocol_version.map(str::to_owned),
        };
    }

    let id = obj.remove("id");
    let mut params = obj.remove("params").unwrap_or(Value::Null);
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A JSON-RPC response from the client (result/error without method) is accepted silently.
        if obj.contains_key("result") || obj.contains_key("error") {
            return PostOutcome::Accepted {
                session_id: header_session_id.map(str::to_owned),
                protocol_version: header_protocol_version.map(str::to_owned),
            };
        }
        return PostOutcome::JsonResponse {
            body: jsonrpc_error(
                id.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: missing method",
            ),
            session_id: header_session_id.map(str::to_owned),
            protocol_version: header_protocol_version.map(str::to_owned),
        };
    };

    // `initialize` creates a new MCP session and issues `Mcp-Session-Id`.
    if method == "initialize" {
        let Some(req_id) = id else {
            return PostOutcome::JsonResponse {
                body: jsonrpc_error(
                    Value::Null,
                    JSONRPC_INVALID_REQUEST,
                    "Invalid Request: initialize requires an id",
                ),
                session_id: None,
                protocol_version: None,
            };
        };

        let requested_version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(MCP_PROTOCOL_VERSION);
        let negotiated_version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested_version) {
            requested_version
        } else {
            MCP_PROTOCOL_VERSION
        };

        let client_name = params
            .get("clientInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("mcp-client")
            .to_owned();
        let client_version = params
            .get("clientInfo")
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let session =
            ctx.sessions
                .create(client_name, client_version, negotiated_version.to_owned());
        let result = json!({
            "protocolVersion": negotiated_version,
            "capabilities": {
                "tools": {
                    "listChanged": true
                },
                "resources": {
                    "subscribe": false,
                    "listChanged": true
                },
                "prompts": {
                    "listChanged": true
                }
            },
            "serverInfo": {
                "name": "shellune-mcp",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": SERVER_INSTRUCTIONS
        });
        return PostOutcome::JsonResponse {
            body: jsonrpc_result(req_id, result),
            session_id: Some(session.id),
            protocol_version: Some(negotiated_version.to_owned()),
        };
    }

    // All non-initialize calls must present an active `Mcp-Session-Id`.
    let Some(sid) = header_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return PostOutcome::MissingSessionId;
    };
    let Some(session) = ctx.sessions.get(sid) else {
        return PostOutcome::UnknownSessionId;
    };
    let proto_out = Some(session.protocol_version.clone());

    // Notifications (no `id`) never produce a JSON-RPC response body.
    let Some(req_id) = id else {
        match method {
            "notifications/initialized" => {
                ctx.sessions.mark_initialized(&session.id);
            }
            "notifications/cancelled" => {
                if let Some(target_id) = params.get("requestId") {
                    let key = (session.id.clone(), canonical_request_id(target_id));
                    let guard = ctx
                        .in_flight
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(cancel_tx) = guard.get(&key) {
                        let _ = cancel_tx.send(true);
                    }
                }
            }
            _ => {}
        }
        return PostOutcome::Accepted {
            session_id: Some(session.id),
            protocol_version: proto_out,
        };
    };

    // Strict MCP 2025-06-18 clients presenting `MCP-Protocol-Version: 2025-06-18`
    // must send `notifications/initialized` before non-ping requests.
    if method != "ping"
        && !session.initialized
        && header_protocol_version
            .map(str::trim)
            .is_some_and(|v| v == "2025-06-18")
    {
        return PostOutcome::JsonResponse {
            body: jsonrpc_error(
                req_id,
                JSONRPC_INVALID_REQUEST,
                "Session is not initialized; send notifications/initialized first",
            ),
            session_id: Some(session.id),
            protocol_version: proto_out,
        };
    }

    match method {
        "ping" => PostOutcome::JsonResponse {
            body: jsonrpc_result(req_id, json!({})),
            session_id: Some(session.id),
            protocol_version: proto_out,
        },
        "tools/list" => {
            let notes_enabled = ctx.backend.is_notes_enabled().await;
            let tools = tool_catalog_for(notes_enabled);
            PostOutcome::JsonResponse {
                body: jsonrpc_result(req_id, json!({ "tools": tools })),
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "tools/call" => {
            let Some(params_obj) = params.as_object_mut() else {
                return PostOutcome::JsonResponse {
                    body: jsonrpc_error(
                        req_id,
                        JSONRPC_INVALID_PARAMS,
                        "Invalid params: tools/call requires an object with 'name'",
                    ),
                    session_id: Some(session.id),
                    protocol_version: proto_out,
                };
            };
            let arguments = params_obj.remove("arguments").unwrap_or(Value::Null);
            let Some(tool_name) = params_obj.get("name").and_then(Value::as_str) else {
                return PostOutcome::JsonResponse {
                    body: jsonrpc_error(
                        req_id,
                        JSONRPC_INVALID_PARAMS,
                        "Invalid params: missing string field 'name'",
                    ),
                    session_id: Some(session.id),
                    protocol_version: proto_out,
                };
            };

            let (cancel_tx, mut request_cancelled_rx) = watch::channel(false);
            let flight_key = (session.id.clone(), canonical_request_id(&req_id));
            {
                let mut guard = ctx
                    .in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.insert(flight_key.clone(), cancel_tx);
            }
            let _flight_guard = InFlightGuard {
                map: Arc::clone(&ctx.in_flight),
                key: flight_key,
            };

            let mut session_closed_rx = session.closed_tx.subscribe();
            let mut token_epoch_rx = ctx.token_epoch_tx.subscribe();
            let approval_timeout = *ctx
                .approval_timeout
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let caller = McpCallerInfo {
                client_name: session.client_name,
                client_version: session.client_version,
                session_id: session.id.clone(),
            };

            let outcome = dispatch_tool_call(
                tool_name,
                arguments,
                caller,
                ctx.backend.as_ref(),
                ctx.approval_gate.as_ref(),
                approval_timeout,
                &ctx.tool_policy,
                ctx.audit_observer.as_deref(),
                &ctx.active_token,
                shutdown_rx,
                &mut session_closed_rx,
                &mut request_cancelled_rx,
                &mut token_epoch_rx,
            )
            .await;

            let body = match outcome {
                ToolCallOutcome::Result(result) => jsonrpc_result(req_id, result),
                ToolCallOutcome::InvalidParams(message) => {
                    jsonrpc_error(req_id, JSONRPC_INVALID_PARAMS, &message)
                }
            };
            PostOutcome::JsonResponse {
                body,
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "resources/list" => {
            let notes_enabled = ctx.backend.is_notes_enabled().await;
            let resources = list_static_resources(notes_enabled);
            PostOutcome::JsonResponse {
                body: jsonrpc_result(req_id, json!({ "resources": resources })),
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "resources/templates/list" => {
            let notes_enabled = ctx.backend.is_notes_enabled().await;
            let templates = list_resource_templates(notes_enabled);
            PostOutcome::JsonResponse {
                body: jsonrpc_result(req_id, json!({ "resourceTemplates": templates })),
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str).map(str::trim) else {
                return PostOutcome::JsonResponse {
                    body: jsonrpc_error(
                        req_id,
                        JSONRPC_INVALID_PARAMS,
                        "Invalid params: resources/read requires string field 'uri'",
                    ),
                    session_id: Some(session.id),
                    protocol_version: proto_out,
                };
            };
            let caller = caller_label(&session.client_name, session.client_version.as_deref());
            let body = handle_resource_read(req_id, uri, &caller, ctx).await;
            PostOutcome::JsonResponse {
                body,
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "prompts/list" => {
            let prompts = list_prompts(ctx).await;
            PostOutcome::JsonResponse {
                body: jsonrpc_result(req_id, json!({ "prompts": prompts })),
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        "prompts/get" => {
            let Some(name) = params.get("name").and_then(Value::as_str).map(str::trim) else {
                return PostOutcome::JsonResponse {
                    body: jsonrpc_error(
                        req_id,
                        JSONRPC_INVALID_PARAMS,
                        "Invalid params: prompts/get requires string field 'name'",
                    ),
                    session_id: Some(session.id),
                    protocol_version: proto_out,
                };
            };
            let arguments = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let caller = caller_label(&session.client_name, session.client_version.as_deref());
            let body = handle_prompt_get(req_id, name, &arguments, &caller, ctx).await;
            PostOutcome::JsonResponse {
                body,
                session_id: Some(session.id),
                protocol_version: proto_out,
            }
        }
        _ => PostOutcome::JsonResponse {
            body: jsonrpc_error(
                req_id,
                JSONRPC_METHOD_NOT_FOUND,
                &format!("Method not found: '{method}'"),
            ),
            session_id: Some(session.id),
            protocol_version: proto_out,
        },
    }
}

fn list_static_resources(notes_enabled: bool) -> Vec<Value> {
    let mut list = vec![
        json!({
            "uri": "shellune://hosts",
            "name": "Saved Hosts",
            "description": "Desensitized inventory of saved Shellune hosts (never includes credentials).",
            "mimeType": "application/json"
        }),
        json!({
            "uri": "shellune://sessions",
            "name": "Open Sessions",
            "description": "Live and disconnected Shellune sessions including working directory and alternate-screen state.",
            "mimeType": "application/json"
        }),
        json!({
            "uri": "shellune://snippets",
            "name": "Saved Snippets",
            "description": "Read-only library of saved Shellune shortcut command snippets.",
            "mimeType": "application/json"
        }),
    ];
    if notes_enabled {
        list.push(json!({
            "uri": "shellune://notes",
            "name": "Runbook Notes",
            "description": "Inventory of Shellune Runbook notes.",
            "mimeType": "application/json"
        }));
    }
    list
}

fn list_resource_templates(notes_enabled: bool) -> Vec<Value> {
    let mut templates = vec![json!({
        "uriTemplate": "shellune://sessions/{session_id}/output",
        "name": "Session Terminal Output",
        "description": "Bounded, secret-redacted terminal scrollback tail for an open or disconnected session.",
        "mimeType": "text/plain"
    })];
    if notes_enabled {
        templates.push(json!({
            "uriTemplate": "shellune://notes/{note_id}",
            "name": "Runbook Note",
            "description": "Full Markdown body of a single Shellune Runbook note.",
            "mimeType": "text/markdown"
        }));
    }
    templates
}

fn caller_label(client_name: &str, client_version: Option<&str>) -> String {
    McpCallerInfo {
        client_name: client_name.to_owned(),
        client_version: client_version.map(str::to_owned),
        session_id: String::new(),
    }
    .display_label()
}

/// Refuses a non-`tools/call` request that would expose terminal content the
/// way `read_tools` do, when the tool policy forbids those reads.
///
/// Returns the JSON-RPC error to send and records a `Denied` audit event, or
/// `None` when the request may proceed.
fn refuse_terminal_read(
    req_id: &Value,
    read_tools: &[&str],
    caller: &str,
    audit_name: &str,
    target_summary: &str,
    ctx: &DispatchContext,
) -> Option<Value> {
    let message = read_tools
        .iter()
        .find_map(|tool| terminal_read_refusal(&ctx.tool_policy, tool))?;
    if let Some(observer) = ctx.audit_observer.as_deref() {
        let token = ctx
            .active_token
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        observer(McpAuditEvent::build(
            caller,
            audit_name,
            Some(target_summary),
            McpAuditOutcome::Denied,
            0,
            Some(&message),
            false,
            Some(&token),
        ));
    }
    Some(json!({
        "jsonrpc": "2.0",
        "id": req_id.clone(),
        "error": {
            "code": MCP_POLICY_DENIED,
            "message": message,
            "data": { "code": POLICY_DENIED_CODE }
        }
    }))
}

fn audit_access_failure(
    caller: &str,
    audit_name: &str,
    target_summary: &str,
    message: &str,
    ctx: &DispatchContext,
) {
    if let Some(observer) = ctx.audit_observer.as_deref() {
        let token = ctx
            .active_token
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        observer(McpAuditEvent::build(
            caller,
            audit_name,
            Some(target_summary),
            McpAuditOutcome::Failed,
            0,
            Some(message),
            false,
            Some(&token),
        ));
    }
}

fn host_not_authorized_response(
    req_id: &Value,
    error: &McpBackendError,
    caller: &str,
    audit_name: &str,
    target_summary: &str,
    ctx: &DispatchContext,
) -> Value {
    let message = error.to_string();
    audit_access_failure(caller, audit_name, target_summary, &message, ctx);
    json!({
        "jsonrpc": "2.0",
        "id": req_id.clone(),
        "error": {
            "code": MCP_HOST_NOT_AUTHORIZED,
            "message": message,
            "data": { "code": error.code() }
        }
    })
}

/// Refuses a non-tool request that would read a session whose saved host has not
/// authorized MCP/AI agent use (R6). Records a bounded audit event when refused,
/// and fails closed when the authorization snapshot cannot be read.
async fn refuse_unauthorized_session(
    req_id: &Value,
    session_id: &str,
    caller: &str,
    audit_name: &str,
    target_summary: &str,
    ctx: &DispatchContext,
) -> Option<Value> {
    let access = match ctx.backend.host_access().await {
        Ok(access) => access,
        Err(error) => {
            let message = format!("host authorization check failed: {error}");
            audit_access_failure(caller, audit_name, target_summary, &message, ctx);
            return Some(json!({
                "jsonrpc": "2.0",
                "id": req_id.clone(),
                "error": {
                    "code": JSONRPC_INTERNAL_ERROR,
                    "message": message,
                    "data": { "code": "host_authorization_unavailable" }
                }
            }));
        }
    };
    let host_id = access.session_host(session_id)?;
    if access.host_is_allowed(host_id) {
        return None;
    }
    let error = McpBackendError::HostNotAuthorized {
        host_id: host_id.to_owned(),
        session_id: Some(session_id.to_owned()),
    };
    Some(host_not_authorized_response(
        req_id,
        &error,
        caller,
        audit_name,
        target_summary,
        ctx,
    ))
}

/// Refuses a note whose `host:<uuid>` scope names a host that has not authorized
/// MCP/AI agent use (R6), failing closed on snapshot errors.
async fn refuse_unauthorized_note_scope(
    req_id: &Value,
    scope: &str,
    caller: &str,
    audit_name: &str,
    target_summary: &str,
    ctx: &DispatchContext,
) -> Option<Value> {
    let access = match ctx.backend.host_access().await {
        Ok(access) => access,
        Err(error) => {
            let message = format!("host authorization check failed: {error}");
            audit_access_failure(caller, audit_name, target_summary, &message, ctx);
            return Some(json!({
                "jsonrpc": "2.0",
                "id": req_id.clone(),
                "error": {
                    "code": JSONRPC_INTERNAL_ERROR,
                    "message": message,
                    "data": { "code": "host_authorization_unavailable" }
                }
            }));
        }
    };
    access.note_scope_denial(scope).map(|error| {
        host_not_authorized_response(req_id, &error, caller, audit_name, target_summary, ctx)
    })
}

async fn handle_resource_read(
    req_id: Value,
    uri: &str,
    caller: &str,
    ctx: &DispatchContext,
) -> Value {
    match uri {
        "shellune://hosts" => {
            let access = match ctx.backend.host_access().await {
                Ok(access) => access,
                Err(err) => {
                    audit_access_failure(
                        caller,
                        "resources/read",
                        uri,
                        &format!("host authorization check failed: {err}"),
                        ctx,
                    );
                    return jsonrpc_error(
                        req_id,
                        JSONRPC_INTERNAL_ERROR,
                        &format!("host authorization check failed: {err}"),
                    );
                }
            };
            match ctx.backend.list_hosts(None, None).await {
                Ok(hosts) => {
                    let hosts: Vec<_> = hosts
                        .into_iter()
                        .filter(|host| access.host_is_allowed(&host.id))
                        .collect();
                    resource_json_ok(req_id, uri, &json!({ "hosts": hosts }))
                }
                Err(err) => jsonrpc_error(req_id, JSONRPC_INTERNAL_ERROR, &err.to_string()),
            }
        }
        "shellune://sessions" => {
            let access = match ctx.backend.host_access().await {
                Ok(access) => access,
                Err(err) => {
                    audit_access_failure(
                        caller,
                        "resources/read",
                        uri,
                        &format!("host authorization check failed: {err}"),
                        ctx,
                    );
                    return jsonrpc_error(
                        req_id,
                        JSONRPC_INTERNAL_ERROR,
                        &format!("host authorization check failed: {err}"),
                    );
                }
            };
            match ctx.backend.list_sessions().await {
                Ok(sessions) => {
                    let sessions: Vec<_> = sessions
                        .into_iter()
                        .filter(|session| access.session_is_allowed(session))
                        .collect();
                    resource_json_ok(req_id, uri, &json!({ "sessions": sessions }))
                }
                Err(err) => jsonrpc_error(req_id, JSONRPC_INTERNAL_ERROR, &err.to_string()),
            }
        }
        "shellune://snippets" => {
            match ctx
                .backend
                .list_snippets(None, None, None, MAX_LIST_SNIPPETS_LIMIT)
                .await
            {
                Ok(resp) => resource_json_ok(req_id, uri, &resp),
                Err(err) => jsonrpc_error(req_id, JSONRPC_INTERNAL_ERROR, &err.to_string()),
            }
        }
        "shellune://notes" => {
            if !ctx.backend.is_notes_enabled().await {
                return jsonrpc_error(
                    req_id,
                    MCP_RESOURCE_NOT_FOUND,
                    "Runbook notes are disabled in Shellune settings",
                );
            }
            let access = match ctx.backend.host_access().await {
                Ok(access) => access,
                Err(err) => {
                    audit_access_failure(
                        caller,
                        "resources/read",
                        uri,
                        &format!("host authorization check failed: {err}"),
                        ctx,
                    );
                    return jsonrpc_error(
                        req_id,
                        JSONRPC_INTERNAL_ERROR,
                        &format!("host authorization check failed: {err}"),
                    );
                }
            };
            let query = SearchNotesQuery {
                query: String::new(),
                tag: None,
                scope_filter: None,
                limit: MAX_SEARCH_NOTES_LIMIT,
            };
            match ctx.backend.search_notes(query).await {
                Ok(mut resp) => {
                    let before = resp.notes.len();
                    resp.notes
                        .retain(|note| access.note_scope_denial(&note.scope).is_none());
                    let removed = before.saturating_sub(resp.notes.len());
                    resp.total_matched = resp.total_matched.saturating_sub(removed);
                    resource_json_ok(req_id, uri, &resp)
                }
                Err(err) => jsonrpc_error(req_id, MCP_RESOURCE_NOT_FOUND, &err.to_string()),
            }
        }
        _ => {
            if let Some(rest) = uri.strip_prefix("shellune://sessions/")
                && let Some(session_id) = rest.strip_suffix("/output")
                && !session_id.is_empty()
                && !session_id.contains('/')
            {
                if let Some(refusal) = refuse_unauthorized_session(
                    &req_id,
                    session_id,
                    caller,
                    "resources/read",
                    uri,
                    ctx,
                )
                .await
                {
                    return refusal;
                }
                if let Some(refusal) = refuse_terminal_read(
                    &req_id,
                    &["read_terminal_output"],
                    caller,
                    "resources/read",
                    uri,
                    ctx,
                ) {
                    return refusal;
                }
                return match ctx
                    .backend
                    .read_terminal_output_with_state(
                        session_id.to_owned(),
                        DEFAULT_READ_MAX_LINES,
                        DEFAULT_READ_MAX_BYTES,
                    )
                    .await
                {
                    Ok(readable) => {
                        let bounded = enforce_bounded_terminal_text(
                            readable.output,
                            DEFAULT_READ_MAX_LINES,
                            DEFAULT_READ_MAX_BYTES,
                        );
                        let token = ctx
                            .active_token
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        let scrubbed =
                            redact_sensitive_text_with_secret(&bounded.text, Some(&token));
                        jsonrpc_result(
                            req_id,
                            json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": "text/plain",
                                    "text": scrubbed.text
                                }]
                            }),
                        )
                    }
                    Err(err) => jsonrpc_error(req_id, MCP_RESOURCE_NOT_FOUND, &err.to_string()),
                };
            }

            if let Some(note_id) = uri.strip_prefix("shellune://notes/")
                && !note_id.is_empty()
                && !note_id.contains('/')
            {
                if !ctx.backend.is_notes_enabled().await {
                    return jsonrpc_error(
                        req_id,
                        MCP_RESOURCE_NOT_FOUND,
                        "Runbook notes are disabled in Shellune settings",
                    );
                }
                return match ctx.backend.get_note(note_id.to_owned()).await {
                    Ok(detail) => {
                        if let Some(refusal) = refuse_unauthorized_note_scope(
                            &req_id,
                            &detail.scope,
                            caller,
                            "resources/read",
                            uri,
                            ctx,
                        )
                        .await
                        {
                            return refusal;
                        }
                        jsonrpc_result(
                            req_id,
                            json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": "text/markdown",
                                    "text": detail.body
                                }]
                            }),
                        )
                    }
                    Err(McpBackendError::HostNotAuthorized {
                        host_id,
                        session_id,
                    }) => host_not_authorized_response(
                        &req_id,
                        &McpBackendError::HostNotAuthorized {
                            host_id,
                            session_id,
                        },
                        caller,
                        "resources/read",
                        uri,
                        ctx,
                    ),
                    Err(err) => jsonrpc_error(req_id, MCP_RESOURCE_NOT_FOUND, &err.to_string()),
                };
            }

            jsonrpc_error(
                req_id,
                MCP_RESOURCE_NOT_FOUND,
                &format!("Resource not found: '{uri}'"),
            )
        }
    }
}

fn resource_json_ok<T: Serialize>(req_id: Value, uri: &str, payload: &T) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_owned());
    jsonrpc_result(
        req_id,
        json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text
            }]
        }),
    )
}

async fn list_prompts(ctx: &DispatchContext) -> Vec<Value> {
    let mut prompts = vec![
        json!({
            "name": "troubleshoot_session",
            "description": "Investigate an open or disconnected Shellune terminal session using recent redacted output, command blocks, and session metadata.",
            "arguments": [
                {
                    "name": "session_id",
                    "description": "Target session ID from list_sessions.",
                    "required": true
                },
                {
                    "name": "symptom",
                    "description": "Optional error message or symptom to investigate.",
                    "required": false
                }
            ]
        }),
        json!({
            "name": "diagnose_failed_command",
            "description": "Inspect the most recent failed OSC 133/633 command block in a session and suggest safe next diagnostic steps.",
            "arguments": [
                {
                    "name": "session_id",
                    "description": "Target session ID from list_sessions.",
                    "required": true
                }
            ]
        }),
    ];

    if ctx.backend.is_notes_enabled().await
        && let Ok(access) = ctx.backend.host_access().await
        && let Ok(search) = ctx
            .backend
            .search_notes(SearchNotesQuery {
                query: String::new(),
                tag: None,
                scope_filter: None,
                limit: MAX_RUNBOOK_PROMPTS,
            })
            .await
    {
        for summary in search.notes {
            if access.note_scope_denial(&summary.scope).is_some() {
                continue;
            }
            if let Ok(detail) = ctx.backend.get_note(summary.id.clone()).await
                && access.note_scope_denial(&detail.scope).is_none()
            {
                let args: Vec<Value> = extract_template_var_specs(&detail.body)
                    .into_iter()
                    .map(|spec| {
                        let desc = match spec.default.as_deref() {
                            Some(def) => format!("Template variable (default: {def})"),
                            None => "Required Runbook template variable".to_owned(),
                        };
                        json!({
                            "name": spec.name,
                            "description": desc,
                            "required": spec.default.is_none()
                        })
                    })
                    .collect();
                prompts.push(json!({
                    "name": format!("runbook/{}", detail.id),
                    "description": format!("Runbook: {}", detail.title),
                    "arguments": args
                }));
            }
        }
    }

    prompts
}

async fn handle_prompt_get(
    req_id: Value,
    name: &str,
    arguments: &serde_json::Map<String, Value>,
    caller: &str,
    ctx: &DispatchContext,
) -> Value {
    let arg_str = |key: &str| -> Option<String> {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    match name {
        "troubleshoot_session" => {
            let Some(session_id) = arg_str("session_id") else {
                return jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "prompt 'troubleshoot_session' requires argument 'session_id'",
                );
            };
            let prompt_target = format!("{name} session:{session_id}");
            if let Some(refusal) = refuse_unauthorized_session(
                &req_id,
                &session_id,
                caller,
                "prompts/get",
                &prompt_target,
                ctx,
            )
            .await
            {
                return refusal;
            }
            if let Some(refusal) = refuse_terminal_read(
                &req_id,
                &["read_terminal_output", "read_command_blocks"],
                caller,
                "prompts/get",
                &format!("{name} session:{session_id}"),
                ctx,
            ) {
                return refusal;
            }
            let symptom = arg_str("symptom");
            let readable = match ctx
                .backend
                .read_terminal_output_with_state(
                    session_id.clone(),
                    DEFAULT_READ_MAX_LINES,
                    DEFAULT_READ_MAX_BYTES,
                )
                .await
            {
                Ok(out) => out,
                Err(err) => return jsonrpc_error(req_id, JSONRPC_INVALID_PARAMS, &err.to_string()),
            };
            let bounded = enforce_bounded_terminal_text(
                readable.output,
                DEFAULT_READ_MAX_LINES,
                DEFAULT_READ_MAX_BYTES,
            );
            let token = ctx
                .active_token
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let scrubbed_output = redact_sensitive_text_with_secret(&bounded.text, Some(&token));
            let blocks_summary = match ctx
                .backend
                .read_command_blocks(session_id.clone(), 5, DEFAULT_BLOCK_MAX_OUTPUT_BYTES)
                .await
            {
                Ok(resp) if !resp.blocks.is_empty() => {
                    let lines: Vec<String> = resp
                        .blocks
                        .iter()
                        .map(|b| {
                            let cmd =
                                redact_sensitive_text_with_secret(&b.command, Some(&token)).text;
                            let code = b
                                .exit_code
                                .map_or_else(|| b.status.clone(), |c| format!("exit {c}"));
                            let cwd = b.cwd.as_deref().unwrap_or("-");
                            format!("- [{code}] (cwd: {cwd}) `{cmd}`")
                        })
                        .collect();
                    format!("\n\nRecent command blocks:\n{}", lines.join("\n"))
                }
                _ => String::new(),
            };

            let symptom_section = symptom
                .map(|s| format!("\nReported symptom: {s}"))
                .unwrap_or_default();
            let live_state = if readable.is_live {
                "live"
            } else {
                "disconnected"
            };
            let text = format!(
                "Troubleshoot Shellune terminal session '{session_id}' ({live_state}).{symptom_section}{blocks_summary}\n\nRecent redacted terminal output:\n```\n{}\n```\n\nAnalyze likely root causes and propose safe, read-only verification steps first.",
                scrubbed_output.text
            );
            jsonrpc_result(
                req_id,
                json!({
                    "description": format!("Troubleshooting context for session {session_id}"),
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": text
                        }
                    }]
                }),
            )
        }
        "diagnose_failed_command" => {
            let Some(session_id) = arg_str("session_id") else {
                return jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    "prompt 'diagnose_failed_command' requires argument 'session_id'",
                );
            };
            let prompt_target = format!("{name} session:{session_id}");
            if let Some(refusal) = refuse_unauthorized_session(
                &req_id,
                &session_id,
                caller,
                "prompts/get",
                &prompt_target,
                ctx,
            )
            .await
            {
                return refusal;
            }
            if let Some(refusal) = refuse_terminal_read(
                &req_id,
                &["read_command_blocks"],
                caller,
                "prompts/get",
                &format!("{name} session:{session_id}"),
                ctx,
            ) {
                return refusal;
            }
            let blocks_resp = match ctx
                .backend
                .read_command_blocks(
                    session_id.clone(),
                    DEFAULT_COMMAND_BLOCKS_LIMIT,
                    DEFAULT_BLOCK_MAX_OUTPUT_BYTES,
                )
                .await
            {
                Ok(resp) => resp,
                Err(err) => return jsonrpc_error(req_id, JSONRPC_INVALID_PARAMS, &err.to_string()),
            };
            let target_block = blocks_resp
                .blocks
                .iter()
                .rev()
                .find(|b| b.exit_code.is_some_and(|code| code != 0))
                .or_else(|| blocks_resp.blocks.last());

            let Some(block) = target_block else {
                return jsonrpc_error(
                    req_id,
                    JSONRPC_INVALID_PARAMS,
                    &format!("session '{session_id}' has no recorded command blocks"),
                );
            };
            let token = ctx
                .active_token
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let cmd = redact_sensitive_text_with_secret(&block.command, Some(&token)).text;
            let output = redact_sensitive_text_with_secret(&block.output, Some(&token)).text;
            let cwd = block.cwd.as_deref().unwrap_or("unknown");
            let status_desc = block
                .exit_code
                .map_or_else(|| block.status.clone(), |c| format!("exit code {c}"));

            let text = format!(
                "Diagnose command failure in session '{session_id}'.\nCommand: `{cmd}`\nWorking directory: {cwd}\nStatus: {status_desc}\n\nRedacted command output:\n```\n{output}\n```\n\nExplain why this command failed and provide safe remediation steps."
            );
            jsonrpc_result(
                req_id,
                json!({
                    "description": format!("Failed command diagnosis for session {session_id}"),
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": text
                        }
                    }]
                }),
            )
        }
        _ => {
            if let Some(note_id) = name.strip_prefix("runbook/")
                && !note_id.is_empty()
            {
                if !ctx.backend.is_notes_enabled().await {
                    return jsonrpc_error(
                        req_id,
                        JSONRPC_INVALID_PARAMS,
                        "Runbook notes are disabled in Shellune settings",
                    );
                }
                let detail = match ctx.backend.get_note(note_id.to_owned()).await {
                    Ok(note) => note,
                    Err(McpBackendError::HostNotAuthorized {
                        host_id,
                        session_id,
                    }) => {
                        return host_not_authorized_response(
                            &req_id,
                            &McpBackendError::HostNotAuthorized {
                                host_id,
                                session_id,
                            },
                            caller,
                            "prompts/get",
                            &format!("runbook/{note_id}"),
                            ctx,
                        );
                    }
                    Err(err) => {
                        return jsonrpc_error(req_id, JSONRPC_INVALID_PARAMS, &err.to_string());
                    }
                };
                if let Some(refusal) = refuse_unauthorized_note_scope(
                    &req_id,
                    &detail.scope,
                    caller,
                    "prompts/get",
                    &format!("runbook/{note_id}"),
                    ctx,
                )
                .await
                {
                    return refusal;
                }
                let specs = extract_template_var_specs(&detail.body);
                let mut values = HashMap::new();
                for spec in specs {
                    if let Some(provided) = arguments.get(&spec.name).and_then(Value::as_str) {
                        values.insert(spec.name, provided.to_owned());
                    } else if let Some(default_val) = spec.default {
                        values.insert(spec.name, default_val);
                    } else {
                        return jsonrpc_error(
                            req_id,
                            JSONRPC_INVALID_PARAMS,
                            &format!("missing required Runbook prompt argument '{}'", spec.name),
                        );
                    }
                }
                let rendered = substitute_template_vars(&detail.body, &values);
                return jsonrpc_result(
                    req_id,
                    json!({
                        "description": format!("Runbook: {}", detail.title),
                        "messages": [{
                            "role": "user",
                            "content": {
                                "type": "text",
                                "text": format!("# {}\n\n{rendered}", detail.title)
                            }
                        }]
                    }),
                );
            }

            jsonrpc_error(
                req_id,
                JSONRPC_INVALID_PARAMS,
                &format!("unknown prompt '{name}'"),
            )
        }
    }
}

pub(crate) fn jsonrpc_result(id: Value, result: Value) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("jsonrpc".into(), Value::from("2.0")),
        ("id".into(), id),
        ("result".into(), result),
    ]))
}

pub(crate) fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}
