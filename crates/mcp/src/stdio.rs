//! Concurrent, auto-recovering `stdio` bridge client and one-click client
//! configuration helpers (R7, R9).
//!
//! Invoked by `shellune mcp-stdio --url http://127.0.0.1:<port>/mcp` with the
//! Bearer Token read from the environment (`SHELLUNE_MCP_TOKEN` by default,
//! never passed on the command line).
//!
//! Strict transport discipline:
//! * `stdin` reads newline-delimited JSON-RPC 2.0 messages and dispatches
//!   concurrent requests across bounded worker threads without head-of-line
//!   blocking (so `ping`, `list_hosts`, and `notifications/cancelled` never
//!   stall behind an approval-gated `tools/call`);
//! * `stdout` emits ONLY valid newline-delimited JSON-RPC 2.0 messages
//!   synchronized under a mutex;
//! * all diagnostic messages go strictly to `stderr` with the Bearer Token
//!   redacted;
//! * HTTP `404` stale-session responses (for example after a local server
//!   restart) trigger one transparent `initialize` + `notifications/initialized`
//!   re-handshake and single automatic retry;
//! * non-loopback endpoint URLs are rejected before any request is sent;
//! * HTTP connections bypass environment proxies (`proxy(None)`) so localhost
//!   traffic never leaves the machine.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use shellune_core::SecretString;

use crate::error::{McpProbeError, StdioBridgeError, redact_secret};
use crate::protocol::{MCP_PROTOCOL_VERSION, jsonrpc_error};
use crate::security::{is_ipv4_loopback_http_url, is_loopback_http_url};

/// Default environment variable holding the Bearer Token for `shellune mcp-stdio`.
pub const DEFAULT_TOKEN_ENV: &str = "SHELLUNE_MCP_TOKEN";

/// Environment variable template reference emitted when [`TokenEmbedMode::EnvVar`] is selected.
pub const TOKEN_ENV_TEMPLATE: &str = "${SHELLUNE_MCP_TOKEN}";

/// Default per-request HTTP timeout for the `stdio` bridge (exceeds the 120s
/// interactive approval window so pending approvals do not time out prematurely).
pub const DEFAULT_STDIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

/// Default total timeout for [`probe_local_mcp_endpoint`] (`initialize` + `ping`).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum concurrent in-flight HTTP requests dispatched by the `stdio` bridge.
const MAX_CONCURRENT_STDIO_REQUESTS: usize = 16;

/// Maximum response body size read from the local MCP endpoint (4 MiB).
const MAX_BRIDGE_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum response body size accepted during a health probe (256 KiB).
const MAX_PROBE_RESPONSE_BYTES: u64 = 256 * 1024;

/// Configuration for [`run_stdio_bridge`].
#[derive(Clone, Debug)]
pub struct StdioBridgeConfig {
    /// Loopback MCP Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    pub endpoint_url: String,
    /// Bearer Token sent in `Authorization: Bearer <token>`.
    pub token: SecretString,
    /// Per-request HTTP timeout.
    pub request_timeout: Duration,
}

impl StdioBridgeConfig {
    /// Constructs a validated loopback `stdio` bridge configuration.
    ///
    /// # Errors
    ///
    /// Returns [`StdioBridgeError::NonLoopbackUrl`] if `endpoint_url` does not
    /// target a loopback host, or [`StdioBridgeError::MissingToken`] if `token`
    /// is empty.
    pub fn new(
        endpoint_url: impl Into<String>,
        token: SecretString,
    ) -> Result<Self, StdioBridgeError> {
        let endpoint_url = endpoint_url.into().trim().to_owned();
        if !is_loopback_http_url(&endpoint_url) {
            return Err(StdioBridgeError::NonLoopbackUrl { url: endpoint_url });
        }
        if token.expose().trim().is_empty() {
            return Err(StdioBridgeError::MissingToken {
                env_var: DEFAULT_TOKEN_ENV.to_owned(),
            });
        }
        Ok(Self {
            endpoint_url,
            token,
            request_timeout: DEFAULT_STDIO_REQUEST_TIMEOUT,
        })
    }

    /// Overrides the per-request HTTP timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }
}

/// Parses arguments passed after `shellune mcp-stdio` using the process environment.
///
/// Supported flags:
/// * `--url <http://127.0.0.1:PORT/mcp>` (required)
/// * `--token-env <ENV_VAR>` (optional, defaults to `SHELLUNE_MCP_TOKEN`)
/// * `--timeout-secs <SECONDS>` (optional, defaults to `150`)
///
/// Passing `--token` directly on the command line is explicitly rejected so
/// tokens do not leak via process lists or shell history (ADR-4).
///
/// # Errors
///
/// Returns [`StdioBridgeError`] on invalid flags, non-loopback URL, or missing token.
pub fn parse_stdio_bridge_args(args: &[String]) -> Result<StdioBridgeConfig, StdioBridgeError> {
    parse_stdio_bridge_args_with_env(args, |name| std::env::var(name).ok())
}

/// Testable variant of [`parse_stdio_bridge_args`] with an injectable environment lookup.
///
/// # Errors
///
/// Returns [`StdioBridgeError`] on invalid flags, non-loopback URL, or missing token.
pub fn parse_stdio_bridge_args_with_env(
    args: &[String],
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<StdioBridgeConfig, StdioBridgeError> {
    let mut url: Option<String> = None;
    let mut token_env = DEFAULT_TOKEN_ENV.to_owned();
    let mut timeout_secs: u64 = DEFAULT_STDIO_REQUEST_TIMEOUT.as_secs();

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--url" {
            idx += 1;
            let Some(value) = args.get(idx) else {
                return Err(StdioBridgeError::InvalidArgs {
                    reason: "--url requires a loopback endpoint URL".to_owned(),
                });
            };
            url = Some(value.clone());
        } else if let Some(value) = arg.strip_prefix("--url=") {
            url = Some(value.to_owned());
        } else if arg == "--token-env" {
            idx += 1;
            let Some(value) = args.get(idx) else {
                return Err(StdioBridgeError::InvalidArgs {
                    reason: "--token-env requires an environment variable name".to_owned(),
                });
            };
            token_env = value.trim().to_owned();
        } else if let Some(value) = arg.strip_prefix("--token-env=") {
            token_env = value.trim().to_owned();
        } else if arg == "--timeout-secs" {
            idx += 1;
            let Some(value) = args.get(idx) else {
                return Err(StdioBridgeError::InvalidArgs {
                    reason: "--timeout-secs requires a positive integer".to_owned(),
                });
            };
            timeout_secs = parse_timeout_secs(value)?;
        } else if let Some(value) = arg.strip_prefix("--timeout-secs=") {
            timeout_secs = parse_timeout_secs(value)?;
        } else if arg == "--token" || arg.starts_with("--token=") {
            return Err(StdioBridgeError::InvalidArgs {
                reason: "do not pass the Bearer Token on the command line; set SHELLUNE_MCP_TOKEN or use --token-env".to_owned(),
            });
        } else {
            return Err(StdioBridgeError::InvalidArgs {
                reason: format!("unknown argument '{arg}'"),
            });
        }
        idx += 1;
    }

    let endpoint_url = url
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| StdioBridgeError::InvalidArgs {
            reason: "missing required --url <http://127.0.0.1:PORT/mcp>".to_owned(),
        })?;
    if !is_loopback_http_url(&endpoint_url) {
        return Err(StdioBridgeError::NonLoopbackUrl { url: endpoint_url });
    }
    if token_env.is_empty() {
        return Err(StdioBridgeError::InvalidArgs {
            reason: "--token-env must not be empty".to_owned(),
        });
    }

    let raw_token = get_env(&token_env)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| StdioBridgeError::MissingToken {
            env_var: token_env.clone(),
        })?;

    Ok(StdioBridgeConfig {
        endpoint_url,
        token: SecretString::new(raw_token),
        request_timeout: Duration::from_secs(timeout_secs),
    })
}

fn parse_timeout_secs(raw: &str) -> Result<u64, StdioBridgeError> {
    let secs: u64 = raw
        .trim()
        .parse()
        .map_err(|_| StdioBridgeError::InvalidArgs {
            reason: format!("invalid --timeout-secs value '{raw}'"),
        })?;
    if secs == 0 {
        return Err(StdioBridgeError::InvalidArgs {
            reason: "--timeout-secs must be at least 1".to_owned(),
        });
    }
    Ok(secs)
}

#[derive(Default)]
struct BridgeSessionState {
    session_id: Option<String>,
    protocol_version: Option<String>,
    cached_init_params: Option<Value>,
}

struct ConcurrencyGate {
    in_flight: Mutex<usize>,
    cvar: Condvar,
    limit: usize,
}

impl ConcurrencyGate {
    const fn new(limit: usize) -> Self {
        Self {
            in_flight: Mutex::new(0),
            cvar: Condvar::new(),
            limit,
        }
    }

    fn acquire(&self) -> ConcurrencyPermit<'_> {
        let mut count = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *count >= self.limit {
            count = self
                .cvar
                .wait(count)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *count += 1;
        ConcurrencyPermit { gate: self }
    }
}

struct ConcurrencyPermit<'a> {
    gate: &'a ConcurrencyGate,
}

impl Drop for ConcurrencyPermit<'_> {
    fn drop(&mut self) {
        let mut count = self
            .gate
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count = count.saturating_sub(1);
        self.gate.cvar.notify_one();
    }
}

struct RawPostResponse {
    status: u16,
    session_id: Option<String>,
    protocol_version: Option<String>,
    content_type: String,
    body_bytes: Vec<u8>,
}

struct BridgeContext<'a, W, E> {
    config: &'a StdioBridgeConfig,
    agent: ureq::Agent,
    auth_header: String,
    session: Mutex<BridgeSessionState>,
    reinit_lock: Mutex<()>,
    writer: Mutex<W>,
    stderr: Mutex<E>,
    write_error: Mutex<Option<StdioBridgeError>>,
}

impl<W: Write, E: Write> BridgeContext<'_, W, E> {
    fn log_stderr(&self, message: &str) {
        let mut err = self
            .stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(err, "{message}");
        let _ = err.flush();
    }

    fn emit_stdout(&self, value: &Value) -> Result<(), StdioBridgeError> {
        let mut out = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_json_line(&mut *out, value)
    }

    fn record_write_error(&self, err: StdioBridgeError) {
        let mut slot = self
            .write_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(err);
        }
    }

    fn session_snapshot(&self) -> (Option<String>, Option<String>) {
        let guard = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.session_id.clone(), guard.protocol_version.clone())
    }

    fn send_post_raw(
        &self,
        payload: &[u8],
        session_id: Option<&str>,
        protocol_version: Option<&str>,
    ) -> Result<RawPostResponse, String> {
        let mut req = self
            .agent
            .post(&self.config.endpoint_url)
            .header("Authorization", &self.auth_header)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let Some(proto) = protocol_version {
            req = req.header("MCP-Protocol-Version", proto);
        }

        let response = req
            .send(payload)
            .map_err(|error| redact_secret(&error.to_string(), &self.config.token))?;

        let status = response.status().as_u16();
        let resp_sid = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let resp_proto = response
            .headers()
            .get("mcp-protocol-version")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if status == 202 || status == 204 {
            return Ok(RawPostResponse {
                status,
                session_id: resp_sid,
                protocol_version: resp_proto,
                content_type,
                body_bytes: Vec::new(),
            });
        }

        let mut body_bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_BRIDGE_RESPONSE_BYTES)
            .read_to_end(&mut body_bytes)
            .map_err(|error| redact_secret(&error.to_string(), &self.config.token))?;

        Ok(RawPostResponse {
            status,
            session_id: resp_sid,
            protocol_version: resp_proto,
            content_type,
            body_bytes,
        })
    }

    fn attempt_transparent_reinit(&self, stale_sid: Option<&str>) -> Result<String, String> {
        let _reinit_guard = self
            .reinit_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let cached_params = {
            let guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(current_sid) = guard.session_id.as_deref()
                && stale_sid.is_some_and(|stale| stale != current_sid)
            {
                // Another concurrent worker already re-initialized the session.
                return Ok(current_sid.to_owned());
            }
            guard.cached_init_params.clone()
        };

        let Some(init_params) = cached_params else {
            return Err("no cached initialize parameters available for reconnection".to_owned());
        };

        self.log_stderr(
            "[shellune-mcp-stdio] local MCP session expired (HTTP 404); attempting automatic re-initialize",
        );

        let init_payload = json!({
            "jsonrpc": "2.0",
            "id": "shellune-stdio-reinit",
            "method": "initialize",
            "params": init_params,
        });
        let init_bytes = serde_json::to_vec(&init_payload)
            .map_err(|err| format!("failed to serialize re-initialize request: {err}"))?;

        let RawPostResponse {
            status,
            session_id: new_sid,
            protocol_version: new_proto,
            body_bytes,
            ..
        } = self.send_post_raw(&init_bytes, None, None)?;
        if status != 200 {
            let preview = redact_secret(&String::from_utf8_lossy(&body_bytes), &self.config.token);
            let mut guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.session_id = None;
            return Err(format!(
                "re-initialize rejected with HTTP {status}: {}",
                preview.trim()
            ));
        }

        let Some(fresh_sid) = new_sid else {
            return Err("re-initialize response omitted Mcp-Session-Id header".to_owned());
        };

        let negotiated_proto = new_proto.or_else(|| {
            serde_json::from_slice::<Value>(&body_bytes)
                .ok()
                .and_then(|v| {
                    v.get("result")
                        .and_then(|r| r.get("protocolVersion"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
        });

        let notif_bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap_or_default();
        let _ = self.send_post_raw(&notif_bytes, Some(&fresh_sid), negotiated_proto.as_deref());

        {
            let mut guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.session_id = Some(fresh_sid.clone());
            if let Some(proto) = negotiated_proto {
                guard.protocol_version = Some(proto);
            }
        }

        self.log_stderr("[shellune-mcp-stdio] re-established local MCP session transparently");
        Ok(fresh_sid)
    }

    #[allow(clippy::too_many_lines)]
    fn dispatch_line(&self, trimmed: &str) {
        let parsed_msg: Option<Value> = serde_json::from_str(trimmed).ok();
        let request_id = parsed_msg
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("id"))
            .cloned();
        let method = parsed_msg
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("method"))
            .and_then(Value::as_str);

        if method == Some("initialize") {
            let params = parsed_msg
                .as_ref()
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("params"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.cached_init_params = Some(params);
        }

        let (initial_sid, initial_proto) = if method == Some("initialize") {
            (None, None)
        } else {
            self.session_snapshot()
        };

        let first = self.send_post_raw(
            trimmed.as_bytes(),
            initial_sid.as_deref(),
            initial_proto.as_deref(),
        );

        let RawPostResponse {
            status,
            session_id: resp_sid,
            protocol_version: resp_proto,
            content_type,
            body_bytes,
        } = match first {
            Ok(resp) => {
                // Transparently recover once from HTTP 404 stale session after server restart.
                if resp.status == 404 && method != Some("initialize") && initial_sid.is_some() {
                    match self.attempt_transparent_reinit(initial_sid.as_deref()) {
                        Ok(fresh_sid) => {
                            let (_, fresh_proto) = self.session_snapshot();
                            match self.send_post_raw(
                                trimmed.as_bytes(),
                                Some(&fresh_sid),
                                fresh_proto.as_deref(),
                            ) {
                                Ok(retry_resp) => retry_resp,
                                Err(retry_err) => {
                                    self.log_stderr(&format!(
                                        "[shellune-mcp-stdio] retry after re-initialize failed: {retry_err}"
                                    ));
                                    if let Some(id) = request_id {
                                        let err_msg = jsonrpc_error(
                                            id,
                                            -32000,
                                            &format!(
                                                "MCP bridge reconnected after session expiry but retry failed: {retry_err}"
                                            ),
                                        );
                                        if let Err(err) = self.emit_stdout(&err_msg) {
                                            self.record_write_error(err);
                                        }
                                    }
                                    return;
                                }
                            }
                        }
                        Err(reinit_err) => {
                            self.log_stderr(&format!(
                                "[shellune-mcp-stdio] automatic session recovery failed: {reinit_err}"
                            ));
                            if let Some(id) = request_id {
                                let err_msg = jsonrpc_error(
                                    id,
                                    -32000,
                                    &format!(
                                        "Local MCP session expired (HTTP 404) and automatic reconnection failed: {reinit_err}"
                                    ),
                                );
                                if let Err(err) = self.emit_stdout(&err_msg) {
                                    self.record_write_error(err);
                                }
                            }
                            return;
                        }
                    }
                } else {
                    resp
                }
            }
            Err(safe_err) => {
                self.log_stderr(&format!("[shellune-mcp-stdio] transport error: {safe_err}"));
                if let Some(id) = request_id {
                    let err_msg = jsonrpc_error(
                        id,
                        -32000,
                        &format!("MCP bridge could not reach local server: {safe_err}"),
                    );
                    if let Err(err) = self.emit_stdout(&err_msg) {
                        self.record_write_error(err);
                    }
                }
                return;
            }
        };

        if resp_sid.is_some() || resp_proto.is_some() {
            let mut guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sid) = resp_sid
                && (method == Some("initialize") || guard.session_id.is_none())
            {
                guard.session_id = Some(sid);
            }
            if let Some(proto) = resp_proto
                && (method == Some("initialize") || guard.protocol_version.is_none())
            {
                guard.protocol_version = Some(proto);
            }
        }

        if status == 202 || status == 204 {
            return;
        }

        if status == 200 {
            if content_type.contains("text/event-stream") {
                for payload in parse_sse_data_frames(&body_bytes) {
                    if let Ok(value) = serde_json::from_str::<Value>(&payload) {
                        self.record_negotiated_protocol_from_body(method, &value);
                        if let Err(err) = self.emit_stdout(&value) {
                            self.record_write_error(err);
                            return;
                        }
                    }
                }
            } else if !body_bytes.is_empty() {
                match serde_json::from_slice::<Value>(&body_bytes) {
                    Ok(value) => {
                        self.record_negotiated_protocol_from_body(method, &value);
                        if let Err(err) = self.emit_stdout(&value) {
                            self.record_write_error(err);
                        }
                    }
                    Err(error) => {
                        self.log_stderr(&format!(
                            "[shellune-mcp-stdio] invalid JSON from server: {error}"
                        ));
                    }
                }
            }
            return;
        }

        let body_preview = redact_secret(&String::from_utf8_lossy(&body_bytes), &self.config.token);
        self.log_stderr(&format!(
            "[shellune-mcp-stdio] server rejected request with HTTP {status}: {}",
            body_preview.trim()
        ));

        if let Some(id) = request_id {
            if let Ok(value) = serde_json::from_slice::<Value>(&body_bytes)
                && value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && value.get("error").is_some()
            {
                if let Err(err) = self.emit_stdout(&value) {
                    self.record_write_error(err);
                }
            } else {
                let code = if status == 401 || status == 403 {
                    -32001
                } else {
                    -32000
                };
                let err_msg = jsonrpc_error(
                    id,
                    code,
                    &format!("Local MCP server returned HTTP {status}"),
                );
                if let Err(err) = self.emit_stdout(&err_msg) {
                    self.record_write_error(err);
                }
            }
        }
    }

    fn record_negotiated_protocol_from_body(&self, method: Option<&str>, value: &Value) {
        if method != Some("initialize") {
            return;
        }
        if let Some(proto) = value
            .get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut guard = self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.protocol_version = Some(proto.to_owned());
        }
    }
}

/// Runs the `stdio` <-> Streamable HTTP MCP bridge on the process's standard
/// streams (`stdin`, `stdout`, `stderr`) until `stdin` reaches EOF (R7, R9).
///
/// # Errors
///
/// Returns [`StdioBridgeError`] if configuration validation or stdio I/O fails.
pub fn run_stdio_bridge(config: &StdioBridgeConfig) -> Result<(), StdioBridgeError> {
    let stdin = BufReader::new(io::stdin());
    let stdout = io::stdout();
    let stderr = io::stderr();
    run_stdio_bridge_with_io(config, stdin, stdout, stderr)
}

/// Runs the concurrent, auto-recovering `stdio` <-> Streamable HTTP MCP bridge
/// over injectable streams (`reader`, `writer`, `stderr`) so integration tests
/// can verify concurrent dispatch, stale-session recovery, exact stdin/stdout
/// JSON-RPC framing, and stderr-only logging without spawning a child process.
///
/// # Errors
///
/// Returns [`StdioBridgeError`] if configuration validation or stream I/O fails.
pub fn run_stdio_bridge_with_io<R, W, E>(
    config: &StdioBridgeConfig,
    mut reader: R,
    writer: W,
    stderr: E,
) -> Result<(), StdioBridgeError>
where
    R: BufRead,
    W: Write + Send,
    E: Write + Send,
{
    if !is_loopback_http_url(&config.endpoint_url) {
        return Err(StdioBridgeError::NonLoopbackUrl {
            url: config.endpoint_url.clone(),
        });
    }
    if config.token.expose().trim().is_empty() {
        return Err(StdioBridgeError::MissingToken {
            env_var: DEFAULT_TOKEN_ENV.to_owned(),
        });
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(config.request_timeout))
        .user_agent(format!("Shellune-MCP-Stdio/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into();

    let ctx = BridgeContext {
        config,
        agent,
        auth_header: format!("Bearer {}", config.token.expose()),
        session: Mutex::new(BridgeSessionState::default()),
        reinit_lock: Mutex::new(()),
        writer: Mutex::new(writer),
        stderr: Mutex::new(stderr),
        write_error: Mutex::new(None),
    };
    let gate = ConcurrencyGate::new(MAX_CONCURRENT_STDIO_REQUESTS);

    let read_result: Result<(), StdioBridgeError> = std::thread::scope(|scope| {
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|error| StdioBridgeError::Io {
                    reason: error.to_string(),
                })?;
            if read == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if ctx
                .write_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
            {
                break;
            }

            // Execute `initialize` and `notifications/initialized` synchronously
            // so pipelined follow-up messages never race session establishment.
            if is_handshake_message(trimmed) {
                ctx.dispatch_line(trimmed);
            } else {
                let owned_line = trimmed.to_owned();
                let permit = gate.acquire();
                let ctx_ref = &ctx;
                scope.spawn(move || {
                    let _permit = permit;
                    ctx_ref.dispatch_line(&owned_line);
                });
            }
        }
        Ok(())
    });

    // Best-effort clean session termination on EOF.
    let (final_sid, final_proto) = ctx.session_snapshot();
    if let Some(sid) = final_sid.as_deref() {
        let mut del = ctx
            .agent
            .delete(&config.endpoint_url)
            .header("Authorization", &ctx.auth_header)
            .header("Mcp-Session-Id", sid);
        if let Some(proto) = final_proto.as_deref() {
            del = del.header("MCP-Protocol-Version", proto);
        }
        let _ = del.call();
    }

    read_result?;
    if let Some(err) = ctx
        .write_error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        return Err(err);
    }

    Ok(())
}

fn is_handshake_message(raw: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    matches!(
        value.get("method").and_then(Value::as_str),
        Some("initialize" | "notifications/initialized")
    )
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> Result<(), StdioBridgeError> {
    let compact = serde_json::to_string(value).map_err(|error| StdioBridgeError::Io {
        reason: error.to_string(),
    })?;
    writer
        .write_all(compact.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|error| StdioBridgeError::Io {
            reason: error.to_string(),
        })
}

fn parse_sse_data_frames(bytes: &[u8]) -> Vec<String> {
    let mut frames = Vec::new();
    let mut current_data: Vec<String> = Vec::new();
    let reader = BufReader::new(bytes);

    for line_res in reader.lines() {
        let Ok(raw_line) = line_res else { break };
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !current_data.is_empty() {
                frames.push(current_data.join("\n"));
                current_data.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            current_data.push(value.to_owned());
        }
    }
    if !current_data.is_empty() {
        frames.push(current_data.join("\n"));
    }
    frames
}

/// Builds a copy-ready Streamable HTTP MCP client configuration JSON snippet (R7).
#[must_use]
pub fn streamable_http_client_config_json(endpoint_url: &str, bearer_token: &str) -> String {
    let snippet = json!({
        "mcpServers": {
            "shellune": {
                "type": "http",
                "url": endpoint_url,
                "headers": {
                    "Authorization": format!("Bearer {bearer_token}")
                }
            }
        }
    });
    serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
}

/// Builds a copy-ready `stdio` bridge MCP client configuration JSON snippet (R7).
#[must_use]
pub fn stdio_client_config_json(
    binary_path: &str,
    endpoint_url: &str,
    bearer_token: &str,
) -> String {
    let snippet = json!({
        "mcpServers": {
            "shellune": {
                "command": binary_path,
                "args": ["mcp-stdio", "--url", endpoint_url],
                "env": {
                    DEFAULT_TOKEN_ENV: bearer_token
                }
            }
        }
    });
    serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
}

/// How a generated MCP client configuration snippet references the Bearer Token (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenEmbedMode {
    /// Emit `${SHELLUNE_MCP_TOKEN}` so project-local config files never commit plaintext tokens to Git.
    EnvVar,
    /// Embed the supplied token value directly (masked placeholder for previews, literal token for inline copy).
    Inline,
}

/// Supported external MCP client configuration presets (R7, R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McpClientPreset {
    /// Claude Code (`.mcp.json` / `~/.claude.json` Streamable HTTP).
    ClaudeCode,
    /// Cursor (`.cursor/mcp.json` Streamable HTTP).
    Cursor,
    /// VS Code (`.vscode/mcp.json` Streamable HTTP).
    VsCode,
    /// Windsurf (`~/.codeium/windsurf/mcp_config.json` Streamable HTTP).
    Windsurf,
    /// Zed (`~/.config/zed/settings.json` via `shellune mcp-stdio`).
    Zed,
    /// Gemini CLI (`~/.gemini/settings.json` Streamable HTTP).
    GeminiCli,
    /// Claude Desktop (`claude_desktop_config.json` via `shellune mcp-stdio`).
    ClaudeDesktop,
    /// OpenAI Codex (`~/.codex/config.toml` Streamable HTTP).
    Codex,
    /// Generic Streamable HTTP JSON (`mcpServers` schema).
    GenericHttp,
    /// Generic `stdio` bridge JSON (`mcpServers` schema).
    GenericStdio,
}

impl McpClientPreset {
    /// All supported client presets in UI display order.
    pub const ALL: &'static [Self] = &[
        Self::ClaudeCode,
        Self::Cursor,
        Self::VsCode,
        Self::Windsurf,
        Self::Zed,
        Self::GeminiCli,
        Self::ClaudeDesktop,
        Self::Codex,
        Self::GenericHttp,
        Self::GenericStdio,
    ];

    /// Whether this preset connects through `shellune mcp-stdio` rather than direct HTTP.
    #[must_use]
    pub const fn uses_stdio_bridge(self) -> bool {
        matches!(self, Self::ClaudeDesktop | Self::Zed | Self::GenericStdio)
    }

    /// Whether this preset typically lives inside a Git-tracked project repository
    /// (`.mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`) where `${SHELLUNE_MCP_TOKEN}`
    /// is strongly preferred over inline plaintext tokens (R9).
    #[must_use]
    pub const fn is_project_local_config(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Cursor | Self::VsCode)
    }

    /// Recommended [`TokenEmbedMode`] for this client preset (`EnvVar` for
    /// project-local configs, `Inline` for user-home configs).
    #[must_use]
    pub const fn default_token_embed_mode(self) -> TokenEmbedMode {
        if self.is_project_local_config() {
            TokenEmbedMode::EnvVar
        } else {
            TokenEmbedMode::Inline
        }
    }

    /// Output syntax identifier (`"json"` or `"toml"`).
    #[must_use]
    pub const fn format_label(self) -> &'static str {
        match self {
            Self::Codex => "toml",
            Self::ClaudeCode
            | Self::Cursor
            | Self::VsCode
            | Self::Windsurf
            | Self::Zed
            | Self::GeminiCli
            | Self::ClaudeDesktop
            | Self::GenericHttp
            | Self::GenericStdio => "json",
        }
    }

    /// Conventional configuration file hint for this client (never contains secrets).
    #[must_use]
    pub const fn config_path_hint(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".mcp.json",
            Self::Cursor => ".cursor/mcp.json",
            Self::VsCode => ".vscode/mcp.json",
            Self::Windsurf => "~/.codeium/windsurf/mcp_config.json",
            Self::Zed => "~/.config/zed/settings.json",
            Self::GeminiCli => "~/.gemini/settings.json",
            Self::ClaudeDesktop => "claude_desktop_config.json",
            Self::Codex => "~/.codex/config.toml",
            Self::GenericHttp => "mcp.json (Streamable HTTP)",
            Self::GenericStdio => "mcp.json (stdio)",
        }
    }

    /// Builds a copy-ready configuration snippet for this client preset embedding
    /// `bearer_token` inline (callers pass a masked placeholder for previews and
    /// the literal token only when copying inline) (R7).
    #[must_use]
    pub fn build_snippet(
        self,
        binary_path: &str,
        endpoint_url: &str,
        bearer_token: &str,
    ) -> String {
        self.build_snippet_with_mode(
            binary_path,
            endpoint_url,
            bearer_token,
            TokenEmbedMode::Inline,
        )
    }

    /// Builds a copy-ready configuration snippet for this client preset using
    /// the requested [`TokenEmbedMode`] (`EnvVar` emits `${SHELLUNE_MCP_TOKEN}`
    /// and never exposes `bearer_token`; `Inline` embeds `bearer_token`) (R7, R9).
    #[must_use]
    pub fn build_snippet_with_mode(
        self,
        binary_path: &str,
        endpoint_url: &str,
        bearer_token: &str,
        mode: TokenEmbedMode,
    ) -> String {
        let token_value = match mode {
            TokenEmbedMode::EnvVar => TOKEN_ENV_TEMPLATE,
            TokenEmbedMode::Inline => bearer_token,
        };
        match self {
            Self::ClaudeCode | Self::GenericHttp => {
                streamable_http_client_config_json(endpoint_url, token_value)
            }
            Self::Cursor => {
                let snippet = json!({
                    "mcpServers": {
                        "shellune": {
                            "url": endpoint_url,
                            "headers": {
                                "Authorization": format!("Bearer {token_value}")
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::VsCode => {
                let snippet = json!({
                    "servers": {
                        "shellune": {
                            "type": "http",
                            "url": endpoint_url,
                            "headers": {
                                "Authorization": format!("Bearer {token_value}")
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::Windsurf => {
                let snippet = json!({
                    "mcpServers": {
                        "shellune": {
                            "serverUrl": endpoint_url,
                            "headers": {
                                "Authorization": format!("Bearer {token_value}")
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::Zed => {
                let snippet = json!({
                    "context_servers": {
                        "shellune": {
                            "command": {
                                "path": binary_path,
                                "args": ["mcp-stdio", "--url", endpoint_url],
                                "env": {
                                    DEFAULT_TOKEN_ENV: token_value
                                }
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::GeminiCli => {
                let snippet = json!({
                    "mcpServers": {
                        "shellune": {
                            "httpUrl": endpoint_url,
                            "headers": {
                                "Authorization": format!("Bearer {token_value}")
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::ClaudeDesktop | Self::GenericStdio => {
                stdio_client_config_json(binary_path, endpoint_url, token_value)
            }
            Self::Codex => {
                let escaped_url = escape_toml_basic_string(endpoint_url);
                let escaped_auth = escape_toml_basic_string(&format!("Bearer {token_value}"));
                format!(
                    "[mcp_servers.shellune]\nurl = \"{escaped_url}\"\nhttp_headers = {{ Authorization = \"{escaped_auth}\" }}\n"
                )
            }
        }
    }
}

/// Convenience wrapper for [`McpClientPreset::build_snippet`].
#[must_use]
pub fn client_config_snippet(
    preset: McpClientPreset,
    binary_path: &str,
    endpoint_url: &str,
    bearer_token: &str,
) -> String {
    preset.build_snippet(binary_path, endpoint_url, bearer_token)
}

/// Convenience wrapper for [`McpClientPreset::build_snippet_with_mode`].
#[must_use]
pub fn client_config_snippet_with_mode(
    preset: McpClientPreset,
    binary_path: &str,
    endpoint_url: &str,
    bearer_token: &str,
    mode: TokenEmbedMode,
) -> String {
    preset.build_snippet_with_mode(binary_path, endpoint_url, bearer_token, mode)
}

fn escape_toml_basic_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Performs an authenticated loopback health self-test (`initialize` + `ping`)
/// against a local `http://127.0.0.1` MCP endpoint using [`DEFAULT_PROBE_TIMEOUT`] (3s) (R7).
///
/// Returns the elapsed wall-clock round-trip time in milliseconds on success.
/// Never transmits `token` to a non-`127.0.0.1` host, bypasses environment
/// proxies, performs best-effort `DELETE` session cleanup, and redacts `token`
/// from every returned error.
///
/// # Errors
///
/// Returns [`McpProbeError`] if the URL is non-loopback, the token is empty,
/// authentication fails, the endpoint is unreachable or times out, or the
/// server returns invalid MCP JSON-RPC responses.
pub fn probe_local_mcp_endpoint(
    endpoint_url: &str,
    token: &SecretString,
) -> Result<u64, McpProbeError> {
    probe_local_mcp_endpoint_with_timeout(endpoint_url, token, DEFAULT_PROBE_TIMEOUT)
}

/// Variant of [`probe_local_mcp_endpoint`] accepting a custom total timeout.
///
/// # Errors
///
/// Returns [`McpProbeError`] on validation, authentication, transport, timeout,
/// or protocol errors.
pub fn probe_local_mcp_endpoint_with_timeout(
    endpoint_url: &str,
    token: &SecretString,
    timeout: Duration,
) -> Result<u64, McpProbeError> {
    let url = endpoint_url.trim();
    if !is_ipv4_loopback_http_url(url) {
        return Err(McpProbeError::NonLoopbackUrl {
            url: redact_secret(url, token),
        });
    }
    if token.expose().trim().is_empty() {
        return Err(McpProbeError::EmptyToken);
    }

    let timeout_ms = u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let started = Instant::now();
    let auth_header = format!("Bearer {}", token.expose());

    // Step 1: Authenticated MCP `initialize` handshake.
    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "shellune-self-test",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });
    let (init_body, session_id) = send_probe_jsonrpc(
        url,
        &auth_header,
        None,
        None,
        &init_payload,
        token,
        timeout,
        timeout_ms,
    )?;
    let Some(session_id) = session_id else {
        return Err(McpProbeError::InvalidResponse {
            reason: "initialize response omitted Mcp-Session-Id header".to_owned(),
        });
    };
    if !init_body
        .get("result")
        .and_then(Value::as_object)
        .is_some_and(|res| res.contains_key("protocolVersion") || res.contains_key("serverInfo"))
    {
        return Err(McpProbeError::InvalidResponse {
            reason: "initialize response missing expected MCP result fields".to_owned(),
        });
    }
    let negotiated_proto = init_body
        .get("result")
        .and_then(|res| res.get("protocolVersion"))
        .and_then(Value::as_str);

    // Step 2: Authenticated MCP `ping` on the newly created session.
    let Some(remaining) = timeout
        .checked_sub(started.elapsed())
        .filter(|d| !d.is_zero())
    else {
        return Err(McpProbeError::TimedOut { timeout_ms });
    };
    let ping_payload = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping"
    });
    let (ping_body, _) = send_probe_jsonrpc(
        url,
        &auth_header,
        Some(&session_id),
        negotiated_proto,
        &ping_payload,
        token,
        remaining,
        timeout_ms,
    )?;
    if ping_body.get("result").is_none() {
        return Err(McpProbeError::InvalidResponse {
            reason: "ping response missing JSON-RPC result".to_owned(),
        });
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    // Step 3: Best-effort session cleanup so health probes do not accumulate idle sessions.
    let cleanup_agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_millis(250)))
        .user_agent(format!("Shellune-MCP-Probe/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let _ = cleanup_agent
        .delete(url)
        .header("Authorization", &auth_header)
        .header("Mcp-Session-Id", &session_id)
        .call();

    Ok(elapsed_ms)
}

#[allow(clippy::too_many_arguments)]
fn send_probe_jsonrpc(
    url: &str,
    auth_header: &str,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    payload: &Value,
    token: &SecretString,
    request_timeout: Duration,
    total_timeout_ms: u64,
) -> Result<(Value, Option<String>), McpProbeError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(request_timeout))
        .user_agent(format!("Shellune-MCP-Probe/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into();

    let body_bytes =
        serde_json::to_vec(payload).map_err(|error| McpProbeError::InvalidResponse {
            reason: redact_secret(&error.to_string(), token),
        })?;

    let mut req = agent
        .post(url)
        .header("Authorization", auth_header)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(proto) = protocol_version {
        req = req.header("MCP-Protocol-Version", proto);
    }

    let response = req.send(&body_bytes).map_err(|error| {
        if matches!(error, ureq::Error::Timeout(_)) {
            McpProbeError::TimedOut {
                timeout_ms: total_timeout_ms,
            }
        } else {
            McpProbeError::Transport {
                reason: redact_secret(&error.to_string(), token),
            }
        }
    })?;

    let status = response.status().as_u16();
    let resp_session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    match status {
        401 => return Err(McpProbeError::Unauthorized),
        403 => return Err(McpProbeError::Forbidden),
        200 => {}
        other => return Err(McpProbeError::HttpStatus { status: other }),
    }

    let mut raw_body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_PROBE_RESPONSE_BYTES)
        .read_to_end(&mut raw_body)
        .map_err(|error| McpProbeError::Transport {
            reason: redact_secret(&error.to_string(), token),
        })?;

    let parsed: Value = if content_type.contains("text/event-stream") {
        let frames = parse_sse_data_frames(&raw_body);
        let first = frames
            .into_iter()
            .next()
            .ok_or_else(|| McpProbeError::InvalidResponse {
                reason: "SSE response contained no JSON-RPC data frame".to_owned(),
            })?;
        serde_json::from_str(&first).map_err(|error| McpProbeError::InvalidResponse {
            reason: redact_secret(&error.to_string(), token),
        })?
    } else {
        serde_json::from_slice(&raw_body).map_err(|error| McpProbeError::InvalidResponse {
            reason: redact_secret(&error.to_string(), token),
        })?
    };

    if parsed.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(McpProbeError::InvalidResponse {
            reason: "response is not a JSON-RPC 2.0 object".to_owned(),
        });
    }
    if let Some(err_obj) = parsed.get("error") {
        let detail = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("JSON-RPC error");
        return Err(McpProbeError::InvalidResponse {
            reason: redact_secret(detail, token),
        });
    }

    Ok((parsed, resp_session_id))
}
