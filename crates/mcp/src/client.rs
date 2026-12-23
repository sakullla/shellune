//! External MCP Client supporting `stdio` child processes and `Streamable HTTP`
//! endpoints with strict timeouts, secret scrubbing, and crash isolation (R7).
//!
//! Distinct from Shellune's local MCP Server ([`crate::McpServer`]), this client
//! connects built-in AI Assistant mode to user-configured external MCP servers:
//!
//! * **Stdio transport**: spawns a local child process directly via
//!   `tokio::process::Command` (no shell interpolation, `kill_on_drop(true)`,
//!   `CREATE_NO_WINDOW` on Windows, bounded `stderr` capture, newline-delimited
//!   JSON-RPC 2.0 framing with per-line size limits);
//! * **Streamable HTTP transport**: communicates over `ureq` with
//!   `MCP-Protocol-Version`, `Mcp-Session-Id`, JSON and `text/event-stream` SSE
//!   decoding, redirect suppression, loopback proxy bypass, transparent stale
//!   session recovery on HTTP 404, and non-loopback `http://` guard;
//! * **Operations**: `initialize` + `notifications/initialized`, paginated
//!   `tools/list`, `tools/call`, `reconnect`, and `shutdown`.
//! * **Security & isolation**: configured env/header secrets use [`SecretString`]
//!   and are scrubbed from every error and stderr buffer; crashes, bad commands,
//!   malformed responses, and timeouts isolate failure to this client instance.

use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shellune_core::{AiProviderProblem, SecretString, check_ai_base_url};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;

use crate::protocol::MCP_PROTOCOL_VERSION;
use crate::redact::redact_sensitive_text;
use crate::security::is_loopback_http_url;

/// Default per-operation timeout for external MCP client calls (30 seconds).
pub const DEFAULT_EXTERNAL_CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum UTF-8 bytes retained in the rolling stderr diagnostic buffer per stdio client (16 KiB).
pub const MAX_EXTERNAL_STDERR_BYTES: usize = 16 * 1024;

/// Maximum bytes accepted for a single stdio JSON-RPC line or HTTP response body (4 MiB).
pub const MAX_EXTERNAL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum pagination hops followed during `tools/list`.
const MAX_LIST_TOOLS_PAGES: usize = 20;

/// Maximum non-matching messages (e.g. server notifications) skipped while awaiting one RPC reply.
const MAX_SKIPPED_STDIO_MESSAGES: usize = 256;

/// Post-EOF grace window to collect a crashed/exited stdio child's exit status before killing.
const STDIO_POST_EOF_EXIT_WAIT: Duration = Duration::from_millis(1_000);

/// Post-EOF grace window to flush buffered stderr from a crashed/exited stdio child.
const STDIO_POST_EOF_STDERR_WAIT: Duration = Duration::from_millis(250);

/// Windows process creation flag preventing a console window from flashing when
/// spawning stdio child processes from the GUI.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Transport configuration for [`ExternalMcpClient`] (R7).
#[derive(Clone, Debug)]
pub enum ExternalMcpClientTransport {
    /// Local child process speaking newline-delimited JSON-RPC 2.0 over stdin/stdout.
    Stdio {
        /// Executable name or path invoked directly (no shell interpolation).
        command: String,
        /// Command-line arguments passed via argv.
        args: Vec<String>,
        /// Optional working directory for the child process.
        cwd: Option<String>,
        /// Secret environment variables injected into the child process.
        env: Vec<(String, SecretString)>,
    },
    /// Streamable HTTP MCP endpoint (`https://`, loopback `http://`, or confirmed `http://`).
    StreamableHttp {
        /// Endpoint URL.
        url: String,
        /// Whether plaintext `http://` to a non-loopback host was explicitly confirmed.
        allow_insecure_http: bool,
        /// Secret HTTP headers (for example `Authorization: Bearer ...`).
        headers: Vec<(String, SecretString)>,
    },
}

/// Configuration for connecting one [`ExternalMcpClient`] (R7).
#[derive(Clone, Debug)]
pub struct ExternalMcpClientConfig {
    /// Selected transport (`Stdio` or `StreamableHttp`).
    pub transport: ExternalMcpClientTransport,
    /// Bounded per-operation timeout (`initialize`, `tools/list`, `tools/call`).
    pub timeout: Duration,
    /// Client name advertised in `initialize.params.clientInfo.name`.
    pub client_name: String,
    /// Client version advertised in `initialize.params.clientInfo.version`.
    pub client_version: String,
}

impl ExternalMcpClientConfig {
    /// Creates a stdio client configuration with [`DEFAULT_EXTERNAL_CLIENT_TIMEOUT`].
    #[must_use]
    pub fn stdio(
        command: impl Into<String>,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, SecretString)>,
    ) -> Self {
        Self {
            transport: ExternalMcpClientTransport::Stdio {
                command: command.into(),
                args,
                cwd,
                env,
            },
            timeout: DEFAULT_EXTERNAL_CLIENT_TIMEOUT,
            client_name: "shellune-mcp-client".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// Creates a Streamable HTTP client configuration with [`DEFAULT_EXTERNAL_CLIENT_TIMEOUT`].
    #[must_use]
    pub fn streamable_http(
        url: impl Into<String>,
        allow_insecure_http: bool,
        headers: Vec<(String, SecretString)>,
    ) -> Self {
        Self {
            transport: ExternalMcpClientTransport::StreamableHttp {
                url: url.into(),
                allow_insecure_http,
                headers,
            },
            timeout: DEFAULT_EXTERNAL_CLIENT_TIMEOUT,
            client_name: "shellune-mcp-client".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// Overrides the bounded per-operation timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Validates configuration parameters and enforces the non-loopback `http://` guard.
    ///
    /// # Errors
    ///
    /// Returns [`ExternalMcpClientError::InsecureHttpNotConfirmed`] or
    /// [`ExternalMcpClientError::InvalidConfig`].
    pub fn validate(&self) -> Result<(), ExternalMcpClientError> {
        if self.timeout.is_zero() {
            return Err(ExternalMcpClientError::InvalidConfig {
                reason: "timeout must be greater than zero".to_owned(),
            });
        }
        match &self.transport {
            ExternalMcpClientTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                if command.trim().is_empty() || command.chars().any(char::is_control) {
                    return Err(ExternalMcpClientError::InvalidConfig {
                        reason: "stdio command must be non-empty without control characters"
                            .to_owned(),
                    });
                }
                if args.iter().any(|arg| arg.contains('\0')) {
                    return Err(ExternalMcpClientError::InvalidConfig {
                        reason: "stdio arguments must not contain NUL bytes".to_owned(),
                    });
                }
                if let Some(dir) = cwd.as_deref()
                    && (dir.trim().is_empty() || dir.chars().any(char::is_control))
                {
                    return Err(ExternalMcpClientError::InvalidConfig {
                        reason:
                            "stdio working directory must be non-empty without control characters"
                                .to_owned(),
                    });
                }
                for (key, value) in env {
                    if key.is_empty()
                        || key.contains('=')
                        || key.chars().any(|ch| ch.is_control() || ch.is_whitespace())
                    {
                        return Err(ExternalMcpClientError::InvalidConfig {
                            reason: format!("invalid environment variable name '{key}'"),
                        });
                    }
                    if value.expose().contains('\0') {
                        return Err(ExternalMcpClientError::InvalidConfig {
                            reason: format!(
                                "environment variable '{key}' value must not contain NUL bytes"
                            ),
                        });
                    }
                }
            }
            ExternalMcpClientTransport::StreamableHttp {
                url,
                allow_insecure_http,
                headers,
            } => {
                if let Err(problem) = check_ai_base_url(url, *allow_insecure_http) {
                    return match problem {
                        AiProviderProblem::InsecureHttpNotConfirmed { host } => {
                            Err(ExternalMcpClientError::InsecureHttpNotConfirmed { host })
                        }
                        other => Err(ExternalMcpClientError::InvalidConfig {
                            reason: other.to_string(),
                        }),
                    };
                }
                for (name, value) in headers {
                    let valid_name = !name.is_empty()
                        && name.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(
                                    b,
                                    b'!' | b'#'
                                        | b'$'
                                        | b'%'
                                        | b'&'
                                        | b'\''
                                        | b'*'
                                        | b'+'
                                        | b'-'
                                        | b'.'
                                        | b'^'
                                        | b'_'
                                        | b'`'
                                        | b'|'
                                        | b'~'
                                )
                        });
                    if !valid_name {
                        return Err(ExternalMcpClientError::InvalidConfig {
                            reason: format!("invalid HTTP header name '{name}'"),
                        });
                    }
                    if value
                        .expose()
                        .bytes()
                        .any(|b| b == b'\r' || b == b'\n' || b == 0)
                    {
                        return Err(ExternalMcpClientError::InvalidConfig {
                            reason: format!(
                                "HTTP header '{name}' value must not contain line breaks or NUL bytes"
                            ),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn secrets(&self) -> Vec<SecretString> {
        let mut out = Vec::new();
        match &self.transport {
            ExternalMcpClientTransport::Stdio { env, .. } => {
                for (_, val) in env {
                    push_secret_variants(&mut out, val.expose(), false);
                }
            }
            ExternalMcpClientTransport::StreamableHttp { headers, .. } => {
                for (name, val) in headers {
                    let is_auth_header = name.eq_ignore_ascii_case("authorization")
                        || name.eq_ignore_ascii_case("proxy-authorization");
                    push_secret_variants(&mut out, val.expose(), is_auth_header);
                }
            }
        }
        // Sort longest-first so full values (e.g. `Bearer <tok>`) are scrubbed before bare tokens.
        out.sort_by(|a, b| {
            b.expose()
                .len()
                .cmp(&a.expose().len())
                .then_with(|| a.expose().cmp(b.expose()))
        });
        out.dedup_by(|a, b| a.expose() == b.expose());
        out
    }
}

fn is_known_auth_scheme(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "bearer" | "basic" | "token" | "apikey" | "api-key" | "digest" | "hmac" | "oauth"
    )
}

fn push_secret_variants(out: &mut Vec<SecretString>, raw: &str, is_auth_header: bool) {
    let trimmed = raw.trim();
    if !raw.is_empty() {
        out.push(SecretString::new(raw));
    }
    if !trimmed.is_empty() && trimmed != raw {
        out.push(SecretString::new(trimmed));
    }
    if let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace) {
        let valid_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        let bare = rest.trim();
        let include_bare = if is_auth_header || is_known_auth_scheme(scheme) {
            !bare.is_empty()
        } else {
            valid_scheme && bare.len() >= 4
        };
        if include_bare {
            out.push(SecretString::new(bare));
        }
    }
}

/// Structured, secret-scrubbed error returned by [`ExternalMcpClient`] (R7).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExternalMcpClientError {
    /// Non-loopback plaintext `http://` was refused without explicit confirmation.
    #[error("refusing unconfirmed plaintext http:// endpoint on non-loopback host '{host}'")]
    InsecureHttpNotConfirmed {
        /// Host portion of the rejected URL.
        host: String,
    },
    /// Invalid configuration (blank command, invalid URL, invalid header/env name, zero timeout).
    #[error("invalid external MCP configuration: {reason}")]
    InvalidConfig {
        /// Human-readable reason (never includes secret values).
        reason: String,
    },
    /// Spawning the local stdio child process failed.
    #[error("failed to start external MCP process: {reason}")]
    SpawnFailed {
        /// Secret-scrubbed OS spawn failure detail.
        reason: String,
    },
    /// The stdio child process exited unexpectedly or closed stdout.
    #[error("external MCP process exited unexpectedly: {reason}")]
    ProcessExited {
        /// Process exit code, when reported by the OS.
        exit_code: Option<i32>,
        /// Bounded, secret-scrubbed stderr tail captured from the child process.
        stderr: String,
        /// Summary reason for disconnection.
        reason: String,
    },
    /// Request exceeded the configured bounded timeout.
    #[error("external MCP operation '{operation}' timed out after {timeout_ms} ms")]
    TimedOut {
        /// Operation name (`initialize`, `tools/list`, `tools/call`).
        operation: &'static str,
        /// Timeout budget in milliseconds.
        timeout_ms: u64,
    },
    /// HTTP network/transport failure.
    #[error("external MCP HTTP transport error: {reason}")]
    Transport {
        /// Secret-scrubbed transport error detail.
        reason: String,
    },
    /// Server rejected credentials (`401 Unauthorized` / `403 Forbidden`).
    #[error("external MCP server rejected authentication (HTTP {status}): {reason}")]
    Unauthorized {
        /// HTTP status code (`401` or `403`).
        status: u16,
        /// Secret-scrubbed response excerpt.
        reason: String,
    },
    /// Server returned another non-2xx HTTP status code.
    #[error("external MCP server returned HTTP {status}: {reason}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Secret-scrubbed response excerpt.
        reason: String,
    },
    /// Server returned malformed JSON, non-JSON-RPC 2.0, or unexpected MCP structure.
    #[error("invalid MCP protocol response: {reason}")]
    Protocol {
        /// Secret-scrubbed validation failure description.
        reason: String,
    },
    /// Server returned a JSON-RPC 2.0 error object.
    #[error("external MCP server error ({code}): {message}")]
    RpcError {
        /// JSON-RPC numeric error code.
        code: i64,
        /// Secret-scrubbed JSON-RPC error message.
        message: String,
    },
    /// Client is disconnected (shut down or failed after crash/timeout) until `reconnect` succeeds.
    #[error("external MCP client is not connected")]
    NotConnected,
}

/// Server metadata negotiated during MCP `initialize` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMcpServerInfo {
    /// Negotiated protocol version (e.g. `"2025-06-18"` or `"2025-03-26"`).
    pub protocol_version: String,
    /// Advertised `serverInfo.name`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Advertised `serverInfo.version`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// Negotiated Streamable HTTP `Mcp-Session-Id`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Whether the server advertised `capabilities.tools`.
    pub supports_tools: bool,
}

/// One tool discovered from an external MCP server via `tools/list` (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMcpTool {
    /// Raw tool name advertised by the external server.
    pub name: String,
    /// Human- and LLM-readable description (defaults to empty string when omitted).
    pub description: String,
    /// JSON Schema object for tool arguments (defaults to `{"type":"object"}`).
    pub input_schema: Value,
    /// Optional `annotations.readOnlyHint` reported by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// Optional `annotations.destructiveHint` reported by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
}

/// Result of one `tools/call` invocation on an external MCP server (R7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMcpToolCallResult {
    /// Extracted human-readable text content (or JSON fallback from `structuredContent`).
    pub text: String,
    /// Raw MCP `content` items returned by the server.
    #[serde(default)]
    pub content: Vec<Value>,
    /// Optional MCP `2025-06-18` `structuredContent` object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    /// Whether the server set `isError: true`.
    pub is_error: bool,
}

// ---------------------------------------------------------------------------
// Bounded rolling stderr capture for stdio child processes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BoundedStderr {
    bytes: Vec<u8>,
    truncated: bool,
}

impl BoundedStderr {
    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        if chunk.len() >= MAX_EXTERNAL_STDERR_BYTES {
            self.bytes.clear();
            let tail = &chunk[chunk.len() - MAX_EXTERNAL_STDERR_BYTES..];
            self.bytes.extend_from_slice(tail);
            self.truncated = true;
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(MAX_EXTERNAL_STDERR_BYTES);
        if overflow > 0 {
            self.bytes.drain(..overflow);
            self.truncated = true;
        }
        self.bytes.extend_from_slice(chunk);
    }

    fn snapshot_scrubbed(&self, secrets: &[SecretString]) -> String {
        if self.bytes.is_empty() {
            return String::new();
        }
        let raw = String::from_utf8_lossy(&self.bytes);
        let scrubbed = scrub_secrets(raw.trim(), secrets);
        if self.truncated && !scrubbed.is_empty() {
            format!("...[truncated stderr] {scrubbed}")
        } else {
            scrubbed
        }
    }
}

struct StdioConnection {
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::BufReader<ChildStdout>,
    stderr_buf: Arc<StdMutex<BoundedStderr>>,
    stderr_task: tokio::task::JoinHandle<()>,
}

impl Drop for StdioConnection {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        self.stderr_task.abort();
    }
}

struct HttpConnection {
    url: String,
    headers: Vec<(String, SecretString)>,
    agent: ureq::Agent,
    session_id: Option<String>,
    protocol_version: String,
    connected: bool,
}

enum TransportState {
    Stdio(Option<Box<StdioConnection>>),
    Http(HttpConnection),
}

struct ClientInner {
    transport: TransportState,
    server_info: Option<ExternalMcpServerInfo>,
    last_stderr: String,
    next_id: u64,
}

/// Async client for one external MCP server over `stdio` or `Streamable HTTP` (R7).
pub struct ExternalMcpClient {
    config: ExternalMcpClientConfig,
    secrets: Vec<SecretString>,
    inner: AsyncMutex<ClientInner>,
}

impl std::fmt::Debug for ExternalMcpClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match &self.config.transport {
            ExternalMcpClientTransport::Stdio { command, .. } => format!("stdio({command})"),
            ExternalMcpClientTransport::StreamableHttp { url, .. } => {
                format!("streamable_http({url})")
            }
        };
        formatter
            .debug_struct("ExternalMcpClient")
            .field("transport", &kind)
            .field("timeout", &self.config.timeout)
            .finish_non_exhaustive()
    }
}

impl ExternalMcpClient {
    /// Validates `config`, establishes the transport, and runs MCP `initialize`
    /// + `notifications/initialized` within `config.timeout` (R7).
    ///
    /// # Errors
    ///
    /// Returns [`ExternalMcpClientError`] if validation, spawn, network I/O,
    /// authentication, protocol negotiation, or timeout fails.
    pub async fn connect(config: ExternalMcpClientConfig) -> Result<Self, ExternalMcpClientError> {
        config.validate()?;
        let secrets = config.secrets();
        let transport = match &config.transport {
            ExternalMcpClientTransport::Stdio { .. } => TransportState::Stdio(None),
            ExternalMcpClientTransport::StreamableHttp { url, headers, .. } => {
                let agent = build_http_agent(url, config.timeout);
                TransportState::Http(HttpConnection {
                    url: url.trim().to_owned(),
                    headers: headers.clone(),
                    agent,
                    session_id: None,
                    protocol_version: MCP_PROTOCOL_VERSION.to_owned(),
                    connected: false,
                })
            }
        };
        let client = Self {
            config,
            secrets,
            inner: AsyncMutex::new(ClientInner {
                transport,
                server_info: None,
                last_stderr: String::new(),
                next_id: 1,
            }),
        };
        client.reconnect().await?;
        Ok(client)
    }

    /// Returns the negotiated [`ExternalMcpServerInfo`] when currently connected.
    pub async fn server_info(&self) -> Option<ExternalMcpServerInfo> {
        self.inner.lock().await.server_info.clone()
    }

    /// Reports whether the client currently holds an active initialized connection.
    pub async fn is_connected(&self) -> bool {
        let guard = self.inner.lock().await;
        match &guard.transport {
            TransportState::Stdio(slot) => slot.is_some() && guard.server_info.is_some(),
            TransportState::Http(http) => http.connected && guard.server_info.is_some(),
        }
    }

    /// Returns a secret-scrubbed snapshot of bounded stderr captured from a stdio child.
    pub async fn stderr_snapshot(&self) -> String {
        let guard = self.inner.lock().await;
        match &guard.transport {
            TransportState::Stdio(Some(conn)) => conn
                .stderr_buf
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot_scrubbed(&self.secrets),
            TransportState::Stdio(None) => guard.last_stderr.clone(),
            TransportState::Http(_) => String::new(),
        }
    }

    /// Re-establishes the transport (killing any prior stdio child or resetting
    /// the HTTP session) and performs a fresh `initialize` + `notifications/initialized`
    /// handshake (R7).
    ///
    /// # Errors
    ///
    /// Returns [`ExternalMcpClientError`] if reconnection or initialization fails.
    pub async fn reconnect(&self) -> Result<ExternalMcpServerInfo, ExternalMcpClientError> {
        let mut guard = self.inner.lock().await;
        teardown_transport(&mut guard, &self.secrets).await;

        if let TransportState::Stdio(slot) = &mut guard.transport {
            let conn = spawn_stdio_connection(&self.config, &self.secrets)?;
            *slot = Some(Box::new(conn));
        }

        let info = match initialize_locked(&mut guard, &self.config, &self.secrets).await {
            Ok(info) => info,
            Err(err) => {
                teardown_transport(&mut guard, &self.secrets).await;
                return Err(err);
            }
        };
        guard.server_info = Some(info.clone());
        Ok(info)
    }

    /// Discovers all tools exposed by the external MCP server via `tools/list`,
    /// following `nextCursor` pagination up to a safe page bound (R7).
    ///
    /// # Errors
    ///
    /// Returns [`ExternalMcpClientError`] on disconnection, timeout, HTTP/RPC error,
    /// or malformed response.
    pub async fn list_tools(&self) -> Result<Vec<ExternalMcpTool>, ExternalMcpClientError> {
        let mut guard = self.inner.lock().await;
        ensure_connected(&guard)?;

        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;

        for _ in 0..MAX_LIST_TOOLS_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = send_rpc_with_recovery(
                &mut guard,
                &self.config,
                &self.secrets,
                "tools/list",
                params,
            )
            .await?;

            let Some(tools_arr) = result.get("tools").and_then(Value::as_array) else {
                return Err(ExternalMcpClientError::Protocol {
                    reason: "tools/list response missing 'tools' array".to_owned(),
                });
            };
            for raw_tool in tools_arr {
                if let Some(tool) = parse_external_tool(raw_tool) {
                    all_tools.push(tool);
                }
            }

            let next = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match next {
                Some(next_cursor) if cursor.as_deref() != Some(next_cursor.as_str()) => {
                    cursor = Some(next_cursor);
                }
                _ => break,
            }
        }

        Ok(all_tools)
    }

    /// Invokes one tool on the external MCP server via `tools/call` within the
    /// configured bounded timeout (R7).
    ///
    /// # Errors
    ///
    /// Returns [`ExternalMcpClientError`] on empty tool name, disconnection,
    /// timeout, crash, HTTP/RPC error, or malformed response.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<ExternalMcpToolCallResult, ExternalMcpClientError> {
        let trimmed = tool_name.trim();
        if trimmed.is_empty() {
            return Err(ExternalMcpClientError::InvalidConfig {
                reason: "tool name must not be empty".to_owned(),
            });
        }
        let args = if arguments.is_null() {
            json!({})
        } else {
            arguments
        };

        let mut guard = self.inner.lock().await;
        ensure_connected(&guard)?;

        let result = send_rpc_with_recovery(
            &mut guard,
            &self.config,
            &self.secrets,
            "tools/call",
            json!({
                "name": trimmed,
                "arguments": args,
            }),
        )
        .await?;

        parse_tool_call_result(result)
    }

    /// Cleanly terminates the stdio child process or sends a best-effort HTTP
    /// `DELETE` for the active Streamable HTTP session (R7).
    pub async fn shutdown(&self) {
        let mut guard = self.inner.lock().await;
        guard.server_info = None;
        match &mut guard.transport {
            TransportState::Stdio(slot) => {
                if let Some(mut conn) = slot.take() {
                    guard.last_stderr = conn
                        .stderr_buf
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .snapshot_scrubbed(&self.secrets);
                    let _ = conn.child.start_kill();
                    let _ =
                        tokio::time::timeout(Duration::from_millis(150), conn.child.wait()).await;
                    conn.stderr_task.abort();
                }
            }
            TransportState::Http(http) => {
                http.connected = false;
                if let Some(sid) = http.session_id.take() {
                    let url = http.url.clone();
                    let headers = http.headers.clone();
                    let proto = http.protocol_version.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let cleanup = build_http_agent(&url, Duration::from_millis(250));
                        let mut req = cleanup
                            .delete(&url)
                            .header("Mcp-Session-Id", &sid)
                            .header("MCP-Protocol-Version", &proto);
                        for (name, val) in &headers {
                            req = req.header(name, val.expose());
                        }
                        let _ = req.call();
                    })
                    .await;
                }
            }
        }
    }
}

fn ensure_connected(guard: &ClientInner) -> Result<(), ExternalMcpClientError> {
    if guard.server_info.is_none() {
        return Err(ExternalMcpClientError::NotConnected);
    }
    match &guard.transport {
        TransportState::Stdio(Some(_)) => Ok(()),
        TransportState::Stdio(None) => Err(ExternalMcpClientError::NotConnected),
        TransportState::Http(http) if http.connected => Ok(()),
        TransportState::Http(_) => Err(ExternalMcpClientError::NotConnected),
    }
}

fn build_http_agent(url: &str, timeout: Duration) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .user_agent(format!("Shellune-MCP-Client/{}", env!("CARGO_PKG_VERSION")));
    if is_loopback_http_url(url) {
        builder = builder.proxy(None);
    }
    builder.build().into()
}

fn spawn_stdio_connection(
    config: &ExternalMcpClientConfig,
    secrets: &[SecretString],
) -> Result<StdioConnection, ExternalMcpClientError> {
    let ExternalMcpClientTransport::Stdio {
        command,
        args,
        cwd,
        env,
    } = &config.transport
    else {
        unreachable!("spawn_stdio_connection called for non-stdio transport");
    };

    let mut cmd = Command::new(command.trim());
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cmd.current_dir(dir);
    }
    for (key, value) in env {
        cmd.env(key, value.expose());
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: never flash a console window when launching external MCP tools.
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|error| ExternalMcpClientError::SpawnFailed {
            reason: scrub_secrets(&error.to_string(), secrets),
        })?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExternalMcpClientError::SpawnFailed {
            reason: "child process stdin pipe was unavailable".to_owned(),
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExternalMcpClientError::SpawnFailed {
            reason: "child process stdout pipe was unavailable".to_owned(),
        })?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| ExternalMcpClientError::SpawnFailed {
            reason: "child process stderr pipe was unavailable".to_owned(),
        })?;

    let stderr_buf = Arc::new(StdMutex::new(BoundedStderr::default()));
    let stderr_buf_bg = Arc::clone(&stderr_buf);
    let stderr_task = tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    stderr_buf_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(&chunk[..n]);
                }
            }
        }
    });

    Ok(StdioConnection {
        child,
        stdin,
        stdout: tokio::io::BufReader::new(stdout),
        stderr_buf,
        stderr_task,
    })
}

async fn initialize_locked(
    guard: &mut ClientInner,
    config: &ExternalMcpClientConfig,
    secrets: &[SecretString],
) -> Result<ExternalMcpServerInfo, ExternalMcpClientError> {
    let init_params = json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": config.client_name,
            "version": config.client_version,
        }
    });

    let result = send_rpc_raw(guard, config, secrets, "initialize", init_params).await?;
    let Some(obj) = result.as_object() else {
        return Err(ExternalMcpClientError::Protocol {
            reason: "initialize result is not a JSON object".to_owned(),
        });
    };
    let negotiated_proto = obj
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(MCP_PROTOCOL_VERSION)
        .to_owned();
    let server_info_obj = obj.get("serverInfo").and_then(Value::as_object);
    let server_name = server_info_obj
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let server_version = server_info_obj
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let supports_tools = obj
        .get("capabilities")
        .and_then(Value::as_object)
        .is_some_and(|caps| caps.contains_key("tools"));

    let session_id = match &mut guard.transport {
        TransportState::Http(http) => {
            http.protocol_version = negotiated_proto.clone();
            http.session_id.clone()
        }
        TransportState::Stdio(_) => None,
    };

    // Best-effort `notifications/initialized` per MCP 2025-06-18 lifecycle.
    send_notification_raw(guard, config, secrets, "notifications/initialized", None).await?;

    if let TransportState::Http(http) = &mut guard.transport {
        http.connected = true;
    }

    Ok(ExternalMcpServerInfo {
        protocol_version: negotiated_proto,
        server_name,
        server_version,
        session_id,
        supports_tools,
    })
}

async fn teardown_transport(guard: &mut ClientInner, secrets: &[SecretString]) {
    guard.server_info = None;
    match &mut guard.transport {
        TransportState::Stdio(slot) => {
            if let Some(mut conn) = slot.take() {
                let _ = conn.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(100), conn.child.wait()).await;
                let _ =
                    tokio::time::timeout(Duration::from_millis(50), &mut conn.stderr_task).await;
                conn.stderr_task.abort();
                guard.last_stderr = conn
                    .stderr_buf
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .snapshot_scrubbed(secrets);
            }
        }
        TransportState::Http(http) => {
            http.connected = false;
            http.session_id = None;
            http.protocol_version = MCP_PROTOCOL_VERSION.to_owned();
        }
    }
}

async fn send_rpc_with_recovery(
    guard: &mut ClientInner,
    config: &ExternalMcpClientConfig,
    secrets: &[SecretString],
    method: &'static str,
    params: Value,
) -> Result<Value, ExternalMcpClientError> {
    let had_http_session = matches!(
        &guard.transport,
        TransportState::Http(http) if http.session_id.is_some()
    );
    match send_rpc_raw(guard, config, secrets, method, params.clone()).await {
        Ok(val) => Ok(val),
        Err(ExternalMcpClientError::HttpStatus { status: 404, .. }) if had_http_session => {
            // Transparent single re-initialize when a Streamable HTTP server drops a stale session.
            // Tear down first so any failed re-initialize leaves `is_connected() == false`.
            teardown_transport(guard, secrets).await;
            let info = match initialize_locked(guard, config, secrets).await {
                Ok(info) => info,
                Err(err) => {
                    teardown_transport(guard, secrets).await;
                    return Err(err);
                }
            };
            guard.server_info = Some(info);
            send_rpc_raw(guard, config, secrets, method, params).await
        }
        Err(err) => Err(err),
    }
}

async fn send_rpc_raw(
    guard: &mut ClientInner,
    config: &ExternalMcpClientConfig,
    secrets: &[SecretString],
    method: &'static str,
    params: Value,
) -> Result<Value, ExternalMcpClientError> {
    let id = guard.next_id;
    guard.next_id = guard.next_id.saturating_add(1);
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });

    match &mut guard.transport {
        TransportState::Stdio(slot) => {
            let Some(conn) = slot.as_mut() else {
                return Err(ExternalMcpClientError::NotConnected);
            };
            let timeout = config.timeout;
            let timeout_ms = u64::try_from(timeout.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            let exchange =
                stdio_rpc_exchange(&mut conn.stdin, &mut conn.stdout, id, &payload, secrets);
            match tokio::time::timeout(timeout, exchange).await {
                Ok(Ok(result)) => Ok(result),
                Ok(Err(StdioExchangeError::EofOrBrokenPipe(reason))) => {
                    let exited =
                        disconnect_stdio_after_exit(slot, &mut guard.last_stderr, secrets, reason)
                            .await;
                    guard.server_info = None;
                    Err(exited)
                }
                Ok(Err(StdioExchangeError::FramingCorrupted(reason))) => {
                    teardown_transport(guard, secrets).await;
                    Err(ExternalMcpClientError::Protocol { reason })
                }
                Ok(Err(StdioExchangeError::Protocol(reason))) => {
                    Err(ExternalMcpClientError::Protocol { reason })
                }
                Ok(Err(StdioExchangeError::Rpc { code, message })) => {
                    Err(ExternalMcpClientError::RpcError { code, message })
                }
                Err(_) => {
                    // Timed out while waiting for a response; terminate the stalled child so
                    // stale frames cannot desynchronize future calls and zero processes leak.
                    teardown_transport(guard, secrets).await;
                    Err(ExternalMcpClientError::TimedOut {
                        operation: method,
                        timeout_ms,
                    })
                }
            }
        }
        TransportState::Http(http) => {
            let is_init = method == "initialize";
            let timeout = config.timeout;
            let timeout_ms = u64::try_from(timeout.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            let url = http.url.clone();
            let headers = http.headers.clone();
            let agent = http.agent.clone();
            let session_id = if is_init {
                None
            } else {
                http.session_id.clone()
            };
            let protocol_version = if is_init {
                None
            } else {
                Some(http.protocol_version.clone())
            };
            let secrets_owned = secrets.to_vec();

            let task = tokio::task::spawn_blocking(move || {
                send_http_post_blocking(
                    &agent,
                    &url,
                    &headers,
                    session_id.as_deref(),
                    protocol_version.as_deref(),
                    &payload,
                    Some(id),
                    &secrets_owned,
                    method,
                    timeout_ms,
                )
            });

            let outcome = tokio::time::timeout(timeout, task)
                .await
                .map_err(|_| ExternalMcpClientError::TimedOut {
                    operation: method,
                    timeout_ms,
                })?
                .map_err(|join_err| ExternalMcpClientError::Transport {
                    reason: scrub_secrets(&join_err.to_string(), secrets),
                })??;

            if let Some(sid) = outcome.session_id
                && (is_init || http.session_id.is_none())
            {
                http.session_id = Some(sid);
            }
            if let Some(proto) = outcome.protocol_version
                && (is_init || http.protocol_version.is_empty())
            {
                http.protocol_version = proto;
            }

            let Some(msg) = outcome.message else {
                return Err(ExternalMcpClientError::Protocol {
                    reason: format!("empty JSON-RPC response body for '{method}'"),
                });
            };
            extract_jsonrpc_result(msg, secrets)
        }
    }
}

async fn send_notification_raw(
    guard: &mut ClientInner,
    config: &ExternalMcpClientConfig,
    secrets: &[SecretString],
    method: &'static str,
    params: Option<Value>,
) -> Result<(), ExternalMcpClientError> {
    let mut obj = serde_json::Map::new();
    obj.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
    obj.insert("method".to_owned(), Value::String(method.to_owned()));
    if let Some(p) = params {
        obj.insert("params".to_owned(), p);
    }
    let payload = Value::Object(obj);

    match &mut guard.transport {
        TransportState::Stdio(slot) => {
            let Some(conn) = slot.as_mut() else {
                return Err(ExternalMcpClientError::NotConnected);
            };
            let timeout = config.timeout;
            let timeout_ms = u64::try_from(timeout.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            let write_fut = write_jsonrpc_line(&mut conn.stdin, &payload);
            match tokio::time::timeout(timeout, write_fut).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => {
                    let exited = disconnect_stdio_after_exit(
                        slot,
                        &mut guard.last_stderr,
                        secrets,
                        scrub_secrets(&err.to_string(), secrets),
                    )
                    .await;
                    guard.server_info = None;
                    Err(exited)
                }
                Err(_) => {
                    teardown_transport(guard, secrets).await;
                    Err(ExternalMcpClientError::TimedOut {
                        operation: method,
                        timeout_ms,
                    })
                }
            }
        }
        TransportState::Http(http) => {
            let timeout = config.timeout;
            let timeout_ms = u64::try_from(timeout.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            let url = http.url.clone();
            let headers = http.headers.clone();
            let agent = http.agent.clone();
            let session_id = http.session_id.clone();
            let protocol_version = Some(http.protocol_version.clone());
            let secrets_owned = secrets.to_vec();

            let task = tokio::task::spawn_blocking(move || {
                send_http_post_blocking(
                    &agent,
                    &url,
                    &headers,
                    session_id.as_deref(),
                    protocol_version.as_deref(),
                    &payload,
                    None,
                    &secrets_owned,
                    method,
                    timeout_ms,
                )
            });

            let _ = tokio::time::timeout(timeout, task)
                .await
                .map_err(|_| ExternalMcpClientError::TimedOut {
                    operation: method,
                    timeout_ms,
                })?
                .map_err(|join_err| ExternalMcpClientError::Transport {
                    reason: scrub_secrets(&join_err.to_string(), secrets),
                })??;
            Ok(())
        }
    }
}

async fn disconnect_stdio_after_exit(
    slot: &mut Option<Box<StdioConnection>>,
    last_stderr: &mut String,
    secrets: &[SecretString],
    reason: String,
) -> ExternalMcpClientError {
    let Some(mut conn) = slot.take() else {
        return ExternalMcpClientError::NotConnected;
    };
    let exit_code = match conn.child.try_wait() {
        Ok(Some(status)) => status.code(),
        _ => match tokio::time::timeout(STDIO_POST_EOF_EXIT_WAIT, conn.child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => {
                let _ = conn.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(100), conn.child.wait()).await;
                None
            }
        },
    };
    // Allow background stderr drain task a bounded window to finish reading buffered output.
    let _ = tokio::time::timeout(STDIO_POST_EOF_STDERR_WAIT, &mut conn.stderr_task).await;
    conn.stderr_task.abort();
    let stderr = conn
        .stderr_buf
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .snapshot_scrubbed(secrets);
    *last_stderr = stderr.clone();
    ExternalMcpClientError::ProcessExited {
        exit_code,
        stderr,
        reason: scrub_secrets(&reason, secrets),
    }
}

#[derive(Debug)]
enum StdioExchangeError {
    EofOrBrokenPipe(String),
    FramingCorrupted(String),
    Protocol(String),
    Rpc { code: i64, message: String },
}

async fn write_jsonrpc_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &Value,
) -> std::io::Result<()> {
    let mut encoded = serde_json::to_vec(payload)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await
}

async fn stdio_rpc_exchange<W, R>(
    writer: &mut W,
    reader: &mut R,
    expected_id: u64,
    payload: &Value,
    secrets: &[SecretString],
) -> Result<Value, StdioExchangeError>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    write_jsonrpc_line(writer, payload).await.map_err(|err| {
        StdioExchangeError::EofOrBrokenPipe(scrub_secrets(&err.to_string(), secrets))
    })?;

    let mut skipped = 0usize;
    loop {
        let Some(raw_line) = read_bounded_line(reader, MAX_EXTERNAL_RESPONSE_BYTES)
            .await
            .map_err(|err| match err {
                BoundedLineError::Io(io_err) => {
                    StdioExchangeError::EofOrBrokenPipe(scrub_secrets(&io_err.to_string(), secrets))
                }
                BoundedLineError::TooLong => StdioExchangeError::FramingCorrupted(format!(
                    "stdio JSON-RPC message exceeded {MAX_EXTERNAL_RESPONSE_BYTES}-byte limit"
                )),
            })?
        else {
            return Err(StdioExchangeError::EofOrBrokenPipe(
                "external MCP process closed stdout".to_owned(),
            ));
        };

        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|err| {
            StdioExchangeError::FramingCorrupted(scrub_secrets(
                &format!("malformed JSON-RPC line from stdio server: {err}"),
                secrets,
            ))
        })?;
        let Some(obj) = parsed.as_object() else {
            return Err(StdioExchangeError::FramingCorrupted(
                "stdio JSON-RPC frame is not a JSON object".to_owned(),
            ));
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(StdioExchangeError::FramingCorrupted(
                "stdio response is missing jsonrpc \"2.0\"".to_owned(),
            ));
        }
        // Ignore asynchronous server notifications or unrelated responses while waiting for our id.
        let id_matches = obj
            .get("id")
            .and_then(Value::as_u64)
            .is_some_and(|got| got == expected_id);
        if !id_matches {
            skipped += 1;
            if skipped > MAX_SKIPPED_STDIO_MESSAGES {
                return Err(StdioExchangeError::FramingCorrupted(
                    "exceeded maximum skipped stdio messages before receiving RPC reply".to_owned(),
                ));
            }
            continue;
        }

        return match extract_jsonrpc_result(parsed, secrets) {
            Ok(result) => Ok(result),
            Err(ExternalMcpClientError::RpcError { code, message }) => {
                Err(StdioExchangeError::Rpc { code, message })
            }
            Err(ExternalMcpClientError::Protocol { reason }) => {
                Err(StdioExchangeError::Protocol(reason))
            }
            Err(other) => Err(StdioExchangeError::Protocol(other.to_string())),
        };
    }
}

enum BoundedLineError {
    Io(std::io::Error),
    TooLong,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, BoundedLineError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(BoundedLineError::Io)?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                reader.consume(take);
                return Err(BoundedLineError::TooLong);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            reader.consume(len);
            return Err(BoundedLineError::TooLong);
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }

    String::from_utf8(buf).map(Some).map_err(|err| {
        BoundedLineError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })
}

struct HttpRpcOutcome {
    session_id: Option<String>,
    protocol_version: Option<String>,
    message: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
fn send_http_post_blocking(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, SecretString)],
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    payload: &Value,
    expected_id: Option<u64>,
    secrets: &[SecretString],
    operation: &'static str,
    timeout_ms: u64,
) -> Result<HttpRpcOutcome, ExternalMcpClientError> {
    let body_bytes =
        serde_json::to_vec(payload).map_err(|err| ExternalMcpClientError::InvalidConfig {
            reason: scrub_secrets(&err.to_string(), secrets),
        })?;

    let mut req = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    for (name, value) in headers {
        req = req.header(name, value.expose());
    }
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(proto) = protocol_version {
        req = req.header("MCP-Protocol-Version", proto);
    }

    let response = req.send(&body_bytes).map_err(|error| {
        if matches!(error, ureq::Error::Timeout(_)) {
            ExternalMcpClientError::TimedOut {
                operation,
                timeout_ms,
            }
        } else {
            ExternalMcpClientError::Transport {
                reason: scrub_secrets(&error.to_string(), secrets),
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
        return Ok(HttpRpcOutcome {
            session_id: resp_session_id,
            protocol_version: resp_proto,
            message: None,
        });
    }

    if status == 200 && content_type.contains("text/event-stream") {
        let reader = BufReader::new(
            response
                .into_body()
                .into_reader()
                .take(MAX_EXTERNAL_RESPONSE_BYTES as u64),
        );
        let message = read_sse_jsonrpc_message_incremental(
            reader,
            expected_id,
            secrets,
            operation,
            timeout_ms,
        )?;
        return Ok(HttpRpcOutcome {
            session_id: resp_session_id,
            protocol_version: resp_proto,
            message,
        });
    }

    let mut raw_body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_EXTERNAL_RESPONSE_BYTES as u64)
        .read_to_end(&mut raw_body)
        .map_err(|error| ExternalMcpClientError::Transport {
            reason: scrub_secrets(&error.to_string(), secrets),
        })?;

    if status == 401 || status == 403 {
        let excerpt = scrub_secrets(&truncate_reason(&raw_body), secrets);
        return Err(ExternalMcpClientError::Unauthorized {
            status,
            reason: if excerpt.is_empty() {
                "authentication failed".to_owned()
            } else {
                excerpt
            },
        });
    }
    if status != 200 {
        let excerpt = scrub_secrets(&truncate_reason(&raw_body), secrets);
        return Err(ExternalMcpClientError::HttpStatus {
            status,
            reason: if excerpt.is_empty() {
                format!("unexpected HTTP {status}")
            } else {
                excerpt
            },
        });
    }

    // Notifications may return HTTP 200 with an empty body on some servers.
    if expected_id.is_none() && raw_body.iter().all(u8::is_ascii_whitespace) {
        return Ok(HttpRpcOutcome {
            session_id: resp_session_id,
            protocol_version: resp_proto,
            message: None,
        });
    }

    let message = serde_json::from_slice::<Value>(&raw_body).map_err(|error| {
        ExternalMcpClientError::Protocol {
            reason: scrub_secrets(
                &format!("malformed JSON response from HTTP MCP server: {error}"),
                secrets,
            ),
        }
    })?;

    Ok(HttpRpcOutcome {
        session_id: resp_session_id,
        protocol_version: resp_proto,
        message: Some(message),
    })
}

fn read_sse_jsonrpc_message_incremental<R: BufRead>(
    mut reader: R,
    expected_id: Option<u64>,
    secrets: &[SecretString],
    operation: &'static str,
    timeout_ms: u64,
) -> Result<Option<Value>, ExternalMcpClientError> {
    let mut current_data: Vec<String> = Vec::new();
    let mut fallback: Option<Value> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|err| {
            if err.kind() == std::io::ErrorKind::TimedOut
                || err.kind() == std::io::ErrorKind::WouldBlock
            {
                ExternalMcpClientError::TimedOut {
                    operation,
                    timeout_ms,
                }
            } else {
                ExternalMcpClientError::Transport {
                    reason: scrub_secrets(&err.to_string(), secrets),
                }
            }
        })?;
        if read == 0 {
            if !current_data.is_empty() {
                let frame = current_data.join("\n");
                if let Some(matched) =
                    inspect_sse_frame(&frame, expected_id, secrets, &mut fallback)?
                {
                    return Ok(Some(matched));
                }
            }
            break;
        }
        let trimmed_line = line.trim_end_matches(['\r', '\n']);
        if trimmed_line.is_empty() {
            if !current_data.is_empty() {
                let frame = current_data.join("\n");
                current_data.clear();
                if let Some(matched) =
                    inspect_sse_frame(&frame, expected_id, secrets, &mut fallback)?
                {
                    return Ok(Some(matched));
                }
            }
            continue;
        }
        if let Some(rest) = trimmed_line.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            current_data.push(value.to_owned());
        }
    }

    if expected_id.is_none() {
        return Ok(fallback);
    }
    fallback
        .map(Some)
        .ok_or_else(|| ExternalMcpClientError::Protocol {
            reason: "SSE stream contained no matching JSON-RPC response frame".to_owned(),
        })
}

fn inspect_sse_frame(
    frame: &str,
    expected_id: Option<u64>,
    secrets: &[SecretString],
    fallback: &mut Option<Value>,
) -> Result<Option<Value>, ExternalMcpClientError> {
    let trimmed = frame.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Ok(None);
    }
    let parsed: Value =
        serde_json::from_str(trimmed).map_err(|err| ExternalMcpClientError::Protocol {
            reason: scrub_secrets(&format!("malformed SSE JSON-RPC frame: {err}"), secrets),
        })?;
    if let Some(target_id) = expected_id {
        if parsed.get("id").and_then(Value::as_u64) == Some(target_id) {
            return Ok(Some(parsed));
        }
        if parsed.get("result").is_some() || parsed.get("error").is_some() {
            *fallback = Some(parsed);
        }
        Ok(None)
    } else {
        Ok(Some(parsed))
    }
}

fn extract_jsonrpc_result(
    message: Value,
    secrets: &[SecretString],
) -> Result<Value, ExternalMcpClientError> {
    let Some(obj) = message.as_object() else {
        return Err(ExternalMcpClientError::Protocol {
            reason: "JSON-RPC response is not an object".to_owned(),
        });
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(ExternalMcpClientError::Protocol {
            reason: "response is not JSON-RPC 2.0".to_owned(),
        });
    }
    if let Some(err_obj) = obj.get("error").and_then(Value::as_object) {
        let code = err_obj
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or(-32000);
        let raw_msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("JSON-RPC error");
        return Err(ExternalMcpClientError::RpcError {
            code,
            message: scrub_secrets(raw_msg, secrets),
        });
    }
    obj.get("result")
        .cloned()
        .ok_or_else(|| ExternalMcpClientError::Protocol {
            reason: "JSON-RPC response missing both 'result' and 'error'".to_owned(),
        })
}

fn parse_external_tool(value: &Value) -> Option<ExternalMcpTool> {
    let obj = value.as_object()?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let input_schema = obj
        .get("inputSchema")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    let annotations = obj.get("annotations").and_then(Value::as_object);
    let read_only_hint = annotations
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(Value::as_bool);
    let destructive_hint = annotations
        .and_then(|a| a.get("destructiveHint"))
        .and_then(Value::as_bool);
    Some(ExternalMcpTool {
        name,
        description,
        input_schema,
        read_only_hint,
        destructive_hint,
    })
}

fn parse_tool_call_result(
    value: Value,
) -> Result<ExternalMcpToolCallResult, ExternalMcpClientError> {
    let Some(obj) = value.as_object() else {
        return Err(ExternalMcpClientError::Protocol {
            reason: "tools/call result is not a JSON object".to_owned(),
        });
    };
    let is_error = obj.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let content = obj
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let structured_content = obj.get("structuredContent").cloned();

    let mut text_parts = Vec::new();
    for item in &content {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            text_parts.push(text.to_owned());
        } else if let Some(resource_text) = item
            .get("resource")
            .and_then(|r| r.get("text"))
            .and_then(Value::as_str)
        {
            text_parts.push(resource_text.to_owned());
        } else if let Ok(compact) = serde_json::to_string(item) {
            text_parts.push(compact);
        }
    }
    let text = if !text_parts.is_empty() {
        text_parts.join("\n")
    } else if let Some(ref structured) = structured_content {
        serde_json::to_string_pretty(structured).unwrap_or_default()
    } else {
        String::new()
    };

    Ok(ExternalMcpToolCallResult {
        text,
        content,
        structured_content,
        is_error,
    })
}

fn truncate_reason(raw_body: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw_body);
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let taken: String = chars.by_ref().take(512).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

fn scrub_secrets(text: &str, secrets: &[SecretString]) -> String {
    let mut ordered: Vec<&str> = secrets
        .iter()
        .map(SecretString::expose)
        .filter(|s| !s.is_empty())
        .collect();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for raw in ordered {
        if out.contains(raw) {
            out = out.replace(raw, "<redacted>");
        }
    }
    redact_sensitive_text(&out, &[]).text
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn bounded_stderr_retains_tail_and_scrubs_secrets() {
        let secret = SecretString::new("super-secret-env-token-xyz");
        let mut buf = BoundedStderr::default();
        buf.push(&vec![b'a'; MAX_EXTERNAL_STDERR_BYTES + 200]);
        buf.push(b"\nfatal: auth failed with super-secret-env-token-xyz\n");
        let snap = buf.snapshot_scrubbed(&[secret]);
        assert!(snap.starts_with("...[truncated stderr] "), "{snap}");
        assert!(!snap.contains("super-secret-env-token-xyz"), "{snap}");
        assert!(snap.contains("<redacted>"), "{snap}");
    }

    #[test]
    fn non_loopback_http_guard_rejects_unconfirmed_and_allows_loopback_or_confirmed() {
        let unconfirmed = ExternalMcpClientConfig::streamable_http(
            "http://10.20.30.40:8080/mcp",
            false,
            Vec::new(),
        );
        assert_eq!(
            unconfirmed.validate(),
            Err(ExternalMcpClientError::InsecureHttpNotConfirmed {
                host: "10.20.30.40".to_owned(),
            })
        );

        let confirmed = ExternalMcpClientConfig::streamable_http(
            "http://10.20.30.40:8080/mcp",
            true,
            Vec::new(),
        );
        assert!(confirmed.validate().is_ok());

        let loopback = ExternalMcpClientConfig::streamable_http(
            "http://127.0.0.1:9999/mcp",
            false,
            Vec::new(),
        );
        assert!(loopback.validate().is_ok());

        let https = ExternalMcpClientConfig::streamable_http(
            "https://mcp.example.com/v1",
            false,
            Vec::new(),
        );
        assert!(https.validate().is_ok());
    }

    #[tokio::test]
    async fn stdio_exchange_skips_notifications_and_enforces_line_limit() {
        let (mut client_write, server_read) = tokio::io::duplex(4096);
        let (mut server_write, client_read) = tokio::io::duplex(4096);
        let mut client_reader = tokio::io::BufReader::new(client_read);

        let server_task = tokio::spawn(async move {
            let mut reader = tokio::io::BufReader::new(server_read);
            let mut line = String::new();
            let _ = reader.read_line(&mut line).await;
            // Send an unrelated server notification first, then the real response.
            let _ = server_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"data\":\"hi\"}}\n",
                )
                .await;
            let _ = server_write
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n")
                .await;
            let _ = server_write.flush().await;
        });

        let res = stdio_rpc_exchange(
            &mut client_write,
            &mut client_reader,
            7,
            &json!({"jsonrpc":"2.0","id":7,"method":"ping","params":{}}),
            &[],
        )
        .await
        .expect("rpc succeeds");
        server_task.await.expect("server join");
        assert_eq!(res, json!({"ok": true}));

        // Verify read_bounded_line rejects lines over the cap without panicking.
        let oversized = vec![b'x'; 128];
        let mut cur = tokio::io::BufReader::new(std::io::Cursor::new(oversized));
        assert!(matches!(
            read_bounded_line(&mut cur, 64).await,
            Err(BoundedLineError::TooLong)
        ));
    }

    #[test]
    fn http_header_secrets_extract_bare_credentials_and_scrub_longest_first() {
        let cfg = ExternalMcpClientConfig::streamable_http(
            "https://mcp.example.com/mcp",
            false,
            vec![
                (
                    "Authorization".to_owned(),
                    SecretString::new("Bearer bare-jwt-token-999"),
                ),
                (
                    "X-Basic".to_owned(),
                    SecretString::new("Basic dXNlcjpwYXNzMTIz"),
                ),
                (
                    "X-Api-Key".to_owned(),
                    SecretString::new("ApiKey custom-key-abc"),
                ),
                (
                    "X-Token".to_owned(),
                    SecretString::new("Token short-tok-42"),
                ),
            ],
        );
        let secrets = cfg.secrets();
        // Full header value scrubbed cleanly (longest-first so "Bearer " does not linger).
        let full_scrubbed = scrub_secrets("rejected: Bearer bare-jwt-token-999", &secrets);
        assert_eq!(full_scrubbed, "rejected: <redacted>");

        // Bare tokens echoed without scheme prefix are also scrubbed.
        let bare_echo = scrub_secrets(
            "invalid bare-jwt-token-999 / dXNlcjpwYXNzMTIz / custom-key-abc / short-tok-42",
            &secrets,
        );
        for leaked in [
            "bare-jwt-token-999",
            "dXNlcjpwYXNzMTIz",
            "custom-key-abc",
            "short-tok-42",
        ] {
            assert!(!bare_echo.contains(leaked), "leaked {leaked}: {bare_echo}");
        }
        assert!(bare_echo.contains("<redacted>"), "{bare_echo}");
    }

    #[test]
    fn incremental_sse_returns_immediately_on_matching_id_without_waiting_for_eof() {
        struct OpenSseReader {
            chunks: std::collections::VecDeque<&'static [u8]>,
        }
        impl Read for OpenSseReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.chunks.pop_front() {
                    Some(chunk) => {
                        let n = chunk.len().min(buf.len());
                        buf[..n].copy_from_slice(&chunk[..n]);
                        Ok(n)
                    }
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "stream stayed open after response frame",
                    )),
                }
            }
        }

        let reader = BufReader::new(OpenSseReader {
            chunks: std::collections::VecDeque::from([
                b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\n\n"
                    .as_slice(),
                b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"ok\":true}}\n\n"
                    .as_slice(),
            ]),
        });

        let msg = read_sse_jsonrpc_message_incremental(reader, Some(9), &[], "tools/call", 500)
            .expect("must return immediately once matching id frame arrives")
            .expect("json-rpc object");
        assert_eq!(msg["id"], 9);
        assert_eq!(msg["result"]["ok"], true);
    }

    #[tokio::test]
    async fn stdio_exchange_flags_corrupted_framing_for_teardown() {
        let (mut client_write, server_read) = tokio::io::duplex(4096);
        let (mut server_write, client_read) = tokio::io::duplex(4096);
        let mut client_reader = tokio::io::BufReader::new(client_read);

        let server_task = tokio::spawn(async move {
            let mut reader = tokio::io::BufReader::new(server_read);
            let mut line = String::new();
            let _ = reader.read_line(&mut line).await;
            let _ = server_write.write_all(b"not-valid-json-garbage\n").await;
            let _ = server_write.flush().await;
        });

        let err = stdio_rpc_exchange(
            &mut client_write,
            &mut client_reader,
            1,
            &json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{}}),
            &[],
        )
        .await
        .expect_err("corrupted framing must fail");
        server_task.await.expect("join");
        assert!(
            matches!(err, StdioExchangeError::FramingCorrupted(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn failed_reconnect_tears_down_stdio_child_slot() {
        let sentinel = std::env::temp_dir().join(format!(
            "shellune-mcp-reconn-fail-{}-{}.flag",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_file(&sentinel);
        let sentinel_str = sentinel.to_string_lossy().to_string();

        #[cfg(windows)]
        let (cmd, args) = (
            "powershell.exe".to_owned(),
            vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                concat!(
                    "if (Test-Path -LiteralPath $env:SENTINEL_FLAG) { ",
                    "$null = [Console]::In.ReadLine(); [Console]::Out.WriteLine('corrupt-init'); Start-Sleep -Seconds 30 ",
                    "} else { ",
                    "New-Item -ItemType File -Path $env:SENTINEL_FLAG -Force | Out-Null; ",
                    "while (($line = [Console]::In.ReadLine()) -ne $null) { ",
                    "if ([string]::IsNullOrWhiteSpace($line)) { continue } ",
                    "$msg = $line | ConvertFrom-Json; ",
                    "if ($msg.method -eq 'initialize') { ",
                    "[Console]::Out.WriteLine(('{\"jsonrpc\":\"2.0\",\"id\":' + $msg.id + ',\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"ok-once\",\"version\":\"1\"}}}')) ",
                    "} } }"
                )
                .to_owned(),
            ],
        );
        #[cfg(not(windows))]
        let (cmd, args) = (
            "sh".to_owned(),
            vec![
                "-c".to_owned(),
                concat!(
                    "if [ -f \"$SENTINEL_FLAG\" ]; then ",
                    "read -r _; printf 'corrupt-init\\n'; sleep 30; ",
                    "else : > \"$SENTINEL_FLAG\"; ",
                    "while IFS= read -r line; do ",
                    "id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p'); ",
                    "case \"$line\" in *'\"method\":\"initialize\"'*) ",
                    "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"ok-once\",\"version\":\"1\"}}}\\n' \"$id\" ;; ",
                    "esac; done; fi"
                )
                .to_owned(),
            ],
        );

        let cfg = ExternalMcpClientConfig::stdio(
            cmd,
            args,
            None,
            vec![("SENTINEL_FLAG".to_owned(), SecretString::new(sentinel_str))],
        )
        .with_timeout(Duration::from_secs(10));

        let client = ExternalMcpClient::connect(cfg)
            .await
            .expect("first connect succeeds");
        assert!(client.is_connected().await);

        // Second connect via reconnect() hits corrupt initialize and must tear down the child slot.
        let err = client
            .reconnect()
            .await
            .expect_err("second reconnect must fail");
        assert!(
            matches!(err, ExternalMcpClientError::Protocol { .. }),
            "{err:?}"
        );
        assert!(!client.is_connected().await);
        {
            let guard = client.inner.lock().await;
            assert!(
                matches!(guard.transport, TransportState::Stdio(None)),
                "stdio child slot must be torn down after failed reconnect"
            );
            assert!(guard.server_info.is_none());
        }

        let _ = std::fs::remove_file(&sentinel);
    }
}
