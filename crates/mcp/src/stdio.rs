//! Lightweight `stdio` bridge client and one-click client configuration helpers (R7).
//!
//! Invoked by `shellune mcp-stdio --url http://127.0.0.1:<port>/mcp` with the
//! Bearer Token read from the environment (`SHELLUNE_MCP_TOKEN` by default,
//! never passed on the command line).
//!
//! Strict transport discipline:
//! * `stdin` reads newline-delimited JSON-RPC 2.0 messages;
//! * `stdout` emits ONLY valid newline-delimited JSON-RPC 2.0 messages;
//! * all diagnostic messages go strictly to `stderr` with the Bearer Token redacted;
//! * non-loopback endpoint URLs are rejected before any request is sent;
//! * HTTP connections bypass environment proxies (`proxy(None)`) so localhost
//!   traffic never leaves the machine.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use shellune_core::SecretString;

use crate::error::{McpProbeError, StdioBridgeError, redact_secret};
use crate::protocol::{MCP_PROTOCOL_VERSION, jsonrpc_error};
use crate::security::{is_ipv4_loopback_http_url, is_loopback_http_url};

/// Default environment variable holding the Bearer Token for `shellune mcp-stdio`.
pub const DEFAULT_TOKEN_ENV: &str = "SHELLUNE_MCP_TOKEN";

/// Default per-request HTTP timeout for the `stdio` bridge (exceeds the 120s
/// interactive approval window so pending approvals do not time out prematurely).
pub const DEFAULT_STDIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

/// Default total timeout for [`probe_local_mcp_endpoint`] (`initialize` + `ping`).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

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

/// Runs the `stdio` <-> Streamable HTTP MCP bridge on the process's standard
/// streams (`stdin`, `stdout`, `stderr`) until `stdin` reaches EOF (R7).
///
/// # Errors
///
/// Returns [`StdioBridgeError`] if configuration validation or stdio I/O fails.
pub fn run_stdio_bridge(config: &StdioBridgeConfig) -> Result<(), StdioBridgeError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let stderr = io::stderr();
    run_stdio_bridge_with_io(config, stdin.lock(), stdout.lock(), stderr.lock())
}

/// Runs the `stdio` <-> Streamable HTTP MCP bridge over injectable streams
/// (`reader`, `writer`, `stderr`) so integration tests can verify exact
/// stdin/stdout JSON-RPC framing and stderr-only logging without spawning a child.
///
/// # Errors
///
/// Returns [`StdioBridgeError`] if configuration validation or stream I/O fails.
#[allow(clippy::too_many_lines)]
pub fn run_stdio_bridge_with_io<R, W, E>(
    config: &StdioBridgeConfig,
    mut reader: R,
    mut writer: W,
    mut stderr: E,
) -> Result<(), StdioBridgeError>
where
    R: BufRead,
    W: Write,
    E: Write,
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

    let auth_header = format!("Bearer {}", config.token.expose());
    let mut session_id: Option<String> = None;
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

        let request_id = extract_jsonrpc_id(trimmed);

        let mut req = agent
            .post(&config.endpoint_url)
            .header("Authorization", &auth_header)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }

        let response = match req.send(trimmed.as_bytes()) {
            Ok(resp) => resp,
            Err(error) => {
                let safe_err = redact_secret(&error.to_string(), &config.token);
                let _ = writeln!(stderr, "[shellune-mcp-stdio] transport error: {safe_err}");
                let _ = stderr.flush();
                if let Some(id) = request_id {
                    let err_msg = jsonrpc_error(
                        id,
                        -32000,
                        &format!("MCP bridge could not reach local server: {safe_err}"),
                    );
                    write_json_line(&mut writer, &err_msg)?;
                }
                continue;
            }
        };

        let status = response.status().as_u16();
        if let Some(sid) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if status == 202 || status == 204 {
            continue;
        }

        let mut body_bytes = Vec::new();
        let read_result = response
            .into_body()
            .into_reader()
            .take(MAX_BRIDGE_RESPONSE_BYTES)
            .read_to_end(&mut body_bytes);
        if let Err(error) = read_result {
            let safe_err = redact_secret(&error.to_string(), &config.token);
            let _ = writeln!(
                stderr,
                "[shellune-mcp-stdio] failed reading response: {safe_err}"
            );
            let _ = stderr.flush();
            if let Some(id) = request_id {
                let err_msg = jsonrpc_error(
                    id,
                    -32000,
                    &format!("MCP bridge failed reading server response: {safe_err}"),
                );
                write_json_line(&mut writer, &err_msg)?;
            }
            continue;
        }

        if status == 200 {
            if content_type.contains("text/event-stream") {
                for payload in parse_sse_data_frames(&body_bytes) {
                    if let Ok(value) = serde_json::from_str::<Value>(&payload) {
                        write_json_line(&mut writer, &value)?;
                    }
                }
            } else if !body_bytes.is_empty() {
                match serde_json::from_slice::<Value>(&body_bytes) {
                    Ok(value) => write_json_line(&mut writer, &value)?,
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "[shellune-mcp-stdio] invalid JSON from server: {error}"
                        );
                        let _ = stderr.flush();
                    }
                }
            }
            continue;
        }

        let body_preview = redact_secret(&String::from_utf8_lossy(&body_bytes), &config.token);
        let _ = writeln!(
            stderr,
            "[shellune-mcp-stdio] server rejected request with HTTP {status}: {}",
            body_preview.trim()
        );
        let _ = stderr.flush();

        if let Some(id) = request_id {
            // If the server already returned a valid JSON-RPC error object, forward it.
            if let Ok(value) = serde_json::from_slice::<Value>(&body_bytes)
                && value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && value.get("error").is_some()
            {
                write_json_line(&mut writer, &value)?;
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
                write_json_line(&mut writer, &err_msg)?;
            }
        }
    }

    // Best-effort clean session termination on EOF.
    if let Some(sid) = session_id.as_deref() {
        let _ = agent
            .delete(&config.endpoint_url)
            .header("Authorization", &auth_header)
            .header("Mcp-Session-Id", sid)
            .call();
    }

    Ok(())
}

fn extract_jsonrpc_id(raw: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(raw).ok()?;
    value.as_object()?.get("id").cloned()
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

/// Supported external MCP client configuration presets (R7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McpClientPreset {
    /// Claude Code (`.mcp.json` / `~/.claude.json` Streamable HTTP).
    ClaudeCode,
    /// Cursor (`.cursor/mcp.json` Streamable HTTP).
    Cursor,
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
        Self::ClaudeDesktop,
        Self::Codex,
        Self::GenericHttp,
        Self::GenericStdio,
    ];

    /// Whether this preset connects through `shellune mcp-stdio` rather than direct HTTP.
    #[must_use]
    pub const fn uses_stdio_bridge(self) -> bool {
        matches!(self, Self::ClaudeDesktop | Self::GenericStdio)
    }

    /// Output syntax identifier (`"json"` or `"toml"`).
    #[must_use]
    pub const fn format_label(self) -> &'static str {
        match self {
            Self::Codex => "toml",
            Self::ClaudeCode
            | Self::Cursor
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
            Self::ClaudeDesktop => "claude_desktop_config.json",
            Self::Codex => "~/.codex/config.toml",
            Self::GenericHttp => "mcp.json (Streamable HTTP)",
            Self::GenericStdio => "mcp.json (stdio)",
        }
    }

    /// Builds a copy-ready configuration snippet for this client preset (R7).
    ///
    /// Callers should pass a masked placeholder for on-screen previews and the
    /// real Bearer Token only when copying to the clipboard. This function is
    /// pure and never logs or persists the supplied token.
    #[must_use]
    pub fn build_snippet(
        self,
        binary_path: &str,
        endpoint_url: &str,
        bearer_token: &str,
    ) -> String {
        match self {
            Self::ClaudeCode | Self::GenericHttp => {
                streamable_http_client_config_json(endpoint_url, bearer_token)
            }
            Self::Cursor => {
                let snippet = json!({
                    "mcpServers": {
                        "shellune": {
                            "url": endpoint_url,
                            "headers": {
                                "Authorization": format!("Bearer {bearer_token}")
                            }
                        }
                    }
                });
                serde_json::to_string_pretty(&snippet).unwrap_or_else(|_| "{}".to_owned())
            }
            Self::ClaudeDesktop | Self::GenericStdio => {
                stdio_client_config_json(binary_path, endpoint_url, bearer_token)
            }
            Self::Codex => {
                let escaped_url = escape_toml_basic_string(endpoint_url);
                let escaped_auth = escape_toml_basic_string(&format!("Bearer {bearer_token}"));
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

fn send_probe_jsonrpc(
    url: &str,
    auth_header: &str,
    session_id: Option<&str>,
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
    if status == 401 {
        return Err(McpProbeError::Unauthorized);
    }
    if status == 403 {
        return Err(McpProbeError::Forbidden);
    }
    if status != 200 {
        return Err(McpProbeError::HttpStatus { status });
    }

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

    let mut raw = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_PROBE_RESPONSE_BYTES)
        .read_to_end(&mut raw)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                McpProbeError::TimedOut {
                    timeout_ms: total_timeout_ms,
                }
            } else {
                McpProbeError::Transport {
                    reason: redact_secret(&error.to_string(), token),
                }
            }
        })?;

    let value: Value = if content_type.contains("text/event-stream") {
        let Some(first_frame) = parse_sse_data_frames(&raw).into_iter().next() else {
            return Err(McpProbeError::InvalidResponse {
                reason: "empty SSE response".to_owned(),
            });
        };
        serde_json::from_str(&first_frame).map_err(|error| McpProbeError::InvalidResponse {
            reason: redact_secret(&error.to_string(), token),
        })?
    } else {
        serde_json::from_slice(&raw).map_err(|error| McpProbeError::InvalidResponse {
            reason: redact_secret(&error.to_string(), token),
        })?
    };

    if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(McpProbeError::InvalidResponse {
            reason: "response is not a JSON-RPC 2.0 object".to_owned(),
        });
    }
    if let Some(err_obj) = value.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("JSON-RPC error returned");
        return Err(McpProbeError::InvalidResponse {
            reason: redact_secret(msg, token),
        });
    }

    Ok((value, resp_session_id))
}
