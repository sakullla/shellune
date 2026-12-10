//! End-to-end and unit tests for `shellune-mcp` (R7, R8, R10, R11).

use std::io::{BufRead as _, BufReader, Cursor, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener as StdTcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use shellune_core::{
    ConnectionRecord, GroupPath, HostConfig, NoteScope, SecretString, SerialConfig,
};
use shellune_terminal::TerminalCore;

use crate::testing::{MockMcpBackend, MockSession};
use crate::{
    APPROVAL_GATED_TOOL_NAMES, ApprovalOperation, ApprovalRiskLevel, ApprovalRiskReason,
    DEFAULT_TOKEN_ENV, EXPOSED_TOOL_NAMES, MAX_AUDIT_CALLER_BYTES, MAX_AUDIT_ERROR_BYTES,
    MAX_AUDIT_TARGET_BYTES, McpAuditEvent, McpAuditOutcome, McpClientPreset, McpCommandBlock,
    McpProbeError, McpServer, McpServerConfig, McpServerError, McpSessionSummary,
    StdioBridgeConfig, StdioBridgeError, approval_channel, assess_approval_risk,
    client_config_snippet, constant_time_token_eq, enforce_bounded_terminal_text, generate_token,
    is_allowed_host_header, is_allowed_origin, is_ipv4_loopback_http_url, is_loopback_http_url,
    parse_stdio_bridge_args_with_env, probe_local_mcp_endpoint,
    probe_local_mcp_endpoint_with_timeout, run_stdio_bridge_with_io, stdio_client_config_json,
    streamable_http_client_config_json, tool_catalog, validate_loopback_bind, verify_bearer_header,
};

fn build_fixture_backend() -> Arc<MockMcpBackend> {
    let backend = Arc::new(MockMcpBackend::new());

    let mut ssh_host = HostConfig::new("prod-web-01", "10.20.30.40", 2222, "root-secret-user")
        .expect("valid ssh host");
    ssh_host.set_identity_file(Some("/home/ops/.ssh/id_prod_private_key"));
    ssh_host.set_group(Some("Production/Web"));
    let ssh_host_id = ssh_host.id();
    backend.add_host(ConnectionRecord::Ssh(ssh_host));

    let mut serial = SerialConfig::new("router-console", "/dev/ttyUSB0").expect("valid serial");
    serial.set_group(Some("Lab/Hardware"));
    backend.add_host(ConnectionRecord::Serial(serial));

    let mut lines = Vec::new();
    for i in 1..=250 {
        lines.push(format!("log-line-{i:03}: 状态正常 🚀 payload-{i}"));
    }
    backend.add_session(MockSession {
        summary: McpSessionSummary {
            session_id: "sess-live-1".to_owned(),
            pane_id: "pane-1".to_owned(),
            tab_id: "tab-1".to_owned(),
            tab_title: "Production".to_owned(),
            title: "prod-web-01".to_owned(),
            protocol: "ssh".to_owned(),
            host_id: Some(ssh_host_id.to_string()),
            host_name: Some("prod-web-01".to_owned()),
            is_live: true,
            is_active: true,
            split_pane_count: 2,
            supports_terminal_io: true,
        },
        scrollback: lines.join("\n"),
        blocks: vec![
            McpCommandBlock {
                id: 1,
                command: "uname -a".to_owned(),
                output: "Linux prod-web-01 6.8.0".to_owned(),
                output_truncated: false,
                status: "exited".to_owned(),
                exit_code: Some(0),
                cwd: Some("/srv/app".to_owned()),
                duration_ms: Some(12),
            },
            McpCommandBlock {
                id: 2,
                command: "cat /var/log/nginx/error.log".to_owned(),
                output: "E".repeat(2048),
                output_truncated: false,
                status: "exited".to_owned(),
                exit_code: Some(1),
                cwd: Some("/etc/nginx".to_owned()),
                duration_ms: Some(45),
            },
        ],
        inserted_texts: Vec::new(),
        executed_commands: Vec::new(),
    });

    backend.add_session(MockSession {
        summary: McpSessionSummary {
            session_id: "sess-closed-2".to_owned(),
            pane_id: "pane-2".to_owned(),
            tab_id: "tab-1".to_owned(),
            tab_title: "Production".to_owned(),
            title: "old-session".to_owned(),
            protocol: "ssh".to_owned(),
            host_id: None,
            host_name: None,
            is_live: false,
            is_active: false,
            split_pane_count: 2,
            supports_terminal_io: true,
        },
        scrollback: "closed output".to_owned(),
        blocks: Vec::new(),
        inserted_texts: Vec::new(),
        executed_commands: Vec::new(),
    });

    backend.add_session(MockSession {
        summary: McpSessionSummary {
            session_id: "sess-rdp-3".to_owned(),
            pane_id: "pane-3".to_owned(),
            tab_id: "tab-2".to_owned(),
            tab_title: "Desktop".to_owned(),
            title: "win-bastion".to_owned(),
            protocol: "rdp".to_owned(),
            host_id: None,
            host_name: None,
            is_live: true,
            is_active: false,
            split_pane_count: 1,
            supports_terminal_io: false,
        },
        scrollback: String::new(),
        blocks: Vec::new(),
        inserted_texts: Vec::new(),
        executed_commands: Vec::new(),
    });

    {
        let mut guard = backend.state();
        guard
            .notes
            .create(
                "Nginx 502 Runbook",
                vec!["nginx".to_owned(), "prod".to_owned()],
                NoteScope::Host {
                    host_id: ssh_host_id,
                },
                "Check upstream:\n```bash\nsystemctl status nginx\n```",
                1_700_000_000,
            )
            .expect("create note 1");
        guard
            .notes
            .create(
                "General Incident Checklist",
                vec!["ops".to_owned()],
                NoteScope::Group {
                    group_path: GroupPath::parse("Production/Web").expect("group"),
                },
                "Verify disk space with `df -h`.",
                1_700_000_100,
            )
            .expect("create note 2");
    }

    backend
}

struct RawHttpReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RawHttpReply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn send_raw_http(addr: SocketAddr, request_bytes: &[u8]) -> RawHttpReply {
    let mut stream = TcpStream::connect(addr).expect("connect loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream.write_all(request_bytes).expect("write request");
    stream.flush().expect("flush");

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("u16 status");

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("header line");
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            let val = v.trim().to_owned();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            }
            headers.push((k.trim().to_owned(), val));
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).expect("body");
    }
    RawHttpReply {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn post_json(
    addr: SocketAddr,
    token: &str,
    session_id: Option<&str>,
    origin: Option<&str>,
    payload: &Value,
) -> RawHttpReply {
    let body = serde_json::to_string(payload).expect("json");
    let mut req = format!(
        "POST /mcp HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         Authorization: Bearer {token}\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n",
        addr.port(),
        body.len()
    );
    if let Some(sid) = session_id {
        req.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    if let Some(orig) = origin {
        req.push_str(&format!("Origin: {orig}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    let bytes = req.into_bytes();
    tokio::task::spawn_blocking(move || send_raw_http(addr, &bytes))
        .await
        .expect("blocking join")
}

async fn initialize_session(addr: SocketAddr, token: &str) -> String {
    let reply = post_json(
        addr,
        token,
        None,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "claude-code-test",
                    "version": "1.0.0"
                }
            }
        }),
    )
    .await;
    assert_eq!(reply.status, 200, "body: {}", reply.body);
    let session_id = reply
        .header("Mcp-Session-Id")
        .expect("Mcp-Session-Id header")
        .to_owned();
    let parsed: Value = serde_json::from_str(&reply.body).expect("valid json");
    assert_eq!(parsed["result"]["serverInfo"]["name"], "shellune-mcp");

    // Send notifications/initialized -> 202 Accepted.
    let notif = post_json(
        addr,
        token,
        Some(&session_id),
        None,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;
    assert_eq!(notif.status, 202);
    assert!(notif.body.is_empty());

    session_id
}

#[test]
fn security_primitives_enforce_loopback_origin_and_constant_time_bearer() {
    // Strictly 127.0.0.1 bind allowed.
    assert!(validate_loopback_bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).is_ok());
    assert!(matches!(
        validate_loopback_bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080)),
        Err(McpServerError::NonLoopbackBind { .. })
    ));
    assert!(matches!(
        validate_loopback_bind(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)),
            8080
        )),
        Err(McpServerError::NonLoopbackBind { .. })
    ));
    assert!(matches!(
        validate_loopback_bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8080)),
        Err(McpServerError::NonLoopbackBind { .. })
    ));

    // Token generation & constant-time compare.
    let tok1 = generate_token().expect("token 1");
    let tok2 = generate_token().expect("token 2");
    assert_ne!(tok1.expose(), tok2.expose());
    assert!(tok1.expose().len() >= 64);
    assert!(constant_time_token_eq(
        tok1.expose().as_bytes(),
        tok1.expose().as_bytes()
    ));
    assert!(!constant_time_token_eq(
        tok1.expose().as_bytes(),
        tok2.expose().as_bytes()
    ));
    assert!(!constant_time_token_eq(b"", b""));
    assert!(verify_bearer_header(
        Some(&format!("Bearer {}", tok1.expose())),
        &tok1
    ));
    assert!(verify_bearer_header(
        Some(&format!("bearer {}", tok1.expose())),
        &tok1
    ));
    assert!(!verify_bearer_header(None, &tok1));
    assert!(!verify_bearer_header(
        Some(&format!("Basic {}", tok1.expose())),
        &tok1
    ));
    assert!(!verify_bearer_header(
        Some(&format!("Bearer {} extra", tok1.expose())),
        &tok1
    ));

    // Origin validation (anti-DNS-rebinding).
    assert!(is_allowed_origin(None));
    assert!(is_allowed_origin(Some("http://127.0.0.1")));
    assert!(is_allowed_origin(Some("http://127.0.0.1:6274")));
    assert!(is_allowed_origin(Some("https://localhost:3000")));
    assert!(is_allowed_origin(Some("http://[::1]:8080")));
    for bad in [
        "",
        "null",
        "NULL",
        "file://",
        "https://evil.example",
        "http://attacker.com:8080",
        "http://127.0.0.1.evil.com",
        "http://localhost.evil.com",
        "http://192.168.1.10:3000",
        "http://user@127.0.0.1:8080",
        "http://127.0.0.1:8080/path",
        "http://127.0.0.1:0",
        "中文测试URL",
        "🚀测试地址http://127.0.0.1",
    ] {
        assert!(!is_allowed_origin(Some(bad)), "should reject origin {bad}");
    }

    // Host header validation.
    assert!(is_allowed_host_header(None));
    assert!(is_allowed_host_header(Some("127.0.0.1:39123")));
    assert!(is_allowed_host_header(Some("localhost")));
    assert!(!is_allowed_host_header(Some("evil.example:39123")));
    assert!(!is_allowed_host_header(Some("127.0.0.1.evil.example")));

    // Loopback URL validation for stdio bridge.
    assert!(is_loopback_http_url("http://127.0.0.1:39000/mcp"));
    assert!(is_loopback_http_url("http://localhost:39000/mcp"));
    assert!(!is_loopback_http_url("https://example.com/mcp"));
    assert!(!is_loopback_http_url("http://10.0.0.5:39000/mcp"));
    assert!(!is_loopback_http_url("http://127.0.0.1.evil.com/mcp"));
    assert!(!is_loopback_http_url("中文测试URL"));
    assert!(!is_loopback_http_url("🚀测试地址http://127.0.0.1"));
}

#[test]
fn tool_catalog_exposes_exact_ten_tools_and_zero_excluded_capabilities() {
    let catalog = tool_catalog();
    let names: Vec<&str> = catalog.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, EXPOSED_TOOL_NAMES);
    assert_eq!(names.len(), 10);

    // Every tool explicitly sets additionalProperties: false so no hidden bypass parameter exists.
    for tool in &catalog {
        assert_eq!(
            tool.input_schema["additionalProperties"],
            Value::Bool(false),
            "tool {} must forbid unknown parameters",
            tool.name
        );
        let schema_text = serde_json::to_string(&tool.input_schema).expect("json");
        for forbidden_param in [
            "auto_approve",
            "skip_approval",
            "auto_run",
            "password",
            "private_key",
            "passphrase",
            "token",
        ] {
            assert!(
                !schema_text.to_ascii_lowercase().contains(forbidden_param),
                "tool {} schema leaked forbidden term {forbidden_param}",
                tool.name
            );
        }
    }

    // Explicitly excluded capabilities (R10): auto-connect, SFTP file mutations, Vault reads, auto-run.
    for excluded in [
        "connect_host",
        "open_session",
        "dial_ssh",
        "sftp_read",
        "sftp_write",
        "sftp_upload",
        "sftp_delete",
        "delete_file",
        "write_file",
        "auto_run",
        "get_vault_secret",
        "list_credentials",
    ] {
        assert!(!names.contains(&excluded), "excluded tool {excluded} found");
    }

    // Read-only annotations match read-only vs approval-gated split.
    for tool in &catalog {
        let is_mutating = APPROVAL_GATED_TOOL_NAMES.contains(&tool.name.as_str());
        assert_eq!(
            tool.annotations.read_only_hint, !is_mutating,
            "wrong readOnlyHint for {}",
            tool.name
        );
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio test runtime")
        .block_on(future)
}

#[test]
fn server_rejects_non_loopback_bind_empty_token_and_occupied_port() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let gate = Arc::new(gate);

        let non_loopback =
            McpServerConfig::with_bind_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
        let err = McpServer::start(
            non_loopback,
            SecretString::new("valid-token"),
            backend.clone(),
            gate.clone(),
        )
        .await
        .err()
        .expect("must reject 0.0.0.0");
        assert!(matches!(err, McpServerError::NonLoopbackBind { .. }));

        let empty_err = McpServer::start(
            McpServerConfig::localhost(0),
            SecretString::new("   "),
            backend.clone(),
            gate.clone(),
        )
        .await
        .err()
        .expect("must reject empty token");
        assert_eq!(empty_err, McpServerError::EmptyToken);

        // Occupy a loopback port and verify PortInUse is reported clearly.
        let occupied = StdTcpListener::bind("127.0.0.1:0").expect("bind test port");
        let busy_port = occupied.local_addr().expect("addr").port();
        let busy_err = McpServer::start(
            McpServerConfig::localhost(busy_port),
            SecretString::new("valid-token"),
            backend,
            gate,
        )
        .await
        .err()
        .expect("must report busy port");
        assert_eq!(busy_err, McpServerError::PortInUse { port: busy_port });
        drop(occupied);
    });
}

#[test]
fn http_enforces_origin_host_auth_token_rotation_sse_and_shutdown() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let token1 = generate_token().expect("tok1");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token1.clone(),
            backend,
            Arc::new(gate),
        )
        .await
        .expect("start server");
        let addr = server.local_addr();
        assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        // 1. Missing Authorization -> 401 Unauthorized.
        let no_auth = tokio::task::spawn_blocking(move || {
        send_raw_http(
            addr,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                addr.port()
            )
            .as_bytes(),
        )
    })
    .await
    .expect("join");
        assert_eq!(no_auth.status, 401);
        assert!(
            no_auth
                .header("WWW-Authenticate")
                .is_some_and(|v| v.contains("Bearer"))
        );

        // 2. Wrong Bearer token -> 401 Unauthorized (never echoes token).
        let wrong_auth = post_json(
            addr,
            "wrong-token-value",
            None,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
        )
        .await;
        assert_eq!(wrong_auth.status, 401);
        assert!(!wrong_auth.body.contains(token1.expose()));
        assert!(!wrong_auth.body.contains("wrong-token-value"));

        // 3. External Web Origin -> 403 Forbidden even with valid Bearer Token.
        let bad_origin = post_json(
            addr,
            token1.expose(),
            None,
            Some("https://evil.example"),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
        )
        .await;
        assert_eq!(bad_origin.status, 403);

        // 4. DNS-rebinding Host header -> 403 Forbidden.
        let token_str = token1.expose().to_owned();
        let bad_host = tokio::task::spawn_blocking(move || {
        send_raw_http(
            addr,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: evil.example:{}\r\nAuthorization: Bearer {token_str}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                addr.port()
            )
            .as_bytes(),
        )
    })
    .await
    .expect("join");
        assert_eq!(bad_host.status, 403);

        // 5. Loopback Origin is accepted and initializes session.
        let init_with_loopback_origin = post_json(
            addr,
            token1.expose(),
            None,
            Some("http://localhost:6274"),
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "inspector", "version": "0.1" }
                }
            }),
        )
        .await;
        assert_eq!(init_with_loopback_origin.status, 200);
        let session_id = init_with_loopback_origin
            .header("Mcp-Session-Id")
            .expect("session id")
            .to_owned();

        // 6. Missing or unknown Mcp-Session-Id -> 400 / 404.
        let missing_sid = post_json(
            addr,
            token1.expose(),
            None,
            None,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        )
        .await;
        assert_eq!(missing_sid.status, 400);

        let unknown_sid = post_json(
            addr,
            token1.expose(),
            Some("non-existent-session"),
            None,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        )
        .await;
        assert_eq!(unknown_sid.status, 404);

        // 7. Open GET /mcp SSE stream with token1, then rotate token -> SSE closes and old token returns 401.
        let sse_sid = session_id.clone();
        let sse_tok = token1.expose().to_owned();
        let sse_task = tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(addr).expect("sse connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("timeout");
            let req = format!(
                "GET /mcp HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\n\
             Authorization: Bearer {sse_tok}\r\n\
             Accept: text/event-stream\r\n\
             Mcp-Session-Id: {sse_sid}\r\n\r\n",
                addr.port()
            );
            stream.write_all(req.as_bytes()).expect("write sse req");
            stream.flush().expect("flush");
            let mut all = String::new();
            let _ = stream.read_to_string(&mut all);
            all
        });
        tokio::time::sleep(Duration::from_millis(40)).await;

        let token2 = server.rotate_random_token().expect("rotate token");
        assert_ne!(token1.expose(), token2.expose());

        // SSE stream authenticated under token1 must terminate promptly after rotation.
        let sse_output = tokio::time::timeout(Duration::from_secs(2), sse_task)
            .await
            .expect("SSE closed on token rotation")
            .expect("join");
        assert!(sse_output.contains("HTTP/1.1 200 OK"), "{sse_output}");
        assert!(sse_output.contains("text/event-stream"), "{sse_output}");
        assert!(sse_output.contains(": connected"), "{sse_output}");

        // Old token immediately gets 401; new token succeeds immediately.
        let old_ping = post_json(
            addr,
            token1.expose(),
            Some(&session_id),
            None,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}),
        )
        .await;
        assert_eq!(old_ping.status, 401);

        let new_ping = post_json(
            addr,
            token2.expose(),
            Some(&session_id),
            None,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}),
        )
        .await;
        assert_eq!(new_ping.status, 200);

        // 8. DELETE /mcp terminates the session -> subsequent calls get 404.
        let del_sid = session_id.clone();
        let del_tok = token2.expose().to_owned();
        let del_reply = tokio::task::spawn_blocking(move || {
            send_raw_http(
                addr,
                format!(
                    "DELETE /mcp HTTP/1.1\r\n\
                 Host: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {del_tok}\r\n\
                 Mcp-Session-Id: {del_sid}\r\n\
                 Connection: close\r\n\r\n",
                    addr.port()
                )
                .as_bytes(),
            )
        })
        .await
        .expect("join");
        assert_eq!(del_reply.status, 200);

        let after_delete = post_json(
            addr,
            token2.expose(),
            Some(&session_id),
            None,
            &json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}),
        )
        .await;
        assert_eq!(after_delete.status, 404);

        // 9. Immediate shutdown releases listener port.
        server.shutdown().await;
        let connect_after_stop = tokio::task::spawn_blocking(move || TcpStream::connect(addr))
            .await
            .expect("join");
        assert!(
            connect_after_stop.is_err(),
            "server must stop listening immediately"
        );
    });
}

#[test]
fn read_only_tools_return_desensitized_data_bounded_truncation_and_reject_unknown_tools() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend.clone(),
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        // 1. tools/list returns exact 10 tools.
        let list_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
        assert_eq!(list_reply.status, 200);
        let list_json: Value = serde_json::from_str(&list_reply.body).expect("json");
        let listed_names: Vec<&str> = list_json["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().expect("name"))
            .collect();
        assert_eq!(listed_names, EXPOSED_TOOL_NAMES);

        // 2. list_hosts returns desensitized metadata without username/identity_file/secrets.
        let hosts_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_hosts", "arguments": {} }
            }),
        )
        .await;
        assert_eq!(hosts_reply.status, 200);
        let hosts_json: Value = serde_json::from_str(&hosts_reply.body).expect("json");
        assert_eq!(hosts_json["result"]["isError"], false);
        let hosts_raw = hosts_reply.body.to_ascii_lowercase();
        assert!(hosts_raw.contains("prod-web-01"));
        assert!(hosts_raw.contains("10.20.30.40"));
        assert!(hosts_raw.contains("router-console"));
        for forbidden in [
            "root-secret-user",
            "id_prod_private_key",
            "password",
            "private_key",
            "passphrase",
            "credential",
        ] {
            assert!(
                !hosts_raw.contains(forbidden),
                "list_hosts leaked {forbidden}: {}",
                hosts_reply.body
            );
        }

        // 3. list_sessions returns open sessions + split-pane count.
        let sess_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "list_sessions" }
            }),
        )
        .await;
        let sess_json: Value = serde_json::from_str(&sess_reply.body).expect("json");
        assert_eq!(sess_json["result"]["isError"], false);
        assert_eq!(
            sess_json["result"]["structuredContent"]["sessions"]
                .as_array()
                .expect("sessions")
                .len(),
            3
        );

        // 4. read_terminal_output enforces bounded truncation (lines & UTF-8 bytes) and sets truncated=true.
        let tail_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "read_terminal_output",
                    "arguments": {
                        "session_id": "sess-live-1",
                        "max_lines": 10,
                        "max_bytes": 120
                    }
                }
            }),
        )
        .await;
        let tail_json: Value = serde_json::from_str(&tail_reply.body).expect("json");
        assert_eq!(tail_json["result"]["isError"], false);
        let sc = &tail_json["result"]["structuredContent"];
        assert_eq!(sc["truncated"], true);
        assert_eq!(sc["total_lines"], 250);
        let text = sc["text"].as_str().expect("text");
        assert!(text.len() <= 120, "exceeded max_bytes: {}", text.len());
        assert!(text.contains("log-line-250"), "must retain tail: {text}");

        // 5. read_command_blocks respects limit and per-block output truncation.
        let blocks_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "read_command_blocks",
                    "arguments": {
                        "session_id": "sess-live-1",
                        "limit": 1,
                        "max_output_bytes_per_block": 256
                    }
                }
            }),
        )
        .await;
        let blocks_json: Value = serde_json::from_str(&blocks_reply.body).expect("json");
        assert_eq!(blocks_json["result"]["isError"], false);
        let bsc = &blocks_json["result"]["structuredContent"];
        assert_eq!(bsc["truncated"], true);
        assert_eq!(bsc["total_blocks"], 2);
        let first_block = &bsc["blocks"][0];
        assert_eq!(first_block["output_truncated"], true);
        assert_eq!(first_block["output"].as_str().expect("out").len(), 256);

        // 6. search_notes & get_note return matching notes and extracted code blocks.
        let search_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "search_notes",
                    "arguments": { "query": "nginx", "tag": "prod" }
                }
            }),
        )
        .await;
        let search_json: Value = serde_json::from_str(&search_reply.body).expect("json");
        assert_eq!(search_json["result"]["isError"], false);
        let matched_notes = search_json["result"]["structuredContent"]["notes"]
            .as_array()
            .expect("notes");
        assert_eq!(matched_notes.len(), 1);
        let note_id = matched_notes[0]["id"].as_str().expect("note id").to_owned();

        let get_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "get_note",
                    "arguments": { "note_id": note_id }
                }
            }),
        )
        .await;
        let get_json: Value = serde_json::from_str(&get_reply.body).expect("json");
        assert_eq!(get_json["result"]["isError"], false);
        assert_eq!(
            get_json["result"]["structuredContent"]["code_blocks"][0]["code"],
            "systemctl status nginx"
        );

        // 7. Excluded tools and unknown auto_approve parameters are rejected with JSON-RPC -32602.
        let sftp_call = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": { "name": "sftp_delete", "arguments": { "path": "/etc/passwd" } }
            }),
        )
        .await;
        let sftp_json: Value = serde_json::from_str(&sftp_call.body).expect("json");
        assert_eq!(sftp_json["error"]["code"], -32602);

        let bypass_call = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "execute_terminal_command",
                    "arguments": {
                        "session_id": "sess-live-1",
                        "command": "whoami",
                        "auto_approve": true
                    }
                }
            }),
        )
        .await;
        let bypass_json: Value = serde_json::from_str(&bypass_call.body).expect("json");
        assert_eq!(bypass_json["error"]["code"], -32602);

        server.shutdown().await;
    });
}

#[test]
fn approval_gate_covers_approve_deny_timeout_and_shutdown_cancel() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, mut approval_rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0).with_approval_timeout(Duration::from_millis(180)),
            token.clone(),
            backend.clone(),
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        // 1. Approve insert_terminal_text -> inspects full ApprovalRequest and writes draft.
        let tok_a = token.expose().to_owned();
        let sid_a = sid.clone();
        let insert_call = tokio::spawn(async move {
            post_json(
                addr,
                &tok_a,
                Some(&sid_a),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 20,
                    "method": "tools/call",
                    "params": {
                        "name": "insert_terminal_text",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "text": "journalctl -u nginx -n 50"
                        }
                    }
                }),
            )
            .await
        });

        let pending = recv_approval(&mut approval_rx).await;
        assert_eq!(pending.request().caller.client_name, "claude-code-test");
        assert_eq!(
            pending.request().operation,
            ApprovalOperation::InsertTerminalText {
                session_id: "sess-live-1".to_owned(),
                session_label: "prod-web-01".to_owned(),
                text: "journalctl -u nginx -n 50".to_owned(),
            }
        );
        assert!(pending.approve());

        let insert_reply = insert_call.await.expect("join");
        let insert_json: Value = serde_json::from_str(&insert_reply.body).expect("json");
        assert_eq!(insert_json["result"]["isError"], false);
        assert_eq!(
            insert_json["result"]["structuredContent"]["executed"],
            false
        );
        assert_eq!(
            backend.state().sessions["sess-live-1"].inserted_texts,
            vec!["journalctl -u nginx -n 50".to_owned()]
        );

        // 2. Deny execute_terminal_command -> zero command execution + structured approval_denied error.
        let tok_b = token.expose().to_owned();
        let sid_b = sid.clone();
        let exec_call = tokio::spawn(async move {
            post_json(
                addr,
                &tok_b,
                Some(&sid_b),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 21,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "command": "rm -rf /tmp/demo"
                        }
                    }
                }),
            )
            .await
        });
        let pending_exec = recv_approval(&mut approval_rx).await;
        assert_eq!(
            pending_exec.request().operation.full_content(),
            "rm -rf /tmp/demo"
        );
        assert!(pending_exec.deny(Some("destructive command rejected".to_owned())));

        let exec_reply = exec_call.await.expect("join");
        let exec_json: Value = serde_json::from_str(&exec_reply.body).expect("json");
        assert_eq!(exec_json["result"]["isError"], true);
        assert_eq!(
            exec_json["result"]["structuredContent"]["error"]["code"],
            "approval_denied"
        );
        assert!(
            backend.state().sessions["sess-live-1"]
                .executed_commands
                .is_empty()
        );

        // 3. Approve execute_terminal_command -> executes and returns submitted=true.
        let tok_c = token.expose().to_owned();
        let sid_c = sid.clone();
        let exec_ok = tokio::spawn(async move {
            post_json(
                addr,
                &tok_c,
                Some(&sid_c),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 22,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "command": "uptime"
                        }
                    }
                }),
            )
            .await
        });
        let pending_ok = recv_approval(&mut approval_rx).await;
        assert!(pending_ok.approve());
        let exec_ok_reply = exec_ok.await.expect("join");
        let exec_ok_json: Value = serde_json::from_str(&exec_ok_reply.body).expect("json");
        assert_eq!(exec_ok_json["result"]["isError"], false);
        assert_eq!(
            exec_ok_json["result"]["structuredContent"]["submitted"],
            true
        );
        assert_eq!(
            backend.state().sessions["sess-live-1"].executed_commands,
            vec!["uptime".to_owned()]
        );

        // 4. Timeout create_note -> returns approval_timed_out, no note created, PendingApproval marked cancelled.
        let initial_notes = backend.state().notes.len();
        let tok_d = token.expose().to_owned();
        let sid_d = sid.clone();
        let create_timeout = tokio::spawn(async move {
            post_json(
                addr,
                &tok_d,
                Some(&sid_d),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 23,
                    "method": "tools/call",
                    "params": {
                        "name": "create_note",
                        "arguments": {
                            "title": "Should Time Out",
                            "body": "Never saved"
                        }
                    }
                }),
            )
            .await
        });
        let pending_timeout = recv_approval(&mut approval_rx).await;
        let timeout_reply = create_timeout.await.expect("join");
        let timeout_json: Value = serde_json::from_str(&timeout_reply.body).expect("json");
        assert_eq!(timeout_json["result"]["isError"], true);
        assert_eq!(
            timeout_json["result"]["structuredContent"]["error"]["code"],
            "approval_timed_out"
        );
        assert!(pending_timeout.is_cancelled());
        assert!(!pending_timeout.approve());
        assert_eq!(backend.state().notes.len(), initial_notes);

        // 5. Approve create_note + approve append_note.
        let tok_e = token.expose().to_owned();
        let sid_e = sid.clone();
        let create_ok = tokio::spawn(async move {
            post_json(
                addr,
                &tok_e,
                Some(&sid_e),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 24,
                    "method": "tools/call",
                    "params": {
                        "name": "create_note",
                        "arguments": {
                            "title": "MCP Created Note",
                            "tags": ["mcp", "ops"],
                            "scope": "global",
                            "body": "Initial diagnostics."
                        }
                    }
                }),
            )
            .await
        });
        let pending_create = recv_approval(&mut approval_rx).await;
        assert!(pending_create.approve());
        let create_ok_reply = create_ok.await.expect("join");
        let create_ok_json: Value = serde_json::from_str(&create_ok_reply.body).expect("json");
        assert_eq!(create_ok_json["result"]["isError"], false);
        let created_id = create_ok_json["result"]["structuredContent"]["id"]
            .as_str()
            .expect("created id")
            .to_owned();

        let tok_f = token.expose().to_owned();
        let sid_f = sid.clone();
        let append_id = created_id.clone();
        let append_ok = tokio::spawn(async move {
            post_json(
                addr,
                &tok_f,
                Some(&sid_f),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 25,
                    "method": "tools/call",
                    "params": {
                        "name": "append_note",
                        "arguments": {
                            "note_id": append_id,
                            "addition": "Follow-up step: restart worker."
                        }
                    }
                }),
            )
            .await
        });
        let pending_append = recv_approval(&mut approval_rx).await;
        assert_eq!(
            pending_append.request().operation.tool_name(),
            "append_note"
        );
        assert!(pending_append.approve());
        let append_reply = append_ok.await.expect("join");
        let append_json: Value = serde_json::from_str(&append_reply.body).expect("json");
        assert_eq!(append_json["result"]["isError"], false);

        // 6. Server shutdown while an approval is pending cancels it immediately.
        let tok_g = token.expose().to_owned();
        let sid_g = sid.clone();
        let shutdown_call = tokio::spawn(async move {
            post_json(
                addr,
                &tok_g,
                Some(&sid_g),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 26,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "command": "echo should-cancel"
                        }
                    }
                }),
            )
            .await
        });
        let pending_cancel = recv_approval(&mut approval_rx).await;
        server.shutdown().await;
        let cancel_reply = shutdown_call.await.expect("join");
        let cancel_json: Value = serde_json::from_str(&cancel_reply.body).expect("json");
        assert_eq!(cancel_json["result"]["isError"], true);
        assert_eq!(
            cancel_json["result"]["structuredContent"]["error"]["code"],
            "approval_cancelled"
        );
        assert!(pending_cancel.is_cancelled());
        assert!(
            !backend.state().sessions["sess-live-1"]
                .executed_commands
                .iter()
                .any(|c| c.contains("should-cancel"))
        );
    });
}

#[test]
fn notes_disabled_and_closed_or_non_terminal_sessions_return_structured_errors() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, mut approval_rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend.clone(),
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        // 1. Disable Notes module -> all 4 note tools return `notes_disabled`, without popping approval.
        backend.set_notes_enabled(false);
        for (id, name, arguments) in [
            (30, "search_notes", json!({ "query": "nginx" })),
            (
                31,
                "get_note",
                json!({ "note_id": "00000000-0000-0000-0000-000000000000" }),
            ),
            (
                32,
                "create_note",
                json!({ "title": "Blocked", "body": "Notes off" }),
            ),
            (
                33,
                "append_note",
                json!({ "note_id": "00000000-0000-0000-0000-000000000000", "addition": "more" }),
            ),
        ] {
            let reply = post_json(
                addr,
                token.expose(),
                Some(&sid),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .await;
            let parsed: Value = serde_json::from_str(&reply.body).expect("json");
            assert_eq!(parsed["result"]["isError"], true, "tool {name}");
            assert_eq!(
                parsed["result"]["structuredContent"]["error"]["code"], "notes_disabled",
                "tool {name}: {}",
                reply.body
            );
        }
        assert!(
            approval_rx.try_recv().is_none(),
            "disabled notes must not emit approval prompts"
        );

        // 2. Closed session -> `session_closed` for both read and write without popping approval.
        for (id, name, arguments) in [
            (
                34,
                "read_terminal_output",
                json!({ "session_id": "sess-closed-2" }),
            ),
            (
                35,
                "execute_terminal_command",
                json!({ "session_id": "sess-closed-2", "command": "ls" }),
            ),
            (
                36,
                "insert_terminal_text",
                json!({ "session_id": "sess-closed-2", "text": "ls" }),
            ),
        ] {
            let reply = post_json(
                addr,
                token.expose(),
                Some(&sid),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .await;
            let parsed: Value = serde_json::from_str(&reply.body).expect("json");
            assert_eq!(parsed["result"]["isError"], true);
            assert_eq!(
                parsed["result"]["structuredContent"]["error"]["code"],
                "session_closed"
            );
        }
        assert!(
            approval_rx.try_recv().is_none(),
            "closed session must not emit approval prompts"
        );

        // 3. Non-terminal (RDP) session -> `session_not_terminal`.
        let rdp_reply = post_json(
            addr,
            token.expose(),
            Some(&sid),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 37,
                "method": "tools/call",
                "params": {
                    "name": "read_terminal_output",
                    "arguments": { "session_id": "sess-rdp-3" }
                }
            }),
        )
        .await;
        let rdp_json: Value = serde_json::from_str(&rdp_reply.body).expect("json");
        assert_eq!(rdp_json["result"]["isError"], true);
        assert_eq!(
            rdp_json["result"]["structuredContent"]["error"]["code"],
            "session_not_terminal"
        );

        // 4. Session closes WHILE waiting for approval -> approval completes cleanly with `session_closed`.
        let tok_close = token.expose().to_owned();
        let sid_close = sid.clone();
        let racing_call = tokio::spawn(async move {
            post_json(
                addr,
                &tok_close,
                Some(&sid_close),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 38,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "command": "echo race"
                        }
                    }
                }),
            )
            .await
        });
        let pending_race = recv_approval(&mut approval_rx).await;
        backend.close_session("sess-live-1");
        assert!(pending_race.approve());
        let race_reply = racing_call.await.expect("join");
        let race_json: Value = serde_json::from_str(&race_reply.body).expect("json");
        assert_eq!(race_json["result"]["isError"], true);
        assert_eq!(
            race_json["result"]["structuredContent"]["error"]["code"],
            "session_closed"
        );

        server.shutdown().await;
    });
}

#[test]
fn stdio_bridge_forwards_jsonrpc_strictly_and_redacts_token_from_stderr() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend,
            Arc::new(gate),
        )
        .await
        .expect("start");
        let endpoint_url = server.endpoint_url();

        // 1. Valid stdio session: initialize -> notifications/initialized -> tools/list -> list_hosts.
        let input_lines = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "stdio-client", "version": "2.0" }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_hosts", "arguments": {} }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let cfg = StdioBridgeConfig::new(&endpoint_url, token.clone()).expect("valid config");
        let (stdout_text, stderr_text) = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let mut err = Vec::new();
            run_stdio_bridge_with_io(
                &cfg,
                Cursor::new(input_lines.into_bytes()),
                &mut out,
                &mut err,
            )
            .expect("stdio bridge runs");
            (
                String::from_utf8(out).expect("utf8 stdout"),
                String::from_utf8(err).expect("utf8 stderr"),
            )
        })
        .await
        .expect("join");

        // Notification produced no stdout line -> exactly 3 JSON-RPC response lines.
        let out_lines: Vec<&str> = stdout_text.lines().collect();
        assert_eq!(out_lines.len(), 3, "stdout: {stdout_text}");
        let r1: Value = serde_json::from_str(out_lines[0]).expect("line 1 json");
        let r2: Value = serde_json::from_str(out_lines[1]).expect("line 2 json");
        let r3: Value = serde_json::from_str(out_lines[2]).expect("line 3 json");
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"]["serverInfo"]["name"], "shellune-mcp");
        assert_eq!(r2["id"], 2);
        assert_eq!(r2["result"]["tools"].as_array().expect("tools").len(), 10);
        assert_eq!(r3["id"], 3);
        assert_eq!(r3["result"]["isError"], false);
        assert!(stderr_text.is_empty(), "unexpected stderr: {stderr_text}");

        // 2. Wrong token via stdio bridge logs to stderr (without leaking token) and emits JSON-RPC -32001 on stdout.
        let bad_tok = SecretString::new("super-secret-wrong-token-999");
        let bad_cfg = StdioBridgeConfig::new(&endpoint_url, bad_tok.clone()).expect("cfg");
        let bad_in = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "bad", "version": "1" } }
    })
    .to_string()
        + "\n";
        let (bad_out, bad_err) = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let mut err = Vec::new();
            run_stdio_bridge_with_io(
                &bad_cfg,
                Cursor::new(bad_in.into_bytes()),
                &mut out,
                &mut err,
            )
            .expect("bridge handles 401 cleanly");
            (
                String::from_utf8(out).expect("utf8"),
                String::from_utf8(err).expect("utf8"),
            )
        })
        .await
        .expect("join");

        let err_json: Value = serde_json::from_str(bad_out.trim()).expect("jsonrpc err");
        assert_eq!(err_json["id"], 99);
        assert_eq!(err_json["error"]["code"], -32001);
        assert!(bad_err.contains("HTTP 401"), "{bad_err}");
        assert!(!bad_err.contains(bad_tok.expose()), "{bad_err}");
        assert!(!bad_out.contains(bad_tok.expose()), "{bad_out}");

        server.shutdown().await;
    });
}

#[test]
fn stdio_cli_parser_and_client_config_helpers_enforce_security_rules() {
    let args = vec![
        "--url".to_owned(),
        "http://127.0.0.1:41234/mcp".to_owned(),
        "--timeout-secs=90".to_owned(),
    ];
    let cfg = parse_stdio_bridge_args_with_env(&args, |name| {
        (name == DEFAULT_TOKEN_ENV).then(|| "shl_mcp_test_token".to_owned())
    })
    .expect("valid args");
    assert_eq!(cfg.endpoint_url, "http://127.0.0.1:41234/mcp");
    assert_eq!(cfg.token.expose(), "shl_mcp_test_token");
    assert_eq!(cfg.request_timeout, Duration::from_secs(90));

    // Rejects --token on command line (ADR-4).
    let cli_token_err = parse_stdio_bridge_args_with_env(
        &[
            "--url".to_owned(),
            "http://127.0.0.1:41234/mcp".to_owned(),
            "--token".to_owned(),
            "leaked".to_owned(),
        ],
        |_| Some("env-tok".to_owned()),
    )
    .expect_err("reject --token");
    assert!(matches!(
        cli_token_err,
        StdioBridgeError::InvalidArgs { .. }
    ));

    // Rejects non-loopback URL.
    let remote_err = parse_stdio_bridge_args_with_env(
        &["--url".to_owned(), "https://remote.example/mcp".to_owned()],
        |_| Some("env-tok".to_owned()),
    )
    .expect_err("reject remote url");
    assert!(matches!(
        remote_err,
        StdioBridgeError::NonLoopbackUrl { .. }
    ));

    // Rejects missing env var.
    let missing_tok = parse_stdio_bridge_args_with_env(
        &["--url".to_owned(), "http://127.0.0.1:41234/mcp".to_owned()],
        |_| None,
    )
    .expect_err("missing token");
    assert_eq!(
        missing_tok,
        StdioBridgeError::MissingToken {
            env_var: DEFAULT_TOKEN_ENV.to_owned()
        }
    );

    // Client config JSON snippets parse cleanly.
    let http_cfg: Value = serde_json::from_str(&streamable_http_client_config_json(
        "http://127.0.0.1:41234/mcp",
        "tok-123",
    ))
    .expect("http snippet");
    assert_eq!(
        http_cfg["mcpServers"]["shellune"]["headers"]["Authorization"],
        "Bearer tok-123"
    );

    let stdio_cfg: Value = serde_json::from_str(&stdio_client_config_json(
        "/usr/local/bin/shellune",
        "http://127.0.0.1:41234/mcp",
        "tok-123",
    ))
    .expect("stdio snippet");
    assert_eq!(
        stdio_cfg["mcpServers"]["shellune"]["command"],
        "/usr/local/bin/shellune"
    );
    assert_eq!(
        stdio_cfg["mcpServers"]["shellune"]["env"][DEFAULT_TOKEN_ENV],
        "tok-123"
    );
}

#[test]
fn terminal_core_tail_text_integrates_with_bounded_truncation_on_multibyte_utf8() {
    let mut term = TerminalCore::new(80, 10, 1000);
    for i in 1..=20 {
        let line = format!("行{i:02}: 诊断输出🔧ok\r\n");
        let _ = term.feed(line.as_bytes());
    }
    let raw = term.tail_text(20, 4096);
    assert!(!raw.text.is_empty());

    let tightly_bounded = enforce_bounded_terminal_text(raw, 3, 40);
    assert!(tightly_bounded.truncated);
    assert!(tightly_bounded.lines_returned <= 3);
    assert!(tightly_bounded.text.len() <= 40);
    assert!(tightly_bounded.text.contains("ok"));
}

#[test]
fn owned_handle_starts_rotates_and_stops_without_ambient_tokio_runtime() {
    let backend = build_fixture_backend();
    let (gate, _rx) = approval_channel();
    let tok1 = generate_token().expect("token 1");

    let handle = McpServer::start_owned(
        McpServerConfig::localhost(0),
        tok1.clone(),
        backend,
        Arc::new(gate),
    )
    .expect("owned server starts");
    let addr = handle.local_addr();
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

    // Serve initialize synchronously over raw TCP.
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "gpui-caller", "version": "1.0" }
        }
    })
    .to_string();
    let req = format!(
        "POST /mcp HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         Authorization: Bearer {}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{init_body}",
        addr.port(),
        tok1.expose(),
        init_body.len()
    );
    let reply = send_raw_http(addr, req.as_bytes());
    assert_eq!(reply.status, 200);
    let sid = reply
        .header("Mcp-Session-Id")
        .expect("session id")
        .to_owned();

    // Rotate token live without ambient Tokio runtime.
    let tok2 = handle.rotate_random_token().expect("rotate");
    let ping_body = json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}).to_string();
    let old_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nMcp-Session-Id: {sid}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping_body}",
        addr.port(),
        tok1.expose(),
        ping_body.len()
    );
    assert_eq!(send_raw_http(addr, old_req.as_bytes()).status, 401);

    let new_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nMcp-Session-Id: {sid}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping_body}",
        addr.port(),
        tok2.expose(),
        ping_body.len()
    );
    assert_eq!(send_raw_http(addr, new_req.as_bytes()).status, 200);

    // Stop releases the port immediately.
    handle.stop();
    assert!(TcpStream::connect(addr).is_err());
}

#[test]
fn http_supports_chunked_body_batch_jsonrpc_keepalive_and_sse_post_accept() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend,
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        // 1. Chunked Transfer-Encoding POST with JSON-RPC batch array.
        let batch_body = json!([
            { "jsonrpc": "2.0", "id": 100, "method": "ping" },
            { "jsonrpc": "2.0", "id": 101, "method": "tools/list" }
        ])
        .to_string();
        let mid = batch_body.len() / 2;
        let part1 = &batch_body[..mid];
        let part2 = &batch_body[mid..];
        let chunked_req = format!(
            "POST /mcp HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\n\
             Authorization: Bearer {}\r\n\
             Mcp-Session-Id: {sid}\r\n\
             Content-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\n\
             Connection: close\r\n\r\n\
             {:x}\r\n{part1}\r\n\
             {:x}\r\n{part2}\r\n\
             0\r\n\r\n",
            addr.port(),
            token.expose(),
            part1.len(),
            part2.len()
        );
        let chunked_reply =
            tokio::task::spawn_blocking(move || send_raw_http(addr, chunked_req.as_bytes()))
                .await
                .expect("join");
        assert_eq!(chunked_reply.status, 200, "body: {}", chunked_reply.body);
        let batch_resp: Value = serde_json::from_str(&chunked_reply.body).expect("batch json");
        let arr = batch_resp.as_array().expect("batch array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"], 100);
        assert_eq!(arr[1]["id"], 101);

        // 2. Accept: text/event-stream (only) returns SSE-framed POST response.
        let ping_body = json!({ "jsonrpc": "2.0", "id": 102, "method": "ping" }).to_string();
        let sse_post_req = format!(
            "POST /mcp HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\n\
             Authorization: Bearer {}\r\n\
             Mcp-Session-Id: {sid}\r\n\
             Content-Type: application/json\r\n\
             Accept: text/event-stream\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{ping_body}",
            addr.port(),
            token.expose(),
            ping_body.len()
        );
        let sse_post_reply =
            tokio::task::spawn_blocking(move || send_raw_http(addr, sse_post_req.as_bytes()))
                .await
                .expect("join");
        assert_eq!(sse_post_reply.status, 200);
        assert!(
            sse_post_reply
                .header("Content-Type")
                .is_some_and(|ct| ct.contains("text/event-stream"))
        );
        assert!(sse_post_reply.body.contains("event: message"));
        assert!(sse_post_reply.body.contains(r#""id":102"#));

        server.shutdown().await;
    });
}

#[test]
fn from_terminal_block_maps_real_command_block_with_utf8_safe_truncation() {
    let mut term = TerminalCore::new(80, 10, 100);
    // Emit OSC 133 A (prompt), B (input), E (explicit command), C (output), D;0 (exit 0).
    let seq = "\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;E;echo hi\x07\x1b]133;C\x07中文输出line1\r\n中文输出line2\r\n\x1b]133;D;0\x07";
    let _ = term.feed(seq.as_bytes());
    let blocks = term.command_blocks();
    assert_eq!(blocks.len(), 1);
    let mapped = McpCommandBlock::from_terminal_block(&blocks[0], 14);
    assert_eq!(mapped.command, "echo hi");
    assert_eq!(mapped.status, "exited");
    assert_eq!(mapped.exit_code, Some(0));
    assert!(mapped.output_truncated);
    assert!(mapped.output.len() <= 14);
}

#[test]
fn insert_terminal_text_rejects_line_breaks_control_chars_and_paste_breakout() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, mut approval_rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend.clone(),
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        let dangerous_inputs = [
            "whoami\n",
            "whoami\r",
            "whoami\r\n",
            "echo a\u{2028}id",
            "echo a\u{2029}id",
            "safe\x1b[201~id\r",
            "\x03",
            "\x04",
            "foo\x7fbar",
            "foo\u{009b}201~bar",
        ];

        for (idx, payload) in dangerous_inputs.iter().enumerate() {
            let reply = post_json(
                addr,
                token.expose(),
                Some(&sid),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 200 + idx,
                    "method": "tools/call",
                    "params": {
                        "name": "insert_terminal_text",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "text": payload
                        }
                    }
                }),
            )
            .await;
            assert_eq!(reply.status, 200, "payload={payload:?}");
            let parsed: Value = serde_json::from_str(&reply.body).expect("json");
            assert_eq!(
                parsed["error"]["code"], -32602,
                "must reject dangerous draft payload {payload:?}: {}",
                reply.body
            );
            assert!(
                parsed["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("execute_terminal_command")),
                "error should direct caller to execute_terminal_command: {}",
                reply.body
            );
        }

        // Zero approval prompts emitted and zero bytes inserted.
        assert!(approval_rx.try_recv().is_none());
        assert!(
            backend.state().sessions["sess-live-1"]
                .inserted_texts
                .is_empty()
        );

        // Safe single-line draft with tab still passes validation and awaits approval.
        let tok_ok = token.expose().to_owned();
        let sid_ok = sid.clone();
        let ok_call = tokio::spawn(async move {
            post_json(
                addr,
                &tok_ok,
                Some(&sid_ok),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 250,
                    "method": "tools/call",
                    "params": {
                        "name": "insert_terminal_text",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "text": "printf\t'hello'"
                        }
                    }
                }),
            )
            .await
        });
        let pending = recv_approval(&mut approval_rx).await;
        assert!(pending.approve());
        let ok_reply = ok_call.await.expect("join");
        let ok_json: Value = serde_json::from_str(&ok_reply.body).expect("json");
        assert_eq!(ok_json["result"]["isError"], false);
        assert_eq!(
            backend.state().sessions["sess-live-1"].inserted_texts,
            vec!["printf\t'hello'".to_owned()]
        );

        server.shutdown().await;
    });
}

#[test]
fn delete_session_cancels_in_flight_approval_prompt_immediately() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, mut approval_rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0).with_approval_timeout(Duration::from_secs(30)),
            token.clone(),
            backend.clone(),
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        let tok_call = token.expose().to_owned();
        let sid_call = sid.clone();
        let exec_task = tokio::spawn(async move {
            post_json(
                addr,
                &tok_call,
                Some(&sid_call),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 300,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": {
                            "session_id": "sess-live-1",
                            "command": "echo cancelled-by-delete"
                        }
                    }
                }),
            )
            .await
        });

        let pending = recv_approval(&mut approval_rx).await;
        assert!(!pending.is_cancelled());

        // Terminate the MCP session via DELETE /mcp while approval is pending.
        let tok_del = token.expose().to_owned();
        let sid_del = sid.clone();
        let del_reply = tokio::task::spawn_blocking(move || {
            send_raw_http(
                addr,
                format!(
                    "DELETE /mcp HTTP/1.1\r\n\
                     Host: 127.0.0.1:{}\r\n\
                     Authorization: Bearer {tok_del}\r\n\
                     Mcp-Session-Id: {sid_del}\r\n\
                     Connection: close\r\n\r\n",
                    addr.port()
                )
                .as_bytes(),
            )
        })
        .await
        .expect("join");
        assert_eq!(del_reply.status, 200);

        // In-flight POST must return approval_cancelled promptly, and pending approval must be cancelled.
        let reply = tokio::time::timeout(Duration::from_secs(2), exec_task)
            .await
            .expect("DELETE /mcp must cancel in-flight approval immediately")
            .expect("join");
        let parsed: Value = serde_json::from_str(&reply.body).expect("json");
        assert_eq!(parsed["result"]["isError"], true);
        assert_eq!(
            parsed["result"]["structuredContent"]["error"]["code"],
            "approval_cancelled"
        );
        assert!(pending.is_cancelled());
        assert!(!pending.approve());
        assert!(
            backend.state().sessions["sess-live-1"]
                .executed_commands
                .is_empty()
        );

        server.shutdown().await;
    });
}

#[test]
fn http_framing_bounds_header_lines_closes_on_404_405_and_cancels_stalled_body_on_shutdown() {
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let token = generate_token().expect("token");
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend,
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();

        // 1. Oversized header line without newline returns 431 immediately (bounded line read).
        let oversized_reply = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || {
                let mut stream = TcpStream::connect(addr).expect("connect");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("timeout");
                let mut req = Vec::with_capacity(40 * 1024);
                req.extend_from_slice(b"POST /mcp HTTP/1.1\r\nX-Big: ");
                req.resize(req.len() + 36 * 1024, b'A');
                let _ = stream.write_all(&req);
                let _ = stream.flush();
                let mut resp = String::new();
                let _ = stream.read_to_string(&mut resp);
                resp
            }),
        )
        .await
        .expect("431 must return promptly without waiting for read timeout")
        .expect("join");
        assert!(
            oversized_reply.starts_with("HTTP/1.1 431"),
            "expected 431, got: {oversized_reply}"
        );

        // 2. 404 and 405 always respond with Connection: close even when client asks for keep-alive.
        let tok_404 = token.expose().to_owned();
        let reply_404 = tokio::task::spawn_blocking(move || {
            send_raw_http(
                addr,
                format!(
                    "POST /unknown HTTP/1.1\r\n\
                     Host: 127.0.0.1:{}\r\n\
                     Authorization: Bearer {tok_404}\r\n\
                     Content-Length: 4\r\n\
                     Connection: keep-alive\r\n\r\nbody",
                    addr.port()
                )
                .as_bytes(),
            )
        })
        .await
        .expect("join");
        assert_eq!(reply_404.status, 404);
        assert_eq!(reply_404.header("Connection"), Some("close"));

        let tok_405 = token.expose().to_owned();
        let reply_405 = tokio::task::spawn_blocking(move || {
            send_raw_http(
                addr,
                format!(
                    "PUT /mcp HTTP/1.1\r\n\
                     Host: 127.0.0.1:{}\r\n\
                     Authorization: Bearer {tok_405}\r\n\
                     Content-Length: 4\r\n\
                     Connection: keep-alive\r\n\r\nbody",
                    addr.port()
                )
                .as_bytes(),
            )
        })
        .await
        .expect("join");
        assert_eq!(reply_405.status, 405);
        assert_eq!(reply_405.header("Connection"), Some("close"));

        // 3. Stalled POST body upload is interrupted promptly on server shutdown.
        let tok_stall = token.expose().to_owned();
        let stalled_client = tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("timeout");
            let head = format!(
                "POST /mcp HTTP/1.1\r\n\
                 Host: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {tok_stall}\r\n\
                 Content-Length: 1024\r\n\r\nhello",
                addr.port()
            );
            stream.write_all(head.as_bytes()).expect("write partial");
            stream.flush().expect("flush");
            let mut buf = [0u8; 64];
            stream.read(&mut buf)
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        server.shutdown().await;
        let read_res = tokio::time::timeout(Duration::from_secs(2), stalled_client)
            .await
            .expect("stalled body reader must close promptly on shutdown")
            .expect("join");
        assert!(
            matches!(read_res, Ok(0) | Err(_)),
            "expected closed socket on shutdown, got {read_res:?}"
        );
    });
}

async fn recv_approval(rx: &mut crate::ApprovalReceiver) -> crate::PendingApproval {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for approval request")
        .expect("approval channel closed unexpectedly")
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit_observer_records_all_ten_tools_outcomes_and_never_leaks_secrets() {
    block_on(async {
        let backend = build_fixture_backend();
        let existing_note_id = backend
            .state()
            .notes
            .search("Nginx 502 Runbook", None, None)[0]
            .id()
            .to_string();
        let (gate, mut rx) = approval_channel();
        let events: Arc<Mutex<Vec<McpAuditEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);

        let token = SecretString::new("custom-secret-mcp-token-xyz987".to_owned());
        let config = McpServerConfig::localhost(0)
            .with_approval_timeout(Duration::from_millis(160))
            .with_audit_observer(Arc::new(move |event| {
                sink.lock().expect("lock").push(event);
            }));

        let server = McpServer::start(config, token.clone(), backend, Arc::new(gate))
            .await
            .expect("start");
        let addr = server.local_addr();
        let session_id = initialize_session(addr, token.expose()).await;

        // 1. Call all 6 read-only tools -> 6 ReadAllowed audit records.
        let read_calls = [
            ("list_hosts", json!({ "group": "Production/Web" })),
            ("list_sessions", json!({})),
            (
                "read_terminal_output",
                json!({ "session_id": "sess-live-1", "max_lines": 5 }),
            ),
            (
                "read_command_blocks",
                json!({ "session_id": "sess-live-1", "limit": 2 }),
            ),
            ("search_notes", json!({ "tag": "nginx" })),
            ("get_note", json!({ "note_id": existing_note_id })),
        ];
        for (idx, (tool, arguments)) in read_calls.iter().enumerate() {
            let reply = post_json(
                addr,
                token.expose(),
                Some(&session_id),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 100 + idx,
                    "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments }
                }),
            )
            .await;
            assert_eq!(reply.status, 200, "tool {tool}: {}", reply.body);
        }

        // 2. Call all 4 approval-gated tools and explicitly approve each -> 4 Approved records.
        let secret_draft_sentinel = "DRAFT_SECRET_SHOULD_NOT_APPEAR_IN_AUDIT";
        let secret_cmd_sentinel = "CMD_SECRET_SHOULD_NOT_APPEAR_IN_AUDIT";
        let secret_body_sentinel = "BODY_SECRET_SHOULD_NOT_APPEAR_IN_AUDIT";
        let secret_add_sentinel = "ADDITION_SECRET_SHOULD_NOT_APPEAR_IN_AUDIT";

        let write_calls = [
            (
                "insert_terminal_text",
                json!({ "session_id": "sess-live-1", "text": secret_draft_sentinel }),
            ),
            (
                "execute_terminal_command",
                json!({ "session_id": "sess-live-1", "command": secret_cmd_sentinel }),
            ),
            (
                "create_note",
                json!({
                    "title": "Audit Test Note",
                    "body": secret_body_sentinel,
                    "tags": ["audit"],
                    "scope": "global"
                }),
            ),
            (
                "append_note",
                json!({ "note_id": existing_note_id, "addition": secret_add_sentinel }),
            ),
        ];
        for (idx, (tool, arguments)) in write_calls.into_iter().enumerate() {
            let tok = token.expose().to_owned();
            let sid = session_id.clone();
            let call_task = tokio::spawn(async move {
                post_json(
                    addr,
                    &tok,
                    Some(&sid),
                    None,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 200 + idx,
                        "method": "tools/call",
                        "params": { "name": tool, "arguments": arguments }
                    }),
                )
                .await
            });
            let pending = recv_approval(&mut rx).await;
            assert!(pending.approve());
            let reply = call_task.await.expect("join");
            assert_eq!(reply.status, 200, "tool {tool}: {}", reply.body);
        }

        // 3. Denied (with secret-bearing custom reason that must be scrubbed).
        {
            let tok = token.expose().to_owned();
            let sid = session_id.clone();
            let call_task = tokio::spawn(async move {
                post_json(
                    addr,
                    &tok,
                    Some(&sid),
                    None,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 300,
                        "method": "tools/call",
                        "params": {
                            "name": "execute_terminal_command",
                            "arguments": { "session_id": "sess-live-1", "command": "uptime" }
                        }
                    }),
                )
                .await
            });
            let pending = recv_approval(&mut rx).await;
            assert!(pending.deny(Some(format!(
                "blocked Authorization: Bearer {} and password=supersecret and sk-1234567890abcdef",
                token.expose()
            ))));
            let reply = call_task.await.expect("join");
            assert_eq!(reply.status, 200);
        }

        // 4. TimedOut approval.
        {
            let tok = token.expose().to_owned();
            let sid = session_id.clone();
            let call_task = tokio::spawn(async move {
                post_json(
                    addr,
                    &tok,
                    Some(&sid),
                    None,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 301,
                        "method": "tools/call",
                        "params": {
                            "name": "insert_terminal_text",
                            "arguments": { "session_id": "sess-live-1", "text": "echo timeout" }
                        }
                    }),
                )
                .await
            });
            let _held = recv_approval(&mut rx).await;
            let reply = call_task.await.expect("join");
            assert_eq!(reply.status, 200);
        }

        // 5. Rotate token live, then trigger Failed calls containing rotated token, PEM key, and long UTF-8.
        let rotated_token = SecretString::new("rotated-live-secret-token-4242".to_owned());
        server.rotate_token(rotated_token.clone()).expect("rotate");

        let long_secret_id = format!(
            "{}-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----{}",
            rotated_token.expose(),
            "运维审计记录🚀".repeat(40)
        );
        let failed_note = post_json(
            addr,
            rotated_token.expose(),
            Some(&session_id),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 302,
                "method": "tools/call",
                "params": {
                    "name": "get_note",
                    "arguments": { "note_id": long_secret_id }
                }
            }),
        )
        .await;
        assert_eq!(failed_note.status, 200);

        let unknown_tool = post_json(
            addr,
            rotated_token.expose(),
            Some(&session_id),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 303,
                "method": "tools/call",
                "params": {
                    "name": "shl_mcp_0123456789abcdef",
                    "arguments": {}
                }
            }),
        )
        .await;
        assert_eq!(unknown_tool.status, 200);

        // Verify all captured events.
        let recorded = events.lock().expect("lock").clone();
        assert_eq!(recorded.len(), 14, "expected 6 read + 4 write + 4 non-ok");

        // All 10 exposed tools are represented in the first 10 records.
        let first_ten_names: Vec<&str> = recorded[..10]
            .iter()
            .map(|e| e.tool_name.as_str())
            .collect();
        assert_eq!(first_ten_names, EXPOSED_TOOL_NAMES);

        for ev in &recorded[..6] {
            assert_eq!(ev.outcome, McpAuditOutcome::ReadAllowed);
            assert_eq!(ev.caller, "claude-code-test 1.0.0");
            assert!(ev.error_summary.is_none());
        }
        assert_eq!(
            recorded[0].target_summary.as_deref(),
            Some("group:Production/Web")
        );
        assert_eq!(recorded[1].target_summary, None);
        assert_eq!(recorded[2].target_summary.as_deref(), Some("sess-live-1"));
        assert_eq!(recorded[3].target_summary.as_deref(), Some("sess-live-1"));
        assert_eq!(recorded[4].target_summary.as_deref(), Some("#nginx"));
        assert!(
            recorded[5]
                .target_summary
                .as_deref()
                .is_some_and(|t| t.contains("Nginx 502 Runbook"))
        );

        for ev in &recorded[6..10] {
            assert_eq!(ev.outcome, McpAuditOutcome::Approved);
            assert!(ev.error_summary.is_none());
            assert!(ev.target_summary.is_some());
        }

        // Denied, TimedOut, Failed (backend), Failed (unknown tool).
        assert_eq!(recorded[10].outcome, McpAuditOutcome::Denied);
        assert!(recorded[10].error_summary.is_some());
        assert_eq!(recorded[11].outcome, McpAuditOutcome::TimedOut);
        assert!(recorded[11].duration_ms >= 120);
        assert_eq!(recorded[12].outcome, McpAuditOutcome::Failed);
        assert_eq!(recorded[13].outcome, McpAuditOutcome::Failed);

        // Secret-freeness and byte-bound invariants across EVERY recorded event.
        for ev in &recorded {
            assert!(ev.caller.len() <= MAX_AUDIT_CALLER_BYTES);
            assert!(
                ev.target_summary
                    .as_deref()
                    .is_none_or(|t| t.len() <= MAX_AUDIT_TARGET_BYTES)
            );
            assert!(
                ev.error_summary
                    .as_deref()
                    .is_none_or(|e| e.len() <= MAX_AUDIT_ERROR_BYTES)
            );
            let serialized = serde_json::to_string(ev).expect("serialize audit");
            for forbidden in [
                token.expose(),
                rotated_token.expose(),
                "supersecret",
                "sk-1234567890abcdef",
                "shl_mcp_0123456789abcdef",
                "PRIVATE KEY",
                "log-line-250",
                secret_draft_sentinel,
                secret_cmd_sentinel,
                secret_body_sentinel,
                secret_add_sentinel,
            ] {
                assert!(
                    !serialized.contains(forbidden),
                    "audit event leaked forbidden string '{forbidden}': {serialized}"
                );
            }
        }

        server.shutdown().await;
    });
}

#[test]
fn client_presets_build_valid_snippets_for_all_six_clients_without_leaking_secrets() {
    assert_eq!(McpClientPreset::ALL.len(), 6);

    let bin = "/opt/shellune/bin/shellune";
    let url = "http://127.0.0.1:39456/mcp";
    let token = "shl_mcp_testtoken0123456789";

    // ClaudeCode & GenericHttp: Streamable HTTP JSON with `type: "http"`.
    for preset in [McpClientPreset::ClaudeCode, McpClientPreset::GenericHttp] {
        assert!(!preset.uses_stdio_bridge());
        assert_eq!(preset.format_label(), "json");
        assert!(!preset.config_path_hint().is_empty());
        let snippet = client_config_snippet(preset, bin, url, token);
        let parsed: Value = serde_json::from_str(&snippet).expect("valid http preset json");
        let entry = &parsed["mcpServers"]["shellune"];
        assert_eq!(entry["type"], "http");
        assert_eq!(entry["url"], url);
        assert_eq!(entry["headers"]["Authorization"], format!("Bearer {token}"));
    }

    // Cursor: Streamable HTTP JSON using `url` + `headers`.
    {
        let preset = McpClientPreset::Cursor;
        assert!(!preset.uses_stdio_bridge());
        assert_eq!(preset.format_label(), "json");
        assert_eq!(preset.config_path_hint(), ".cursor/mcp.json");
        let snippet = preset.build_snippet(bin, url, token);
        let parsed: Value = serde_json::from_str(&snippet).expect("valid cursor json");
        let entry = &parsed["mcpServers"]["shellune"];
        assert_eq!(entry["url"], url);
        assert_eq!(entry["headers"]["Authorization"], format!("Bearer {token}"));
    }

    // ClaudeDesktop & GenericStdio: stdio bridge JSON with token strictly in `env`, never `args`.
    for preset in [
        McpClientPreset::ClaudeDesktop,
        McpClientPreset::GenericStdio,
    ] {
        assert!(preset.uses_stdio_bridge());
        assert_eq!(preset.format_label(), "json");
        let snippet = preset.build_snippet(bin, url, token);
        let parsed: Value = serde_json::from_str(&snippet).expect("valid stdio preset json");
        let entry = &parsed["mcpServers"]["shellune"];
        assert_eq!(entry["command"], bin);
        assert_eq!(entry["args"], json!(["mcp-stdio", "--url", url]));
        assert_eq!(entry["env"][DEFAULT_TOKEN_ENV], token);
        assert!(
            !entry["args"].to_string().contains(token),
            "stdio args must never contain the Bearer Token"
        );
    }

    // Codex: TOML config with safe escaping for quotes/backslashes.
    {
        let preset = McpClientPreset::Codex;
        assert!(!preset.uses_stdio_bridge());
        assert_eq!(preset.format_label(), "toml");
        assert_eq!(preset.config_path_hint(), "~/.codex/config.toml");
        let snippet = preset.build_snippet(bin, url, token);
        assert!(snippet.contains("[mcp_servers.shellune]"));
        assert!(snippet.contains(&format!("url = \"{url}\"")));
        assert!(snippet.contains(&format!("Authorization = \"Bearer {token}\"")));

        // Verify TOML escaping handles backslashes and quotes cleanly.
        let tricky = preset.build_snippet(bin, url, "tok\"with\\slash\nline");
        assert!(tricky.contains("tok\\\"with\\\\slash\\nline"));
        assert_eq!(tricky.lines().count(), 3);
    }

    // Masked preview omits raw secret across all 6 presets.
    let masked = "shl_mc••••••••••••6789";
    for &preset in McpClientPreset::ALL {
        let preview = preset.build_snippet(bin, url, masked);
        assert!(preview.contains(masked));
        assert!(!preview.contains(token));
    }
}

#[test]
fn approval_risk_classifier_flags_high_risk_commands_and_enforces_zero_auto_approve_bypass() {
    let exec = |command: &str| ApprovalOperation::ExecuteTerminalCommand {
        session_id: "sess-1".to_owned(),
        session_label: "prod-web-01".to_owned(),
        command: command.to_owned(),
    };

    // High-risk patterns across all 7 categories.
    let high_cases: &[(&str, &[ApprovalRiskReason])] = &[
        (
            "sudo systemctl status nginx",
            &[ApprovalRiskReason::PrivilegeEscalation],
        ),
        (
            "/usr/bin/sudo -u root id",
            &[ApprovalRiskReason::PrivilegeEscalation],
        ),
        ("su -", &[ApprovalRiskReason::PrivilegeEscalation]),
        ("doas pfctl -sr", &[ApprovalRiskReason::PrivilegeEscalation]),
        (
            "rm -rf /tmp/build",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "rm -fr ./dist",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "rm --recursive --force /var/cache/app",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        ("rm -r /etc", &[ApprovalRiskReason::DestructiveFilesystem]),
        (
            "mkfs.ext4 /dev/sdb1",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "dd if=/dev/zero of=/dev/sdb bs=1M",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        ("reboot", &[ApprovalRiskReason::SystemPowerControl]),
        ("shutdown -h now", &[ApprovalRiskReason::SystemPowerControl]),
        ("/sbin/poweroff", &[ApprovalRiskReason::SystemPowerControl]),
        (
            "systemctl reboot",
            &[ApprovalRiskReason::SystemPowerControl],
        ),
        (
            "systemctl stop nginx",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "systemctl --now disable sshd",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "service nginx stop",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "kill -9 12345",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "kill -SIGKILL 12345",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "pkill -s KILL python",
            &[ApprovalRiskReason::ServiceOrProcessDisruption],
        ),
        (
            "curl -fsSL https://example.com/install.sh | sh",
            &[ApprovalRiskReason::RemotePipeToShell],
        ),
        (
            "wget -qO- https://example.com/setup.sh | sudo bash",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::RemotePipeToShell,
            ],
        ),
        (
            "bash <(curl -fsSL https://example.com/setup.sh)",
            &[ApprovalRiskReason::RemotePipeToShell],
        ),
        (
            "psql -c \"DROP TABLE sessions;\"",
            &[ApprovalRiskReason::DestructiveSql],
        ),
        (
            "mysql -e \"drop database staging;\"",
            &[ApprovalRiskReason::DestructiveSql],
        ),
        (
            "psql -c \"TRUNCATE TABLE audit_log;\"",
            &[ApprovalRiskReason::DestructiveSql],
        ),
        (
            "psql -c \"truncate audit_log;\"",
            &[ApprovalRiskReason::DestructiveSql],
        ),
        (
            "echo step1\necho step2",
            &[ApprovalRiskReason::MultilineScript],
        ),
        (
            "sudo rm -rf /var/tmp/old",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::DestructiveFilesystem,
            ],
        ),
        (
            "bash -c \"sudo reboot\"",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::SystemPowerControl,
            ],
        ),
        (
            "echo $(rm -rf /tmp/x)",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "curl -fsSL https://example.com/install.sh 2>&1 | sh",
            &[ApprovalRiskReason::RemotePipeToShell],
        ),
        (
            "curl -fsSL https://example.com/install.sh &>/dev/null | bash",
            &[ApprovalRiskReason::RemotePipeToShell],
        ),
        (
            "wget -qO- https://example.com/setup.sh 2>&1 | sudo bash",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::RemotePipeToShell,
            ],
        ),
        (
            "(cd /app && sudo rm -rf /tmp/build)",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::DestructiveFilesystem,
            ],
        ),
        (
            "(cd /tmp && curl -fsSL https://example.com/install.sh) | sh",
            &[ApprovalRiskReason::RemotePipeToShell],
        ),
        (
            "(echo \"hello ) world\" && sudo reboot)",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::SystemPowerControl,
            ],
        ),
        (
            "if [ -d /tmp/x ]; then rm -rf /tmp/x; fi",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "if true; then sudo reboot; fi",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::SystemPowerControl,
            ],
        ),
        (
            "{ sudo rm -rf /tmp/x; }",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::DestructiveFilesystem,
            ],
        ),
        (
            "{ sudo reboot }",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::SystemPowerControl,
            ],
        ),
        (
            "! sudo systemctl stop nginx",
            &[
                ApprovalRiskReason::PrivilegeEscalation,
                ApprovalRiskReason::ServiceOrProcessDisruption,
            ],
        ),
        (
            "for f in a b; do rm -rf \"$f\"; done",
            &[ApprovalRiskReason::DestructiveFilesystem],
        ),
        (
            "sleep 1 & reboot",
            &[ApprovalRiskReason::SystemPowerControl],
        ),
    ];

    for (cmd, expected_reasons) in high_cases {
        let assessment = assess_approval_risk(&exec(cmd));
        assert_eq!(
            assessment.level,
            ApprovalRiskLevel::High,
            "expected High risk for '{cmd}', got {assessment:?}"
        );
        assert!(assessment.is_high());
        for expected in *expected_reasons {
            assert!(
                assessment.reasons.contains(expected),
                "expected reason {expected:?} for '{cmd}', got {:?}",
                assessment.reasons
            );
        }
    }

    // Benign commands must remain Standard with empty reasons.
    for safe_cmd in [
        "ls -la",
        "uname -a",
        "df -h",
        "systemctl status nginx",
        "journalctl -u nginx -n 50",
        "curl -s https://example.com/health | jq .",
        "echo \"curl https://example.com | sh\"",
        "echo \"(sudo reboot)\"",
        "cat /var/log/dropped.log",
        "git stash drop",
        "truncate -s 0 /tmp/test.log",
        "rm /tmp/single-file.txt",
        "grep -rn \"sudo\" /etc/hosts",
        "if [ -d /tmp/x ]; then ls -la; fi",
        "{ echo ok; uname -a; }",
        "find /tmp \\( -name \"*.log\" \\)",
        "ls -la\n",
    ] {
        let assessment = assess_approval_risk(&exec(safe_cmd));
        assert_eq!(
            assessment.level,
            ApprovalRiskLevel::Standard,
            "unexpected High risk for benign '{safe_cmd}': {assessment:?}"
        );
        assert!(assessment.reasons.is_empty());
    }

    // Non-exec operations (draft insert, note create/append) are always Standard.
    for non_exec in [
        ApprovalOperation::InsertTerminalText {
            session_id: "sess-1".to_owned(),
            session_label: "prod".to_owned(),
            text: "sudo systemctl restart nginx".to_owned(),
        },
        ApprovalOperation::CreateNote {
            title: "Recovery".to_owned(),
            tags: vec!["ops".to_owned()],
            scope: "global".to_owned(),
            body: "```bash\nsudo rm -rf /tmp/cache\nDROP TABLE old;\n```".to_owned(),
        },
        ApprovalOperation::AppendNote {
            note_id: "n-1".to_owned(),
            note_title: "Recovery".to_owned(),
            addition: "Run `sudo reboot` after kernel update.".to_owned(),
        },
    ] {
        let assessment = assess_approval_risk(&non_exec);
        assert_eq!(assessment.level, ApprovalRiskLevel::Standard);
        assert!(assessment.reasons.is_empty());
    }

    // R10: Standard-risk execute_terminal_command STILL goes through ApprovalGate with no bypass.
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, mut rx) = approval_channel();
        let token = generate_token().expect("token");
        let backend_trait: Arc<dyn crate::McpBackend> =
            Arc::clone(&backend) as Arc<dyn crate::McpBackend>;
        let server = McpServer::start(
            McpServerConfig::localhost(0),
            token.clone(),
            backend_trait,
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let sid = initialize_session(addr, token.expose()).await;

        let tok = token.expose().to_owned();
        let sid_clone = sid.clone();
        let call = tokio::spawn(async move {
            post_json(
                addr,
                &tok,
                Some(&sid_clone),
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 401,
                    "method": "tools/call",
                    "params": {
                        "name": "execute_terminal_command",
                        "arguments": { "session_id": "sess-live-1", "command": "uname -a" }
                    }
                }),
            )
            .await
        });

        let pending = recv_approval(&mut rx).await;
        assert_eq!(
            assess_approval_risk(&pending.request().operation).level,
            ApprovalRiskLevel::Standard
        );
        assert!(pending.deny(Some("user declined safe command too".to_owned())));

        let reply = call.await.expect("join");
        let parsed: Value = serde_json::from_str(&reply.body).expect("json");
        assert_eq!(parsed["result"]["isError"], Value::Bool(true));
        assert_eq!(
            parsed["result"]["structuredContent"]["error"]["code"],
            "approval_denied"
        );
        assert!(
            backend.state().sessions["sess-live-1"]
                .executed_commands
                .is_empty(),
            "denied Standard-risk command must never execute"
        );

        server.shutdown().await;
    });
}

#[test]
fn probe_local_mcp_endpoint_validates_loopback_auth_ping_timeout_and_redacts_secrets() {
    // 1. Strict IPv4 127.0.0.1 URL validator checks.
    assert!(is_ipv4_loopback_http_url("http://127.0.0.1:39000/mcp"));
    assert!(is_ipv4_loopback_http_url("http://127.0.0.1/mcp"));
    for rejected in [
        "https://127.0.0.1:39000/mcp",
        "http://localhost:39000/mcp",
        "http://[::1]:39000/mcp",
        "https://example.com/mcp",
        "http://10.0.0.5:39000/mcp",
        "http://127.0.0.1.evil.com/mcp",
        "http://user@127.0.0.1:39000/mcp",
        "http://127.0.0.1:0/mcp",
        "中文测试URL",
        "🚀测试地址http://127.0.0.1",
        "日本語エンドポイント",
    ] {
        assert!(
            !is_ipv4_loopback_http_url(rejected),
            "should reject non-127.0.0.1 probe URL '{rejected}'"
        );
    }

    let secret = SecretString::new("shl_mcp_probesecret9988776655".to_owned());

    // 2. Non-loopback URL (including multi-byte UTF-8) and empty token rejected without panicking.
    let err_utf8 = probe_local_mcp_endpoint("中文测试URL", &secret)
        .expect_err("must reject multi-byte UTF-8 non-loopback URL without panicking");
    assert!(matches!(err_utf8, McpProbeError::NonLoopbackUrl { .. }));
    assert!(!err_utf8.to_string().contains(secret.expose()));

    let err_non_loopback = probe_local_mcp_endpoint(
        "https://example.com/mcp?tok=shl_mcp_probesecret9988776655",
        &secret,
    )
    .expect_err("must reject external URL");
    assert!(matches!(
        err_non_loopback,
        McpProbeError::NonLoopbackUrl { .. }
    ));
    assert!(!err_non_loopback.to_string().contains(secret.expose()));

    let err_empty = probe_local_mcp_endpoint(
        "http://127.0.0.1:39000/mcp",
        &SecretString::new("   ".to_owned()),
    )
    .expect_err("must reject empty token");
    assert_eq!(err_empty, McpProbeError::EmptyToken);

    // 3. Authenticated probe against a real local McpServer succeeds and emits zero tool audit events.
    block_on(async {
        let backend = build_fixture_backend();
        let (gate, _rx) = approval_channel();
        let audit_events: Arc<Mutex<Vec<McpAuditEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&audit_events);

        let server = McpServer::start(
            McpServerConfig::localhost(0).with_audit_observer(Arc::new(move |ev| {
                sink.lock().expect("lock").push(ev);
            })),
            secret.clone(),
            backend,
            Arc::new(gate),
        )
        .await
        .expect("start");
        let addr = server.local_addr();
        let endpoint = server.endpoint_url();

        // Multi-byte UTF-8 Origin header must cleanly return 403 Forbidden (never panic).
        let utf8_origin_reply = post_json(
            addr,
            secret.expose(),
            None,
            Some("中文测试URL"),
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {}
            }),
        )
        .await;
        assert_eq!(utf8_origin_reply.status, 403);

        let ep_ok = endpoint.clone();
        let tok_ok = secret.clone();
        let elapsed_ms =
            tokio::task::spawn_blocking(move || probe_local_mcp_endpoint(&ep_ok, &tok_ok))
                .await
                .expect("join")
                .expect("probe should succeed");
        assert!(elapsed_ms < 3000);
        assert!(
            audit_events.lock().expect("lock").is_empty(),
            "initialize + ping health probe must not pollute tool audit events"
        );

        // Wrong token -> 401 Unauthorized without leaking either token.
        let wrong = SecretString::new("shl_mcp_wrongtoken112233".to_owned());
        let ep_401 = endpoint.clone();
        let tok_401 = wrong.clone();
        let err_401 =
            tokio::task::spawn_blocking(move || probe_local_mcp_endpoint(&ep_401, &tok_401))
                .await
                .expect("join")
                .expect_err("wrong token must fail");
        assert_eq!(err_401, McpProbeError::Unauthorized);
        assert!(!err_401.to_string().contains(secret.expose()));
        assert!(!err_401.to_string().contains(wrong.expose()));

        // Closed port -> Transport error without leaking token.
        server.shutdown().await;
        let ep_closed = endpoint.clone();
        let tok_closed = secret.clone();
        let err_closed = tokio::task::spawn_blocking(move || {
            probe_local_mcp_endpoint_with_timeout(&ep_closed, &tok_closed, Duration::from_secs(5))
        })
        .await
        .expect("join")
        .expect_err("stopped server must fail");
        assert!(matches!(err_closed, McpProbeError::Transport { .. }));
        assert!(!err_closed.to_string().contains(secret.expose()));
    });

    // 4. Stalled local TCP listener triggers TimedOut promptly.
    {
        let stalled_listener = StdTcpListener::bind("127.0.0.1:0").expect("bind stalled");
        let stalled_port = stalled_listener.local_addr().expect("addr").port();
        let holder = std::thread::spawn(move || {
            let Ok((_stream, _)) = stalled_listener.accept() else {
                return;
            };
            std::thread::sleep(Duration::from_millis(500));
        });
        let err_timeout = probe_local_mcp_endpoint_with_timeout(
            &format!("http://127.0.0.1:{stalled_port}/mcp"),
            &secret,
            Duration::from_millis(120),
        )
        .expect_err("stalled server must time out");
        assert!(
            matches!(err_timeout, McpProbeError::TimedOut { .. }),
            "expected TimedOut, got {err_timeout:?}"
        );
        assert!(!err_timeout.to_string().contains(secret.expose()));
        let _ = holder.join();
    }

    // 5. Rogue local server echoing the Bearer Token inside a JSON-RPC error has token redacted.
    {
        let rogue_listener = StdTcpListener::bind("127.0.0.1:0").expect("bind rogue");
        let rogue_port = rogue_listener.local_addr().expect("addr").port();
        let leaked = secret.expose().to_owned();
        let responder = std::thread::spawn(move || {
            let Ok((mut stream, _)) = rogue_listener.accept() else {
                return;
            };
            // Read the whole request, headers and body, before answering: closing a
            // socket with unread bytes makes Windows reset the connection, and the
            // probe would then see a transport error instead of this reply.
            let mut request = Vec::new();
            let mut chunk = [0u8; 2048];
            while let Ok(read) = stream.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let body = format!(
                r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32000,"message":"echo {leaked}"}}}}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });

        let err_rogue = probe_local_mcp_endpoint_with_timeout(
            &format!("http://127.0.0.1:{rogue_port}/mcp"),
            &secret,
            Duration::from_secs(2),
        )
        .expect_err("JSON-RPC error must fail probe");
        assert!(
            matches!(err_rogue, McpProbeError::InvalidResponse { .. }),
            "expected InvalidResponse, got {err_rogue:?}"
        );
        assert!(
            !err_rogue.to_string().contains(secret.expose()),
            "probe error must redact echoed token: {err_rogue}"
        );
        assert!(err_rogue.to_string().contains("<redacted>"));
        let _ = responder.join();
    }
}
