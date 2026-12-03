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
use std::time::Duration;

use serde_json::{Value, json};
use shellune_core::SecretString;

use crate::error::{StdioBridgeError, redact_secret};
use crate::protocol::jsonrpc_error;
use crate::security::is_loopback_http_url;

/// Default environment variable holding the Bearer Token for `shellune mcp-stdio`.
pub const DEFAULT_TOKEN_ENV: &str = "SHELLUNE_MCP_TOKEN";

/// Default per-request HTTP timeout for the `stdio` bridge (exceeds the 120s
/// interactive approval window so pending approvals do not time out prematurely).
pub const DEFAULT_STDIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

/// Maximum response body size read from the local MCP endpoint (4 MiB).
const MAX_BRIDGE_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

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
