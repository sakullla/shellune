//! MCP Streamable HTTP JSON-RPC 2.0 session and method dispatcher (R7, R8).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use shellune_core::SecretString;
use tokio::sync::watch;
use uuid::Uuid;

use crate::approval::{ApprovalGate, McpCallerInfo};
use crate::audit::McpAuditObserver;
use crate::backend::McpBackend;
use crate::tools::{ToolCallOutcome, dispatch_tool_call, tool_catalog};

/// Preferred MCP protocol version advertised by this server.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// MCP protocol versions accepted during `initialize` negotiation.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Server instructions included in `initialize` responses.
const SERVER_INSTRUCTIONS: &str = "Shellune local MCP server. Read-only tools return desensitized metadata and bounded terminal output. Write and command execution tools require explicit per-call human approval in the Shellune window.";

/// Maximum concurrent MCP sessions retained in memory before evicting the oldest.
const MAX_SESSIONS: usize = 128;

// Standard JSON-RPC 2.0 error codes.
const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

#[derive(Clone, Debug)]
pub(crate) struct SessionRecord {
    pub(crate) id: String,
    pub(crate) client_name: String,
    pub(crate) client_version: Option<String>,
    pub(crate) initialized: bool,
    pub(crate) created_at: Instant,
    pub(crate) closed_tx: watch::Sender<bool>,
}

/// Active MCP session table keyed by `Mcp-Session-Id`.
#[derive(Default)]
pub(crate) struct SessionStore {
    sessions: Mutex<HashMap<String, SessionRecord>>,
}

impl SessionStore {
    pub(crate) fn create(
        &self,
        client_name: String,
        client_version: Option<String>,
    ) -> SessionRecord {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_SESSIONS
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, rec)| rec.created_at)
                .map(|(id, _)| id.clone())
            && let Some(evicted) = guard.remove(&oldest_id)
        {
            let _ = evicted.closed_tx.send(true);
        }

        let id = Uuid::new_v4().to_string();
        let (closed_tx, _) = watch::channel(false);
        let record = SessionRecord {
            id: id.clone(),
            client_name,
            client_version,
            initialized: false,
            created_at: Instant::now(),
            closed_tx,
        };
        guard.insert(id, record.clone());
        record
    }

    pub(crate) fn get(&self, session_id: &str) -> Option<SessionRecord> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(session_id).cloned()
    }

    pub(crate) fn mark_initialized(&self, session_id: &str) -> bool {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(record) = guard.get_mut(session_id) {
            record.initialized = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn subscribe_closed(&self, session_id: &str) -> Option<watch::Receiver<bool>> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(session_id)
            .map(|record| record.closed_tx.subscribe())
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
    },
    /// Request contained only notifications/responses -> HTTP 202 Accepted.
    Accepted { session_id: Option<String> },
    /// Malformed JSON -> HTTP 400 with JSON-RPC parse error.
    BadJson(Value),
    /// Non-initialize request omitted `Mcp-Session-Id` -> HTTP 400.
    MissingSessionId,
    /// Unknown or terminated `Mcp-Session-Id` -> HTTP 404.
    UnknownSessionId,
}

pub(crate) struct DispatchContext {
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) backend: Arc<dyn McpBackend>,
    pub(crate) approval_gate: Arc<dyn ApprovalGate>,
    pub(crate) approval_timeout: Duration,
    pub(crate) audit_observer: Option<McpAuditObserver>,
    pub(crate) active_token: Arc<RwLock<SecretString>>,
}

/// Handles one `POST /mcp` JSON-RPC payload (single message or batch array).
pub(crate) async fn handle_post_jsonrpc(
    body_bytes: Vec<u8>,
    header_session_id: Option<&str>,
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
            handle_single_message(parsed, header_session_id, ctx, shutdown_rx).await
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
                };
            }
            let mut active_session_id = header_session_id.map(str::to_owned);
            let mut responses = Vec::new();
            for item in items {
                match handle_single_message(item, active_session_id.as_deref(), ctx, shutdown_rx)
                    .await
                {
                    PostOutcome::JsonResponse { body, session_id } => {
                        if let Some(sid) = session_id {
                            active_session_id = Some(sid);
                        }
                        responses.push(body);
                    }
                    PostOutcome::Accepted { session_id } => {
                        if let Some(sid) = session_id {
                            active_session_id = Some(sid);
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
                }
            } else {
                PostOutcome::JsonResponse {
                    body: Value::Array(responses),
                    session_id: active_session_id,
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
        },
    }
}

#[allow(clippy::too_many_lines)]
async fn handle_single_message(
    msg: Value,
    header_session_id: Option<&str>,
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
        };
    }

    let id = obj.remove("id");
    let mut params = obj.remove("params").unwrap_or(Value::Null);
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A JSON-RPC response from the client (result/error without method) is accepted silently.
        if obj.contains_key("result") || obj.contains_key("error") {
            return PostOutcome::Accepted {
                session_id: header_session_id.map(str::to_owned),
            };
        }
        return PostOutcome::JsonResponse {
            body: jsonrpc_error(
                id.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: missing method",
            ),
            session_id: header_session_id.map(str::to_owned),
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

        let session = ctx.sessions.create(client_name, client_version);
        let result = json!({
            "protocolVersion": negotiated_version,
            "capabilities": {
                "tools": {
                    "listChanged": false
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
        };
    }

    // All non-initialize calls must present an active `Mcp-Session-Id`.
    let Some(sid) = header_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return PostOutcome::MissingSessionId;
    };
    let Some(session) = ctx.sessions.get(sid) else {
        return PostOutcome::UnknownSessionId;
    };

    // Notifications (no `id`) never produce a JSON-RPC response body.
    let Some(req_id) = id else {
        if method == "notifications/initialized" {
            ctx.sessions.mark_initialized(&session.id);
        }
        return PostOutcome::Accepted {
            session_id: Some(session.id),
        };
    };

    match method {
        "ping" => PostOutcome::JsonResponse {
            body: jsonrpc_result(req_id, json!({})),
            session_id: Some(session.id),
        },
        "tools/list" => {
            let tools = tool_catalog();
            PostOutcome::JsonResponse {
                body: jsonrpc_result(req_id, json!({ "tools": tools })),
                session_id: Some(session.id),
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
                };
            };

            let mut session_closed_rx = session.closed_tx.subscribe();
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
                ctx.approval_timeout,
                ctx.audit_observer.as_deref(),
                &ctx.active_token,
                shutdown_rx,
                &mut session_closed_rx,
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
            }
        }
        _ => PostOutcome::JsonResponse {
            body: jsonrpc_error(
                req_id,
                JSONRPC_METHOD_NOT_FOUND,
                &format!("Method not found: '{method}'"),
            ),
            session_id: Some(session.id),
        },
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
