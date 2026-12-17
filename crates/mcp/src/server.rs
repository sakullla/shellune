//! Loopback-only (`127.0.0.1`) MCP Streamable HTTP server on `tokio` (R7, R8, R10).
//!
//! Enforces:
//! * strict IPv4 loopback bind (`127.0.0.1` only; rejects `0.0.0.0` or LAN/IPv6 addresses);
//! * anti-DNS-rebinding `Origin` and `Host` header validation (`403 Forbidden`);
//! * constant-time `Authorization: Bearer <token>` verification (`401 Unauthorized`);
//! * MCP Streamable HTTP (`POST`, `GET` SSE, `DELETE` on `/mcp` with `Mcp-Session-Id`);
//! * live Bearer Token rotation (invalidates old token immediately and drops old SSE streams);
//! * immediate shutdown that releases the port, drops SSE streams, and cancels pending approvals.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use shellune_core::SecretString;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::approval::{ApprovalGate, McpToolPolicy};
use crate::audit::McpAuditObserver;
use crate::backend::McpBackend;
use crate::error::McpServerError;
use crate::protocol::{
    ActiveMcpSession, DispatchContext, PostOutcome, SessionStore, handle_post_jsonrpc,
    is_supported_protocol_version,
};
use crate::security::{
    generate_token, is_allowed_host_header, is_allowed_origin, validate_loopback_bind,
    verify_bearer_header,
};
use crate::tools::DEFAULT_APPROVAL_TIMEOUT;

/// MCP Streamable HTTP endpoint path.
pub const MCP_ENDPOINT_PATH: &str = "/mcp";

/// Maximum HTTP request header block size (32 KiB).
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;

/// Maximum number of HTTP headers accepted per request.
const MAX_HTTP_HEADERS: usize = 64;

/// Maximum chunked-encoding size/trailer line size (4 KiB).
const MAX_CHUNK_LINE_BYTES: usize = 4 * 1024;

/// Maximum number of chunked trailing header lines accepted.
const MAX_CHUNK_TRAILERS: usize = 64;

/// Maximum HTTP request body size (1 MiB).
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;

/// Per-request HTTP header/body read timeout.
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Keep-alive idle timeout waiting for the next HTTP/1.1 request on a reused socket.
const KEEP_ALIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a closing connection keeps reading what the client already sent, so
/// the response written just before the close is not discarded by a reset.
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Interval for SSE heartbeat comments on `GET /mcp`.
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Configuration for [`McpServer`].
#[derive(Clone)]
pub struct McpServerConfig {
    /// Socket address to bind. Must be `127.0.0.1:<port>` (`0` selects a free port).
    pub bind_addr: SocketAddr,
    /// Timeout waiting for human approval in the Shellune window on write/exec tools.
    pub approval_timeout: Duration,
    /// Optional observer notified with a bounded, secret-free [`crate::McpAuditEvent`]
    /// after every `tools/call` invocation (R7, R9).
    pub audit_observer: Option<McpAuditObserver>,
    /// Shared tool policy consulted before every approval prompt (R4). `None`
    /// starts the server with its own default policy, reachable through
    /// [`McpServer::tool_policy`].
    pub tool_policy: Option<McpToolPolicy>,
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("approval_timeout", &self.approval_timeout)
            .field("has_audit_observer", &self.audit_observer.is_some())
            .field("tool_policy", &self.tool_policy)
            .finish()
    }
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self::localhost(0)
    }
}

impl McpServerConfig {
    /// Creates a loopback configuration bound to `127.0.0.1:<port>` (`0` for ephemeral).
    #[must_use]
    pub const fn localhost(port: u16) -> Self {
        Self {
            bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            audit_observer: None,
            tool_policy: None,
        }
    }

    /// Creates a configuration with an explicit socket address (validated on start).
    #[must_use]
    pub const fn with_bind_addr(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            audit_observer: None,
            tool_policy: None,
        }
    }

    /// Overrides the interactive approval wait timeout.
    #[must_use]
    pub fn with_approval_timeout(mut self, timeout: Duration) -> Self {
        self.approval_timeout = timeout;
        self
    }

    /// Attaches an optional observer receiving a bounded, secret-free
    /// [`crate::McpAuditEvent`] for every MCP tool invocation (R7, R9).
    #[must_use]
    pub fn with_audit_observer(mut self, observer: McpAuditObserver) -> Self {
        self.audit_observer = Some(observer);
        self
    }

    /// Shares `policy` with the server so that later [`McpToolPolicy::set`] calls
    /// apply to the next tool call without a restart (R4).
    #[must_use]
    pub fn with_tool_policy(mut self, policy: McpToolPolicy) -> Self {
        self.tool_policy = Some(policy);
        self
    }
}

struct ServerState {
    token: Arc<RwLock<SecretString>>,
    token_epoch_tx: watch::Sender<u64>,
    notify_tx: broadcast::Sender<Value>,
    dispatch: DispatchContext,
}

impl ServerState {
    fn verify_token(&self, header: Option<&str>) -> bool {
        let guard = self
            .token
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        verify_bearer_header(header, &guard)
    }

    fn rotate_token(&self, new_token: SecretString) -> Result<(), McpServerError> {
        if new_token.expose().trim().is_empty() {
            return Err(McpServerError::EmptyToken);
        }
        {
            let mut guard = self
                .token
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = new_token;
        }
        self.dispatch.sessions.close_all();
        let next = self.token_epoch_tx.borrow().wrapping_add(1);
        let _ = self.token_epoch_tx.send(next);
        Ok(())
    }

    fn broadcast_notification(&self, method: &str) {
        let _ = self.notify_tx.send(json!({
            "jsonrpc": "2.0",
            "method": method
        }));
    }
}

/// Running local loopback MCP Streamable HTTP server (R7, R8).
///
/// Dropping [`McpServer`] immediately triggers shutdown; calling
/// [`McpServer::shutdown`] additionally awaits listener teardown so the TCP
/// port is guaranteed free upon return.
pub struct McpServer {
    local_addr: SocketAddr,
    state: Arc<ServerState>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
}

impl McpServer {
    /// Starts the local MCP Streamable HTTP server strictly on `127.0.0.1`.
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError::NonLoopbackBind`] for any non-`127.0.0.1`
    /// address, [`McpServerError::EmptyToken`] if `token` is blank,
    /// [`McpServerError::PortInUse`] if the chosen port is occupied, or
    /// [`McpServerError::BindFailed`] on other bind failures.
    pub async fn start(
        config: McpServerConfig,
        token: SecretString,
        backend: Arc<dyn McpBackend>,
        approval_gate: Arc<dyn ApprovalGate>,
    ) -> Result<Self, McpServerError> {
        let bind_addr = validate_loopback_bind(config.bind_addr)?;
        if token.expose().trim().is_empty() {
            return Err(McpServerError::EmptyToken);
        }

        let listener = TcpListener::bind(bind_addr).await.map_err(|error| {
            if error.kind() == ErrorKind::AddrInUse {
                McpServerError::PortInUse {
                    port: bind_addr.port(),
                }
            } else {
                McpServerError::BindFailed {
                    addr: bind_addr,
                    reason: error.to_string(),
                }
            }
        })?;
        let local_addr = listener
            .local_addr()
            .map_err(|error| McpServerError::BindFailed {
                addr: bind_addr,
                reason: error.to_string(),
            })?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (token_epoch_tx, _) = watch::channel(0u64);
        let (notify_tx, _) = broadcast::channel(64);
        let active_token = Arc::new(RwLock::new(token));
        let state = Arc::new(ServerState {
            token: Arc::clone(&active_token),
            token_epoch_tx: token_epoch_tx.clone(),
            notify_tx,
            dispatch: DispatchContext {
                sessions: Arc::new(SessionStore::default()),
                in_flight: Arc::new(Mutex::new(HashMap::new())),
                backend,
                approval_gate,
                approval_timeout: Arc::new(RwLock::new(config.approval_timeout)),
                audit_observer: config.audit_observer,
                tool_policy: config.tool_policy.unwrap_or_default(),
                active_token,
                token_epoch_tx,
            },
        });

        let accept_state = Arc::clone(&state);
        let accept_task = tokio::spawn(async move {
            run_accept_loop(listener, accept_state, shutdown_rx).await;
        });

        Ok(Self {
            local_addr,
            state,
            shutdown_tx,
            accept_task: Some(accept_task),
        })
    }

    /// Actual bound loopback socket address (resolving ephemeral port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Bound TCP port on `127.0.0.1`.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Full Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    #[must_use]
    pub fn endpoint_url(&self) -> String {
        format!("http://{}{MCP_ENDPOINT_PATH}", self.local_addr)
    }

    /// Atomically replaces the active Bearer Token without restarting the listener (R7).
    ///
    /// Requests carrying the previous token fail with `401 Unauthorized`
    /// immediately, and open `GET /mcp` SSE streams authenticated under the old
    /// token are closed.
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError::EmptyToken`] if `new_token` is blank.
    pub fn rotate_token(&self, new_token: SecretString) -> Result<(), McpServerError> {
        self.state.rotate_token(new_token)
    }

    /// Generates a new cryptographically random Bearer Token, activates it live,
    /// closes all existing sessions, cancels pending approvals, and returns the new token.
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError::RandomUnavailable`] if OS entropy fails.
    pub fn rotate_random_token(&self) -> Result<SecretString, McpServerError> {
        let token = generate_token()?;
        self.rotate_token(token.clone())?;
        Ok(token)
    }

    /// Returns a snapshot of all currently active connected MCP sessions sorted
    /// by most recent activity first (R9).
    #[must_use]
    pub fn active_sessions(&self) -> Vec<ActiveMcpSession> {
        self.state.dispatch.sessions.active_sessions()
    }

    /// Immediately revokes one active MCP session, closing its SSE stream and
    /// cancelling any pending approvals associated with it (R9).
    #[must_use]
    pub fn revoke_session(&self, session_id: &str) -> bool {
        self.state.dispatch.sessions.remove(session_id)
    }

    /// The shared tool policy this server consults before every approval prompt (R4).
    #[must_use]
    pub fn tool_policy(&self) -> McpToolPolicy {
        self.state.dispatch.tool_policy.clone()
    }

    /// Replaces the tool policy live; the next tool call uses it (R4).
    pub fn set_tool_policy(&self, policy: shellune_core::tool_policy::ToolPolicy) {
        self.state.dispatch.tool_policy.set(policy);
    }

    /// Updates the interactive approval timeout live without restarting the listener (R8).
    pub fn set_approval_timeout(&self, timeout: Duration) {
        let mut guard = self
            .state
            .dispatch
            .approval_timeout
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = timeout;
    }

    /// Broadcasts `notifications/tools/list_changed` to all open SSE streams (R7).
    pub fn notify_tools_list_changed(&self) {
        self.state
            .broadcast_notification("notifications/tools/list_changed");
    }

    /// Broadcasts `notifications/resources/list_changed` to all open SSE streams (R7).
    pub fn notify_resources_list_changed(&self) {
        self.state
            .broadcast_notification("notifications/resources/list_changed");
    }

    /// Broadcasts `notifications/prompts/list_changed` to all open SSE streams (R7).
    pub fn notify_prompts_list_changed(&self) {
        self.state
            .broadcast_notification("notifications/prompts/list_changed");
    }

    /// Signals immediate shutdown without awaiting the accept task.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.state.dispatch.sessions.close_all();
    }

    /// Stops accepting connections, closes active SSE streams, cancels pending
    /// approval waits, and awaits listener teardown so the port is released (R1, R7).
    pub async fn shutdown(mut self) {
        self.trigger_shutdown();
        if let Some(handle) = self.accept_task.take() {
            let _ = handle.await;
        }
    }

    /// Starts the local MCP server on a dedicated background Tokio runtime owned
    /// by the returned [`McpServerHandle`].
    ///
    /// Designed for callers without an ambient Tokio runtime (such as GPUI's
    /// application shell). Dropping or calling [`McpServerHandle::stop`]
    /// immediately stops listening, drops SSE streams, and cancels pending approvals.
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError`] if validation, runtime creation, or loopback
    /// TCP binding fails.
    pub fn start_owned(
        config: McpServerConfig,
        token: SecretString,
        backend: Arc<dyn McpBackend>,
        approval_gate: Arc<dyn ApprovalGate>,
    ) -> Result<McpServerHandle, McpServerError> {
        let bind_addr = validate_loopback_bind(config.bind_addr)?;
        if token.expose().trim().is_empty() {
            return Err(McpServerError::EmptyToken);
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("shellune-mcp")
            .enable_all()
            .build()
            .map_err(|error| McpServerError::BindFailed {
                addr: bind_addr,
                reason: format!("could not start background runtime: {error}"),
            })?;

        let server = match runtime.block_on(Self::start(config, token, backend, approval_gate)) {
            Ok(server) => server,
            Err(error) => {
                runtime.shutdown_background();
                return Err(error);
            }
        };

        Ok(McpServerHandle {
            server: Some(server),
            runtime: Some(runtime),
        })
    }
}

/// Synchronous handle owning both a running [`McpServer`] and its dedicated
/// background Tokio runtime (for GPUI / non-Tokio callers, R1, R7).
pub struct McpServerHandle {
    server: Option<McpServer>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl McpServerHandle {
    /// Actual bound loopback socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .local_addr()
    }

    /// Bound TCP port on `127.0.0.1`.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.local_addr().port()
    }

    /// Full Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    #[must_use]
    pub fn endpoint_url(&self) -> String {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .endpoint_url()
    }

    /// Atomically rotates the active Bearer Token without restarting the server (R7).
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError::EmptyToken`] if `new_token` is blank.
    pub fn rotate_token(&self, new_token: SecretString) -> Result<(), McpServerError> {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .rotate_token(new_token)
    }

    /// Generates and activates a fresh random Bearer Token live (R7).
    ///
    /// # Errors
    ///
    /// Returns [`McpServerError::RandomUnavailable`] if OS entropy fails.
    pub fn rotate_random_token(&self) -> Result<SecretString, McpServerError> {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .rotate_random_token()
    }

    /// Returns a snapshot of all currently active connected MCP sessions sorted
    /// by most recent activity first (R9).
    #[must_use]
    pub fn active_sessions(&self) -> Vec<ActiveMcpSession> {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .active_sessions()
    }

    /// Immediately revokes one active MCP session, closing its SSE stream and
    /// cancelling any pending approvals associated with it (R9).
    #[must_use]
    pub fn revoke_session(&self, session_id: &str) -> bool {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .revoke_session(session_id)
    }

    /// The shared tool policy the server consults before every approval prompt (R4).
    #[must_use]
    pub fn tool_policy(&self) -> McpToolPolicy {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .tool_policy()
    }

    /// Replaces the tool policy live; the next tool call uses it (R4).
    pub fn set_tool_policy(&self, policy: shellune_core::tool_policy::ToolPolicy) {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .set_tool_policy(policy);
    }

    /// Updates the interactive approval timeout live without restarting the listener (R8).
    pub fn set_approval_timeout(&self, timeout: Duration) {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .set_approval_timeout(timeout);
    }

    /// Broadcasts `notifications/tools/list_changed` to all open SSE streams (R7).
    pub fn notify_tools_list_changed(&self) {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .notify_tools_list_changed();
    }

    /// Broadcasts `notifications/resources/list_changed` to all open SSE streams (R7).
    pub fn notify_resources_list_changed(&self) {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .notify_resources_list_changed();
    }

    /// Broadcasts `notifications/prompts/list_changed` to all open SSE streams (R7).
    pub fn notify_prompts_list_changed(&self) {
        self.server
            .as_ref()
            .expect("server present while handle is alive")
            .notify_prompts_list_changed();
    }

    /// Stops listening immediately, cancels pending approvals, releases the
    /// loopback port, and tears down the background runtime (R1, R7).
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        let server = self.server.take();
        let runtime = self.runtime.take();
        match (server, runtime) {
            (Some(server), Some(runtime)) => {
                server.trigger_shutdown();
                if tokio::runtime::Handle::try_current().is_ok() {
                    drop(server);
                    runtime.shutdown_background();
                } else {
                    runtime.block_on(server.shutdown());
                    runtime.shutdown_timeout(Duration::from_millis(250));
                }
            }
            (Some(server), None) => {
                server.trigger_shutdown();
                drop(server);
            }
            (None, Some(runtime)) => {
                runtime.shutdown_background();
            }
            (None, None) => {}
        }
    }
}

impl Drop for McpServerHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.trigger_shutdown();
        if let Some(handle) = self.accept_task.take() {
            handle.abort();
        }
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    state: Arc<ServerState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use std::future::Future as _;
    use std::task::Poll;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        enum AcceptEvent {
            Shutdown,
            Accepted(std::io::Result<(TcpStream, SocketAddr)>),
        }
        let event = {
            let mut shutdown_fut = std::pin::pin!(shutdown_rx.changed());
            let mut accept_fut = std::pin::pin!(listener.accept());
            std::future::poll_fn(|cx| {
                if shutdown_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(AcceptEvent::Shutdown);
                }
                if let Poll::Ready(res) = accept_fut.as_mut().poll(cx) {
                    return Poll::Ready(AcceptEvent::Accepted(res));
                }
                Poll::Pending
            })
            .await
        };
        match event {
            AcceptEvent::Shutdown => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            AcceptEvent::Accepted(accepted) => {
                let Ok((stream, _peer)) = accepted else {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let conn_state = Arc::clone(&state);
                let conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    handle_connection(stream, conn_state, conn_shutdown).await;
                });
            }
        }
    }
    drop(listener);
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    http_1_0: bool,
    headers: HashMap<String, String>,
}

impl ParsedHttpRequest {
    fn header(&self, name_lower: &str) -> Option<&str> {
        self.headers.get(name_lower).map(String::as_str)
    }

    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }

    fn wants_close(&self) -> bool {
        self.http_1_0
            || self
                .header("connection")
                .is_some_and(|v| v.to_ascii_lowercase().contains("close"))
    }
}

enum ReadRequestError {
    Eof,
    BadRequest(&'static str),
    HeadersTooLarge,
    Timeout,
}

#[allow(clippy::too_many_lines)]
async fn handle_connection(
    stream: TcpStream,
    state: Arc<ServerState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut reader = BufReader::new(stream);
    let mut is_first_request = true;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let timeout = if is_first_request {
            HTTP_READ_TIMEOUT
        } else {
            KEEP_ALIVE_IDLE_TIMEOUT
        };
        is_first_request = false;

        let parsed = {
            use std::future::Future as _;
            use std::task::Poll;

            let mut shutdown_fut = std::pin::pin!(shutdown_rx.changed());
            let mut head_fut = std::pin::pin!(read_http_head(&mut reader, timeout));
            std::future::poll_fn(|cx| {
                if shutdown_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(None);
                }
                if let Poll::Ready(res) = head_fut.as_mut().poll(cx) {
                    return Poll::Ready(Some(res));
                }
                Poll::Pending
            })
            .await
        };
        let Some(parsed) = parsed else {
            break;
        };

        let req = match parsed {
            Ok(req) => req,
            Err(ReadRequestError::Eof | ReadRequestError::Timeout) => break,
            Err(ReadRequestError::HeadersTooLarge) => {
                let _ = write_json_response(
                    reader.get_mut(),
                    431,
                    "Request Header Fields Too Large",
                    &[("Connection", "close")],
                    br#"{"error":"request headers too large"}"#,
                )
                .await;
                break;
            }
            Err(ReadRequestError::BadRequest(msg)) => {
                let body = format!(r#"{{"error":"{msg}"}}"#);
                let _ = write_json_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    &[("Connection", "close")],
                    body.as_bytes(),
                )
                .await;
                break;
            }
        };

        // 1. Anti-DNS-rebinding Origin & Host validation (R7) -> 403 Forbidden.
        if !is_allowed_origin(req.header("origin")) {
            let _ = write_json_response(
                reader.get_mut(),
                403,
                "Forbidden",
                &[("Connection", "close")],
                br#"{"error":"forbidden_origin","message":"Origin header is not an allowed loopback origin."}"#,
            )
            .await;
            break;
        }
        if !is_allowed_host_header(req.header("host")) {
            let _ = write_json_response(
                reader.get_mut(),
                403,
                "Forbidden",
                &[("Connection", "close")],
                br#"{"error":"forbidden_host","message":"Host header is not an allowed loopback host."}"#,
            )
            .await;
            break;
        }

        // 2. Constant-time Bearer Token authentication (R7) -> 401 Unauthorized.
        if !state.verify_token(req.header("authorization")) {
            let _ = write_json_response(
                reader.get_mut(),
                401,
                "Unauthorized",
                &[
                    ("WWW-Authenticate", r#"Bearer realm="shellune-mcp""#),
                    ("Connection", "close"),
                ],
                br#"{"error":"unauthorized","message":"Missing or invalid Bearer Token."}"#,
            )
            .await;
            break;
        }

        // 3. Route path check (`/mcp`). Always close on 404 to avoid keep-alive
        // desynchronization when a request carried an unread body.
        if req.path() != MCP_ENDPOINT_PATH && req.path() != "/mcp/" {
            let _ = write_json_response(
                reader.get_mut(),
                404,
                "Not Found",
                &[("Connection", "close")],
                br#"{"error":"not_found","message":"MCP endpoint is served at /mcp."}"#,
            )
            .await;
            break;
        }

        // 4. Optional `MCP-Protocol-Version` header validation (MCP 2025-06-18).
        let proto_header = req
            .header("mcp-protocol-version")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(proto) = proto_header
            && !is_supported_protocol_version(proto)
        {
            let _ = write_json_response(
                reader.get_mut(),
                400,
                "Bad Request",
                &[("Connection", "close")],
                br#"{"error":"unsupported_protocol_version","message":"Unsupported MCP-Protocol-Version header."}"#,
            )
            .await;
            break;
        }

        let should_close = req.wants_close();
        let conn_header = if should_close { "close" } else { "keep-alive" };

        match req.method.as_str() {
            "POST" => {
                let body = match read_http_body(&mut reader, &req, &mut shutdown_rx).await {
                    Ok(bytes) => bytes,
                    Err(BodyReadError::TooLarge) => {
                        let _ = write_json_response(
                            reader.get_mut(),
                            413,
                            "Payload Too Large",
                            &[("Connection", "close")],
                            br#"{"error":"payload_too_large"}"#,
                        )
                        .await;
                        break;
                    }
                    Err(BodyReadError::BadRequest(msg)) => {
                        let payload = format!(r#"{{"error":"{msg}"}}"#);
                        let _ = write_json_response(
                            reader.get_mut(),
                            400,
                            "Bad Request",
                            &[("Connection", "close")],
                            payload.as_bytes(),
                        )
                        .await;
                        break;
                    }
                    Err(BodyReadError::Io | BodyReadError::Shutdown) => break,
                };

                let session_header = req.header("mcp-session-id");
                let outcome = handle_post_jsonrpc(
                    body,
                    session_header,
                    proto_header,
                    &state.dispatch,
                    &mut shutdown_rx,
                )
                .await;

                let write_res = match outcome {
                    PostOutcome::JsonResponse {
                        body,
                        session_id,
                        protocol_version,
                    } => {
                        let mut extra: Vec<(&str, &str)> = vec![("Connection", conn_header)];
                        if let Some(sid) = session_id.as_deref() {
                            extra.push(("Mcp-Session-Id", sid));
                        }
                        if let Some(proto) = protocol_version.as_deref() {
                            extra.push(("MCP-Protocol-Version", proto));
                        }
                        if prefers_only_sse(req.header("accept")) {
                            let mut sse = b"event: message\ndata: ".to_vec();
                            serde_json::to_writer(&mut sse, &body).expect("JSON value writes to Vec");
                            sse.extend_from_slice(b"\n\n");
                            write_raw_response(
                                reader.get_mut(),
                                200,
                                "OK",
                                "text/event-stream; charset=utf-8",
                                &extra,
                                &sse,
                            )
                            .await
                        } else {
                            let json_bytes = serde_json::to_vec(&body).unwrap_or_default();
                            write_json_response(
                                reader.get_mut(),
                                200,
                                "OK",
                                &extra,
                                &json_bytes,
                            )
                            .await
                        }
                    }
                    PostOutcome::Accepted {
                        session_id,
                        protocol_version,
                    } => {
                        let mut extra: Vec<(&str, &str)> = vec![("Connection", conn_header)];
                        if let Some(sid) = session_id.as_deref() {
                            extra.push(("Mcp-Session-Id", sid));
                        }
                        if let Some(proto) = protocol_version.as_deref() {
                            extra.push(("MCP-Protocol-Version", proto));
                        }
                        write_empty_response(reader.get_mut(), 202, "Accepted", &extra).await
                    }
                    PostOutcome::BadJson(err_value) => {
                        let json_bytes = serde_json::to_vec(&err_value).unwrap_or_default();
                        write_json_response(
                            reader.get_mut(),
                            400,
                            "Bad Request",
                            &[("Connection", conn_header)],
                            &json_bytes,
                        )
                        .await
                    }
                    PostOutcome::MissingSessionId => {
                        write_json_response(
                            reader.get_mut(),
                            400,
                            "Bad Request",
                            &[("Connection", conn_header)],
                            br#"{"error":"missing_session_id","message":"Mcp-Session-Id header is required after initialize."}"#,
                        )
                        .await
                    }
                    PostOutcome::UnknownSessionId => {
                        write_json_response(
                            reader.get_mut(),
                            404,
                            "Not Found",
                            &[("Connection", conn_header)],
                            br#"{"error":"unknown_session_id","message":"Unknown or terminated MCP session."}"#,
                        )
                        .await
                    }
                };

                if write_res.is_err() || should_close {
                    break;
                }
            }
            "GET" => {
                let Some(sid) = req
                    .header("mcp-session-id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    let _ = write_json_response(
                        reader.get_mut(),
                        400,
                        "Bad Request",
                        &[("Connection", "close")],
                        br#"{"error":"missing_session_id","message":"GET /mcp requires an active Mcp-Session-Id header."}"#,
                    )
                    .await;
                    break;
                };
                if let Some(accept) = req.header("accept") {
                    let lower = accept.to_ascii_lowercase();
                    if !lower.contains("text/event-stream") && !lower.contains("*/*") {
                        let _ = write_json_response(
                            reader.get_mut(),
                            406,
                            "Not Acceptable",
                            &[("Connection", "close")],
                            br#"{"error":"not_acceptable","message":"GET /mcp serves text/event-stream."}"#,
                        )
                        .await;
                        break;
                    }
                }
                let Some(mut session_closed_rx) = state.dispatch.sessions.subscribe_closed(sid)
                else {
                    let _ = write_json_response(
                        reader.get_mut(),
                        404,
                        "Not Found",
                        &[("Connection", "close")],
                        br#"{"error":"unknown_session_id","message":"Unknown or terminated MCP session."}"#,
                    )
                    .await;
                    break;
                };

                let mut token_epoch_rx = state.token_epoch_tx.subscribe();
                let mut notify_rx = state.notify_tx.subscribe();
                serve_sse_stream(
                    reader.get_mut(),
                    sid,
                    &mut shutdown_rx,
                    &mut session_closed_rx,
                    &mut token_epoch_rx,
                    &mut notify_rx,
                )
                .await;
                // SSE stream always terminates the HTTP/1.1 connection upon closing.
                break;
            }
            "DELETE" => {
                let Some(sid) = req
                    .header("mcp-session-id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    let _ = write_json_response(
                        reader.get_mut(),
                        400,
                        "Bad Request",
                        &[("Connection", conn_header)],
                        br#"{"error":"missing_session_id","message":"DELETE /mcp requires Mcp-Session-Id."}"#,
                    )
                    .await;
                    if should_close {
                        break;
                    }
                    continue;
                };

                let write_res = if state.dispatch.sessions.remove(sid) {
                    write_json_response(
                        reader.get_mut(),
                        200,
                        "OK",
                        &[("Connection", conn_header)],
                        br#"{"closed":true}"#,
                    )
                    .await
                } else {
                    write_json_response(
                        reader.get_mut(),
                        404,
                        "Not Found",
                        &[("Connection", conn_header)],
                        br#"{"error":"unknown_session_id","message":"Unknown or terminated MCP session."}"#,
                    )
                    .await
                };
                if write_res.is_err() || should_close {
                    break;
                }
            }
            _ => {
                let _ = write_json_response(
                    reader.get_mut(),
                    405,
                    "Method Not Allowed",
                    &[("Allow", "POST, GET, DELETE"), ("Connection", "close")],
                    br#"{"error":"method_not_allowed","message":"Only POST, GET, and DELETE are supported on /mcp."}"#,
                )
                .await;
                break;
            }
        }
    }
    close_gracefully(&mut reader).await;
}

/// Ends the connection with a FIN instead of a reset.
///
/// A rejection (401, 403, 404, 405, ...) is written before the request body is
/// read. Closing a socket that still holds unread bytes makes Windows send a
/// reset, and a reset can discard the response the client has not read yet, so
/// the client would see "peer disconnected" instead of the status. Shutting the
/// write side first and draining what the client sent (bounded in time and bytes)
/// lets the response arrive whole.
async fn close_gracefully(reader: &mut BufReader<TcpStream>) {
    let _ = reader.get_mut().shutdown().await;
    let deadline = tokio::time::Instant::now() + CLOSE_DRAIN_TIMEOUT;
    let mut scratch = [0u8; 4096];
    let mut drained = 0usize;
    while drained < MAX_HTTP_BODY_BYTES {
        match tokio::time::timeout_at(deadline, reader.read(&mut scratch)).await {
            Ok(Ok(read)) if read > 0 => drained += read,
            _ => break,
        }
    }
}

async fn serve_sse_stream(
    stream: &mut TcpStream,
    session_id: &str,
    shutdown_rx: &mut watch::Receiver<bool>,
    session_closed_rx: &mut watch::Receiver<bool>,
    token_epoch_rx: &mut watch::Receiver<u64>,
    notify_rx: &mut broadcast::Receiver<Value>,
) {
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream; charset=utf-8\r\n\
         Cache-Control: no-cache\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Mcp-Session-Id: {session_id}\r\n\
         Connection: close\r\n\
         \r\n\
         : connected\n\n"
    );
    if stream.write_all(head.as_bytes()).await.is_err() || stream.flush().await.is_err() {
        return;
    }

    let mut heartbeat = tokio::time::interval(SSE_KEEPALIVE_INTERVAL);
    heartbeat.tick().await; // consume immediate first tick

    loop {
        use std::future::Future as _;
        use std::task::Poll;

        enum SseEvent {
            Stop,
            Heartbeat,
            Notify(Result<Value, broadcast::error::RecvError>),
        }
        let event = {
            let mut shutdown_fut = std::pin::pin!(shutdown_rx.changed());
            let mut closed_fut = std::pin::pin!(session_closed_rx.changed());
            let mut epoch_fut = std::pin::pin!(token_epoch_rx.changed());
            let mut notify_fut = std::pin::pin!(notify_rx.recv());
            let mut tick_fut = std::pin::pin!(heartbeat.tick());
            std::future::poll_fn(|cx| {
                if shutdown_fut.as_mut().poll(cx).is_ready()
                    || closed_fut.as_mut().poll(cx).is_ready()
                    || epoch_fut.as_mut().poll(cx).is_ready()
                {
                    return Poll::Ready(SseEvent::Stop);
                }
                if let Poll::Ready(msg) = notify_fut.as_mut().poll(cx) {
                    return Poll::Ready(SseEvent::Notify(msg));
                }
                if tick_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(SseEvent::Heartbeat);
                }
                Poll::Pending
            })
            .await
        };
        match event {
            SseEvent::Stop => break,
            SseEvent::Heartbeat => {
                if stream.write_all(b": keepalive\n\n").await.is_err()
                    || stream.flush().await.is_err()
                {
                    break;
                }
            }
            SseEvent::Notify(Ok(payload)) => {
                let mut frame = b"event: message\ndata: ".to_vec();
                if serde_json::to_writer(&mut frame, &payload).is_err() {
                    continue;
                }
                frame.extend_from_slice(b"\n\n");
                if stream.write_all(&frame).await.is_err() || stream.flush().await.is_err() {
                    break;
                }
            }
            SseEvent::Notify(Err(broadcast::error::RecvError::Lagged(_))) => {}
            SseEvent::Notify(Err(broadcast::error::RecvError::Closed)) => break,
        }
    }
}

enum BoundedLineError {
    Eof,
    TooLong,
    InvalidUtf8,
    Timeout,
}

async fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    timeout: Duration,
) -> Result<(String, usize), BoundedLineError> {
    let mut buf = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let now = tokio::time::Instant::now();
        let Some(remaining_time) = deadline.checked_duration_since(now) else {
            return Err(BoundedLineError::Timeout);
        };
        let available = tokio::time::timeout(remaining_time, reader.fill_buf())
            .await
            .map_err(|_| BoundedLineError::Timeout)?
            .map_err(|_| BoundedLineError::Eof)?;

        if available.is_empty() {
            if buf.is_empty() {
                return Err(BoundedLineError::Eof);
            }
            let len = buf.len();
            let line = String::from_utf8(buf).map_err(|_| BoundedLineError::InvalidUtf8)?;
            return Ok((line, len));
        }

        let remaining_cap = max_bytes.saturating_sub(buf.len());
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if take > remaining_cap {
                return Err(BoundedLineError::TooLong);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            let len = buf.len();
            let line = String::from_utf8(buf).map_err(|_| BoundedLineError::InvalidUtf8)?;
            return Ok((line, len));
        }

        if available.len() > remaining_cap {
            return Err(BoundedLineError::TooLong);
        }
        let chunk_len = available.len();
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
    }
}

async fn read_http_head(
    reader: &mut BufReader<TcpStream>,
    timeout: Duration,
) -> Result<ParsedHttpRequest, ReadRequestError> {
    let mut total_bytes = 0usize;

    let (request_line, n) = read_bounded_line(reader, MAX_HTTP_HEADER_BYTES, timeout)
        .await
        .map_err(|err| match err {
            BoundedLineError::Eof => ReadRequestError::Eof,
            BoundedLineError::TooLong => ReadRequestError::HeadersTooLarge,
            BoundedLineError::InvalidUtf8 => {
                ReadRequestError::BadRequest("invalid UTF-8 in request line")
            }
            BoundedLineError::Timeout => ReadRequestError::Timeout,
        })?;
    total_bytes += n;

    let trimmed = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split_whitespace();
    let Some(method) = parts.next() else {
        return Err(ReadRequestError::BadRequest("missing HTTP method"));
    };
    let Some(target) = parts.next() else {
        return Err(ReadRequestError::BadRequest("missing HTTP target"));
    };
    let Some(version) = parts.next() else {
        return Err(ReadRequestError::BadRequest("missing HTTP version"));
    };
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return Err(ReadRequestError::BadRequest(
            "unsupported HTTP request line",
        ));
    }

    let mut headers = HashMap::new();
    let mut header_count = 0usize;
    loop {
        let remaining_budget = MAX_HTTP_HEADER_BYTES.saturating_sub(total_bytes);
        if remaining_budget == 0 {
            return Err(ReadRequestError::HeadersTooLarge);
        }
        let (line, bytes) = read_bounded_line(reader, remaining_budget, HTTP_READ_TIMEOUT)
            .await
            .map_err(|err| match err {
                BoundedLineError::Eof => ReadRequestError::Eof,
                BoundedLineError::TooLong => ReadRequestError::HeadersTooLarge,
                BoundedLineError::InvalidUtf8 => {
                    ReadRequestError::BadRequest("invalid UTF-8 in HTTP header")
                }
                BoundedLineError::Timeout => ReadRequestError::Timeout,
            })?;
        total_bytes += bytes;

        let clean = line.trim_end_matches(['\r', '\n']);
        if clean.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HTTP_HEADERS {
            return Err(ReadRequestError::HeadersTooLarge);
        }
        let Some((name, value)) = clean.split_once(':') else {
            return Err(ReadRequestError::BadRequest("malformed HTTP header"));
        };
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err(ReadRequestError::BadRequest("empty HTTP header name"));
        }
        let val = value.trim().to_owned();
        headers
            .entry(key)
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(&val);
            })
            .or_insert(val);
    }

    Ok(ParsedHttpRequest {
        method: method.to_owned(),
        target: target.to_owned(),
        http_1_0: version == "HTTP/1.0",
        headers,
    })
}

enum BodyReadError {
    TooLarge,
    BadRequest(&'static str),
    Io,
    Shutdown,
}

async fn read_http_body(
    reader: &mut BufReader<TcpStream>,
    req: &ParsedHttpRequest,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<u8>, BodyReadError> {
    use std::future::Future as _;
    use std::task::Poll;

    if *shutdown_rx.borrow() {
        return Err(BodyReadError::Shutdown);
    }

    let mut shutdown_fut = std::pin::pin!(shutdown_rx.changed());
    let mut body_fut = std::pin::pin!(read_http_body_inner(reader, req));
    std::future::poll_fn(|cx| {
        if shutdown_fut.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(BodyReadError::Shutdown));
        }
        if let Poll::Ready(res) = body_fut.as_mut().poll(cx) {
            return Poll::Ready(res);
        }
        Poll::Pending
    })
    .await
}

async fn read_http_body_inner(
    reader: &mut BufReader<TcpStream>,
    req: &ParsedHttpRequest,
) -> Result<Vec<u8>, BodyReadError> {
    if req
        .header("transfer-encoding")
        .is_some_and(|te| te.to_ascii_lowercase().contains("chunked"))
    {
        return read_chunked_body(reader).await;
    }

    let Some(cl_raw) = req.header("content-length") else {
        return Ok(Vec::new());
    };
    let len: usize = cl_raw
        .trim()
        .parse()
        .map_err(|_| BodyReadError::BadRequest("invalid Content-Length"))?;
    if len > MAX_HTTP_BODY_BYTES {
        return Err(BodyReadError::TooLarge);
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut buf))
            .await
            .map_err(|_| BodyReadError::Io)?
            .map_err(|_| BodyReadError::Io)?;
    }
    Ok(buf)
}

async fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, BodyReadError> {
    let mut out = Vec::new();
    loop {
        let (size_line, _) = read_bounded_line(reader, MAX_CHUNK_LINE_BYTES, HTTP_READ_TIMEOUT)
            .await
            .map_err(|err| match err {
                BoundedLineError::TooLong => BodyReadError::BadRequest("chunk size line too long"),
                BoundedLineError::InvalidUtf8 => {
                    BodyReadError::BadRequest("invalid UTF-8 in chunk size")
                }
                BoundedLineError::Eof | BoundedLineError::Timeout => BodyReadError::Io,
            })?;
        let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| BodyReadError::BadRequest("invalid chunk size"))?;
        if chunk_len == 0 {
            // Drain trailing headers until empty line (bounded).
            let mut finished_trailers = false;
            for _ in 0..=MAX_CHUNK_TRAILERS {
                let (trailer, _) =
                    read_bounded_line(reader, MAX_CHUNK_LINE_BYTES, HTTP_READ_TIMEOUT)
                        .await
                        .map_err(|err| match err {
                            BoundedLineError::TooLong => {
                                BodyReadError::BadRequest("chunk trailer line too long")
                            }
                            BoundedLineError::InvalidUtf8 => {
                                BodyReadError::BadRequest("invalid UTF-8 in chunk trailer")
                            }
                            BoundedLineError::Eof | BoundedLineError::Timeout => BodyReadError::Io,
                        })?;
                if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    finished_trailers = true;
                    break;
                }
            }
            if !finished_trailers {
                return Err(BodyReadError::BadRequest("too many chunk trailers"));
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_BODY_BYTES {
            return Err(BodyReadError::TooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut out[start..]))
            .await
            .map_err(|_| BodyReadError::Io)?
            .map_err(|_| BodyReadError::Io)?;
        let mut crlf = [0u8; 2];
        tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut crlf))
            .await
            .map_err(|_| BodyReadError::Io)?
            .map_err(|_| BodyReadError::Io)?;
        if crlf != *b"\r\n" {
            return Err(BodyReadError::BadRequest("missing CRLF after chunk"));
        }
    }
    Ok(out)
}

fn prefers_only_sse(accept: Option<&str>) -> bool {
    let Some(raw) = accept else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    lower.contains("text/event-stream")
        && !lower.contains("application/json")
        && !lower.contains("*/*")
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    write_raw_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        extra_headers,
        body,
    )
    .await
}

async fn write_raw_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

async fn write_empty_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Length: 0\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n"
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.flush().await
}
