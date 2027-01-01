//! The local MCP server and its approval banner.

use super::*;

struct McpHttpReply {
    status: u16,
    session_id: Option<String>,
    body: String,
}

fn mcp_http_post_blocking(
    port: u16,
    token: Option<&str>,
    origin: Option<&str>,
    session_id: Option<&str>,
    json_body: &str,
) -> std::io::Result<McpHttpReply> {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;

    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;

    let mut req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nConnection: close\r\nContent-Length: {}\r\n",
        json_body.len()
    );
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(orig) = origin {
        req.push_str(&format!("Origin: {orig}\r\n"));
    }
    if let Some(sid) = session_id {
        req.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(json_body);

    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed HTTP"))?;
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let mut resp_session = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("mcp-session-id")
        {
            resp_session = Some(v.trim().to_owned());
        }
    }
    Ok(McpHttpReply {
        status,
        session_id: resp_session,
        body: body.to_owned(),
    })
}

fn mcp_http_delete_blocking(port: u16, token: &str, session_id: &str) -> std::io::Result<u16> {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;

    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;

    let req = format!(
        "DELETE /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session_id}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let status = text
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Ok(status)
}

fn spawn_mcp_post(
    port: u16,
    token: Option<String>,
    origin: Option<String>,
    session_id: Option<String>,
    json_body: String,
) -> std::sync::mpsc::Receiver<std::io::Result<McpHttpReply>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = mcp_http_post_blocking(
            port,
            token.as_deref(),
            origin.as_deref(),
            session_id.as_deref(),
            &json_body,
        );
        let _ = tx.send(res);
    });
    rx
}

fn pump_until_mcp_reply(
    cx: &mut VisualTestContext,
    rx: &std::sync::mpsc::Receiver<std::io::Result<McpHttpReply>>,
) -> std::io::Result<McpHttpReply> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if let Ok(reply) = rx.try_recv() {
            return reply;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("timed out waiting for MCP HTTP response");
}

fn wait_for_mcp_approval(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    selector: &'static str,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let has_pending =
            cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test() > 0);
        if has_pending && cx.debug_bounds(selector).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("timed out waiting for MCP approval banner control '{selector}'");
}

/// Picks entry `index` of the MCP settings page's client drop-down (0 Claude Code,
/// 1 Cursor, 6 Claude Desktop, 7 Codex, 8 Generic).
fn pick_mcp_client(cx: &mut VisualTestContext, index: usize) {
    click(cx, "settings.mcp.client_picker");
    let option: &'static str =
        Box::leak(format!("settings.mcp.client_picker.option.{index}").into_boxed_str());
    click(cx, option);
}

fn mcp_initialize_session(cx: &mut VisualTestContext, port: u16, token: &str) -> String {
    let init_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": shellune_mcp::MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "claude-code", "version": "1.2.3" }
        }
    })
    .to_string();
    let rx = spawn_mcp_post(port, Some(token.to_owned()), None, None, init_body);
    let reply = pump_until_mcp_reply(cx, &rx).expect("initialize HTTP succeeded");
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.session_id.expect("Mcp-Session-Id issued")
}

#[gpui::test]
fn mcp_defaults_off_and_r1_toggle_starts_rotates_copies_and_stops_cleanly(cx: &mut TestAppContext) {
    use shellune_storage::SecretStore as _;
    let dir = TempDir::new("mcp-r1-lifecycle");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());

    // Seed an SSH host (with username/identity file that must NEVER leak in MCP list_hosts).
    let mut book = shellune_storage::HostBook::new();
    let mut ssh_host =
        shellune_core::HostConfig::new("prod-api", "10.99.0.10", 22, "deploy-secret-user")
            .expect("valid ssh host");
    ssh_host.set_group(Some("prod/web".to_owned()));
    ssh_host.set_allow_mcp(true);
    book.insert(ssh_host).expect("insert host");
    let mut locked_host =
        shellune_core::HostConfig::new("locked-db", "10.99.0.11", 22, "db-secret-user")
            .expect("valid locked ssh host");
    locked_host.set_group(Some("prod/db".to_owned()));
    assert!(
        !locked_host.allow_mcp(),
        "a host defaults to MCP use off (R6)"
    );
    let locked_host_id = locked_host.id();
    book.insert(locked_host).expect("insert locked host");
    dir.store().save(&book).expect("save hosts");

    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);

    // 1. MCP defaults strictly OFF: zero listener bound and no mcp.json created.
    cx.update(|_window, app| {
        let v = view.read(app);
        assert!(!v.mcp_enabled(), "MCP server must default to off (R1, R7)");
        assert!(!v.mcp_running(), "no loopback port listened on startup");
        assert!(v.mcp_endpoint_url().is_none());
    });
    assert!(
        !shellune_storage::McpSettingsStore::at(dir.path())
            .path()
            .exists(),
        "mcp.json is not created while untouched"
    );

    // 2. Enable Local MCP Server from Settings -> AI & MCP -> Local MCP Server.
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
    click(cx, "settings.mcp.enabled");
    cx.run_until_parked();

    let (port, token, endpoint) = cx.update(|_window, app| {
        let v = view.read(app);
        assert!(v.mcp_enabled());
        assert!(v.mcp_running());
        let port = v.mcp_bound_port_for_test().expect("bound loopback port");
        let token = v.mcp_token_for_test().expect("token generated");
        let endpoint = v.mcp_endpoint_url().expect("endpoint url");
        assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");
        (port, token, endpoint)
    });

    // Verify mcp.json contains NO plaintext token and AppSecret::McpToken holds it.
    let raw_mcp_json =
        std::fs::read_to_string(shellune_storage::McpSettingsStore::at(dir.path()).path())
            .expect("mcp.json persisted");
    assert!(
        !raw_mcp_json.contains(&token),
        "Bearer Token must NEVER be written to mcp.json"
    );
    assert_eq!(
        secrets
            .load_app(shellune_storage::AppSecret::McpToken)
            .expect("keyring read")
            .map(|s| s.expose().to_owned()),
        Some(token.clone()),
        "Bearer Token stored in device-local SecretStore (AppSecret::McpToken)"
    );

    // 3. Enforce Bearer Token (401) and anti-DNS-rebinding Origin check (403).
    let init_payload = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": shellune_mcp::MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "test-client" }
        }
    })
    .to_string();
    let rx_no_auth = spawn_mcp_post(port, None, None, None, init_payload.clone());
    assert_eq!(
        pump_until_mcp_reply(cx, &rx_no_auth).expect("401").status,
        401
    );

    let rx_evil_origin = spawn_mcp_post(
        port,
        Some(token.clone()),
        Some("https://evil.example".to_owned()),
        None,
        init_payload,
    );
    assert_eq!(
        pump_until_mcp_reply(cx, &rx_evil_origin)
            .expect("403")
            .status,
        403
    );

    // 4. Valid initialize + tools/list + desensitized list_hosts.
    let sid = mcp_initialize_session(cx, port, &token);
    let rx_tools = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
    );
    let tools_reply = pump_until_mcp_reply(cx, &rx_tools).expect("tools/list");
    assert_eq!(tools_reply.status, 200);
    let tools_json: serde_json::Value = serde_json::from_str(&tools_reply.body).expect("json");
    let names: Vec<&str> = tools_json["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, shellune_mcp::EXPOSED_TOOL_NAMES);
    // R7 exposes approval-gated connect_host and SFTP tools while R11 still forbids vault/auto-run tools.
    for gated in ["connect_host", "sftp_write_file", "sftp_delete_path"] {
        assert!(
            shellune_mcp::APPROVAL_GATED_TOOL_NAMES.contains(&gated),
            "{gated} must be approval-gated"
        );
    }
    for forbidden in ["auto_run", "read_vault_secrets", "export_private_key"] {
        assert!(!names.contains(&forbidden), "R11 forbids {forbidden}");
    }

    let rx_hosts = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "list_hosts", "arguments": {} }
        })
        .to_string(),
    );
    let hosts_reply = pump_until_mcp_reply(cx, &rx_hosts).expect("list_hosts");
    assert_eq!(hosts_reply.status, 200);
    assert!(
        hosts_reply.body.contains("prod-api"),
        "{}",
        hosts_reply.body
    );
    assert!(
        !hosts_reply.body.contains("deploy-secret-user"),
        "list_hosts must remain desensitized: {}",
        hosts_reply.body
    );
    assert!(
        !hosts_reply.body.contains("locked-db")
            && !hosts_reply.body.contains(&locked_host_id.to_string()),
        "unauthorized hosts must not be listed by MCP (R6): {}",
        hosts_reply.body
    );

    // Direct host-id calls to an unauthorized host are refused explicitly without
    // opening an approval prompt, and the refusal is recorded in the audit log (R6).
    let rx_locked = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "connect_host",
                "arguments": { "host_id": locked_host_id.to_string() }
            }
        })
        .to_string(),
    );
    let locked_reply = pump_until_mcp_reply(cx, &rx_locked).expect("connect_host denied");
    let locked_json: serde_json::Value = serde_json::from_str(&locked_reply.body).expect("json");
    assert_eq!(
        locked_json["result"]["isError"].as_bool(),
        Some(true),
        "{locked_json}"
    );
    assert_eq!(
        locked_json["result"]["structuredContent"]["error"]["code"].as_str(),
        Some("host_not_authorized"),
        "{locked_json}"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        0,
        "an unauthorized host is refused before any approval banner"
    );
    cx.run_until_parked();
    let audits = cx.update(|_window, app| view.read(app).mcp_audit_events_for_test());
    let locked_audit = audits
        .iter()
        .find(|event| {
            event.tool_name == "connect_host"
                && event.outcome == shellune_mcp::McpAuditOutcome::Failed
        })
        .unwrap_or_else(|| panic!("expected connect_host denial audit event: {audits:?}"));
    assert_eq!(
        locked_audit.target_summary.as_deref(),
        Some(locked_host_id.to_string().as_str())
    );
    assert!(
        locked_audit
            .error_summary
            .as_deref()
            .is_some_and(|summary| summary.contains("not authorized")),
        "{locked_audit:?}"
    );

    // 5. One-click copy for Streamable HTTP config (Claude Code preset: EnvVar default + Inline),
    //    stdio config (Claude Desktop preset), and token never echo secrets into toasts.
    click(cx, "settings.mcp.preset.copy");
    cx.run_until_parked();
    let http_env_clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("http env config copied");
    assert!(http_env_clip.contains(&endpoint), "{http_env_clip}");
    assert!(
        http_env_clip.contains("${SHELLUNE_MCP_TOKEN}") && !http_env_clip.contains(&token),
        "project-local Claude Code preset defaults to EnvVar token template (R9): {http_env_clip}"
    );
    click(cx, "settings.mcp.preset.token_mode.inline");
    click(cx, "settings.mcp.preset.copy");
    cx.run_until_parked();
    let http_clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("http inline config copied");
    assert!(http_clip.contains(&endpoint), "{http_clip}");
    assert!(
        http_clip.contains(&format!("Bearer {token}")),
        "{http_clip}"
    );
    assert!(
        cx.update(|_window, app| view.read(app).mcp_last_toast_detail_for_test().is_none()),
        "copying HTTP config must NOT echo Bearer Token into toast detail"
    );

    pick_mcp_client(cx, 6);
    click(cx, "settings.mcp.preset.copy");
    cx.run_until_parked();
    let stdio_clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("stdio config copied");
    assert!(stdio_clip.contains("mcp-stdio"), "{stdio_clip}");
    assert!(stdio_clip.contains(&endpoint), "{stdio_clip}");
    assert!(stdio_clip.contains("SHELLUNE_MCP_TOKEN"), "{stdio_clip}");
    assert!(stdio_clip.contains(&token), "{stdio_clip}");
    assert!(
        cx.update(|_window, app| view.read(app).mcp_last_toast_detail_for_test().is_none()),
        "copying stdio config must NOT echo Bearer Token into toast detail"
    );

    // 6. Live token rotation invalidates old token immediately and persists new token.
    //    Rotation is confirmed inline first; the token sits in the folded advanced section.
    //    The copy toasts fade first: in this tall window they sit over the token row.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.advanced");
    click(cx, "settings.mcp.advanced");
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.token.rotate");
    click(cx, "settings.mcp.token.rotate");
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.token.rotate.confirm");
    click(cx, "settings.mcp.token.rotate.confirm");
    cx.run_until_parked();
    let rotated = cx.update(|_window, app| view.read(app).mcp_token_for_test().expect("new token"));
    assert_ne!(rotated, token);
    assert_eq!(
        secrets
            .load_app(shellune_storage::AppSecret::McpToken)
            .expect("keyring read")
            .map(|s| s.expose().to_owned()),
        Some(rotated.clone())
    );
    let rx_old = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}).to_string(),
    );
    assert_eq!(pump_until_mcp_reply(cx, &rx_old).expect("401").status, 401);
    let new_sid = mcp_initialize_session(cx, port, &rotated);
    assert!(!new_sid.is_empty());

    // 7. Port-in-use error handling + Auto (0) recovery.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy port");
    let occupied_port = occupied.local_addr().expect("addr").port();
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_set_port(occupied_port, cx));
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        let v = view.read(app);
        assert!(!v.mcp_running(), "colliding port must not report running");
        assert!(
            v.mcp_status_error_for_test().is_some(),
            "colliding port must report clear error"
        );
    });
    click(cx, "settings.mcp.port.auto");
    cx.run_until_parked();
    drop(occupied);
    let recovered_port = cx.update(|_window, app| {
        let v = view.read(app);
        assert!(v.mcp_running(), "Auto (0) recovers cleanly on a free port");
        assert!(v.mcp_status_error_for_test().is_none());
        v.mcp_bound_port_for_test().expect("recovered port")
    });

    // 8. Disable MCP via R1 switch: immediately releases listener while preserving token.
    click(cx, "settings.mcp.enabled");
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).mcp_running()));
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", recovered_port)).is_err(),
        "loopback port must be closed immediately after disabling MCP"
    );
    assert_eq!(
        secrets
            .load_app(shellune_storage::AppSecret::McpToken)
            .expect("keyring read")
            .map(|s| s.expose().to_owned()),
        Some(rotated.clone()),
        "disabling MCP preserves AppSecret::McpToken"
    );

    // 9. Reopening window while disabled keeps MCP off and binds zero ports; re-enabling restores token.
    drop(view);
    let (reopened, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.update(|_window, app| {
        let v = reopened.read(app);
        assert!(!v.mcp_enabled(), "restart preserves disabled state");
        assert!(!v.mcp_running(), "restart never listens when disabled");
    });
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
    click(cx, "settings.mcp.enabled");
    cx.run_until_parked();
    cx.update(|_window, app| {
        let v = reopened.read(app);
        assert!(v.mcp_running());
        assert_eq!(v.mcp_token_for_test(), Some(rotated));
    });
}

#[gpui::test]
fn mcp_terminal_read_and_interactive_approval_approve_reject_timeout_non_blocking(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view_with_host(cx, |host| host.set_allow_mcp(true));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session_id = live_remote(cx, &view);

    // Feed multi-line scrollback + one OSC 133 command block into the live terminal pane.
    cx.update(|_window, app| {
        let pane = view
            .read(app)
            .pane_for_test(session_id)
            .expect("live terminal pane")
            .clone();
        pane.update(app, |pane, cx| {
            let mut stream = Vec::new();
            for i in 1..=25 {
                stream.extend_from_slice(format!("scrollback-line-{i}\r\n").as_bytes());
            }
            stream.extend_from_slice(b"\x1b]133;A\x07$ \x1b]133;B\x07uptime\r\n\x1b]133;C\x07up 42 days\r\n\x1b]133;D;0\x07");
            pane.feed_live_for_test(&stream, cx);
        });
    });
    cx.run_until_parked();

    // Enable MCP Server on 127.0.0.1.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_mcp_enabled(true, cx));
    });
    cx.run_until_parked();
    let (port, token) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().expect("port"),
            v.mcp_token_for_test().expect("token"),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);

    // 1. list_sessions + read_terminal_output (bounded truncation) + read_command_blocks.
    let rx_sessions = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":10,"method":"tools/call",
            "params":{"name":"list_sessions","arguments":{}}
        })
        .to_string(),
    );
    let sess_reply = pump_until_mcp_reply(cx, &rx_sessions).expect("list_sessions");
    let sess_json: serde_json::Value = serde_json::from_str(&sess_reply.body).expect("json");
    let sessions = sess_json["result"]["structuredContent"]["sessions"]
        .as_array()
        .expect("sessions array");
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0]["session_id"].as_str(),
        Some(session_id.to_string().as_str())
    );
    assert_eq!(sessions[0]["is_live"].as_bool(), Some(true));
    assert_eq!(sessions[0]["supports_terminal_io"].as_bool(), Some(true));

    let rx_tail = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"read_terminal_output","arguments":{
                "session_id": session_id.to_string(),
                "max_lines": 5,
                "max_bytes": 120
            }}
        })
        .to_string(),
    );
    let tail_reply = pump_until_mcp_reply(cx, &rx_tail).expect("read_terminal_output");
    let tail_json: serde_json::Value = serde_json::from_str(&tail_reply.body).expect("json");
    assert_eq!(tail_json["result"]["isError"].as_bool(), Some(false));
    assert_eq!(
        tail_json["result"]["structuredContent"]["truncated"].as_bool(),
        Some(true)
    );
    assert!(
        tail_json["result"]["structuredContent"]["text"]
            .as_str()
            .unwrap_or("")
            .len()
            <= 120
    );

    let rx_blocks = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":12,"method":"tools/call",
            "params":{"name":"read_command_blocks","arguments":{
                "session_id": session_id.to_string()
            }}
        })
        .to_string(),
    );
    let blocks_reply = pump_until_mcp_reply(cx, &rx_blocks).expect("read_command_blocks");
    let blocks_json: serde_json::Value = serde_json::from_str(&blocks_reply.body).expect("json");
    assert_eq!(blocks_json["result"]["isError"].as_bool(), Some(false));
    assert!(
        blocks_json["result"]["structuredContent"]["total_blocks"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    // 2. Approve `insert_terminal_text`: banner is non-blocking (no scrim), writes draft without Enter.
    let rx_insert = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":13,"method":"tools/call",
            "params":{"name":"insert_terminal_text","arguments":{
                "session_id": session_id.to_string(),
                "text": "echo draft"
            }}
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    assert!(cx.debug_bounds("mcp.approval.banner").is_some());
    assert!(cx.debug_bounds("mcp.approval.caller").is_some());
    assert!(cx.debug_bounds("mcp.approval.operation").is_some());
    assert!(cx.debug_bounds("mcp.approval.target").is_some());
    assert!(cx.debug_bounds("mcp.approval.content").is_some());
    assert!(
        cx.debug_bounds("modal.scrim").is_none(),
        "MCP approval banner must remain non-blocking (no scrim)"
    );
    click(cx, "mcp.approval.approve");
    let insert_reply = pump_until_mcp_reply(cx, &rx_insert).expect("insert approved");
    let insert_json: serde_json::Value = serde_json::from_str(&insert_reply.body).expect("json");
    assert_eq!(insert_json["result"]["isError"].as_bool(), Some(false));
    assert_eq!(
        insert_json["result"]["structuredContent"]["executed"].as_bool(),
        Some(false)
    );
    let sent_after_insert = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert!(
        sent_after_insert.ends_with(b"echo draft"),
        "draft text inserted without trailing Enter: {sent_after_insert:?}"
    );

    // The user cancels the draft before approving a separate command.
    cx.update(|_, app| {
        let pane = view.read(app).pane_for_test(session_id).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.receive_broadcast(
                &crate::app::terminal::BroadcastInput::Text("\x03".into()),
                cx,
            );
        });
    });

    // 3. Approve `execute_terminal_command`: submits with `\r`.
    let rx_exec = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":14,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": "uname -a"
            }}
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    click(cx, "mcp.approval.approve");
    let exec_reply = pump_until_mcp_reply(cx, &rx_exec).expect("exec approved");
    let exec_json: serde_json::Value = serde_json::from_str(&exec_reply.body).expect("json");
    assert_eq!(exec_json["result"]["isError"].as_bool(), Some(false));
    assert_eq!(
        exec_json["result"]["structuredContent"]["submitted"].as_bool(),
        Some(true)
    );
    let sent_after_exec = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert!(
        sent_after_exec.ends_with(b"uname -a\r"),
        "approved command submitted with Enter: {sent_after_exec:?}"
    );

    // 4. Reject `execute_terminal_command`: returns structured approval_denied and writes zero bytes.
    let rx_deny = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":15,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": format!("rm -rf{}", " /tmp/never-run".repeat(200))
            }}
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.deny");
    // The whole command is there without a press, and so is the decision, in the smallest
    // window with the largest text (R9).
    let small = size(px(720.), px(480.));
    let before = cx.update(|window, _| window.viewport_size());
    cx.simulate_resize(small);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Comfortable, cx)
        })
    });
    redraw(cx);
    redraw(cx);
    let body = bounds_of(cx, "mcp.approval.body");
    let command = bounds_of(cx, "mcp.approval.content");
    assert!(
        command.size.height > body.size.height,
        "all of it, scrolled in the body: {command:?} in {body:?}"
    );
    for shown in ["mcp.approval.full_target", "mcp.approval.high_risk.reasons"] {
        assert_inside_bounds(bounds_of(cx, shown), body, shown);
    }
    // Messages neither cover the decision nor move it, also over an open dialog.
    for modal in [false, true] {
        if modal {
            cx.update(|window, app| {
                view.update(app, |view, cx| view.toggle_palette(window, cx));
            });
        }
        for (viewport, zoom) in [(before, Zoom::Regular), (small, Zoom::Comfortable)] {
            let case = format!("modal {modal}, {viewport:?}");
            cx.simulate_resize(viewport);
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_zoom_for_test(zoom, cx);
                    view.clear_toasts_for_test(cx);
                });
            });
            redraw(cx);
            redraw(cx);
            assert_eq!(cx.debug_bounds("modal.scrim").is_some(), modal, "{case}");
            let buttons = ["mcp.approval.deny", "mcp.approval.approve"];
            let still = buttons.map(|button| bounds_of(cx, button));
            for bounds in still {
                assert_fits_inside(bounds, viewport, &case);
            }
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    for n in 0..3 {
                        let detail = Some("Connection lost. ".repeat(8));
                        view.toast_with_action(Tone::Danger, format!("Lost {n}"), detail, None, cx);
                    }
                });
            });
            redraw(cx);
            redraw(cx);
            assert_eq!(buttons.map(|button| bounds_of(cx, button)), still, "{case}");
            for open in [true, false] {
                click(cx, "mcp.approval.grants");
                redraw(cx);
                assert_eq!(
                    cx.debug_bounds("mcp.approval.manage").is_some(),
                    open,
                    "{case}"
                );
            }
        }
    }
    // Messages under the request wait for it, however many came.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            for n in 3..9 {
                let detail = Some("Connection lost. ".repeat(8));
                view.toast_with_action(Tone::Danger, format!("Lost {n}"), detail, None, cx);
            }
        });
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    redraw(cx);
    let lost = |cx: &mut VisualTestContext| {
        let toasts = cx.update(|_, app| view.read(app).toasts_for_test());
        toasts
            .iter()
            .filter(|(title, _)| title.starts_with("Lost"))
            .count()
    };
    assert_eq!(lost(cx), 9);
    click(cx, "mcp.approval.deny");
    let deny_reply = pump_until_mcp_reply(cx, &rx_deny).expect("exec denied");
    let deny_json: serde_json::Value = serde_json::from_str(&deny_reply.body).expect("json");
    assert_eq!(deny_json["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        deny_json["result"]["structuredContent"]["error"]["code"].as_str(),
        Some("approval_denied")
    );
    // Then they come a few at a time, inside the window, and each stays its full time.
    // New messages meanwhile take the place of the one shown longest, not of the one that
    // has just come back: no message is there for a moment only.
    let mut shown = std::collections::BTreeMap::<String, u32>::new();
    let mut since = std::collections::BTreeMap::<String, u32>::new();
    let mut quarters = 0;
    loop {
        if quarters > 0 && quarters % 9 == 0 && quarters <= 90 {
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.toast_with_action(
                        Tone::Positive,
                        format!("New {quarters}"),
                        None,
                        None,
                        cx,
                    );
                });
            });
        }
        cx.refresh().expect("refresh test window");
        cx.run_until_parked();
        let titles = cx.update(|_, app| view.read(app).toast_titles());
        if titles.is_empty() {
            break;
        }
        assert!(titles.len() <= 3, "{titles:?}");
        assert_fits_inside(bounds_of(cx, "toasts"), small, "toasts");
        since.retain(|title, from| {
            let there = titles.contains(title);
            assert!(
                there || quarters - *from >= 9,
                "{title} flashed for {} quarters",
                quarters - *from
            );
            there
        });
        for title in titles {
            since.entry(title.clone()).or_insert(quarters);
            *shown.entry(title).or_default() += 1;
        }
        quarters += 1;
        assert!(quarters < 4 * 60, "they leave in the end: {shown:?}");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(250));
        cx.run_until_parked();
    }
    for n in 0..9 {
        let title = format!("Lost {n}");
        let stayed = shown.get(&title).copied().unwrap_or(0);
        assert!(stayed >= 4 * 9 - 1, "{title} was seen in full: {shown:?}");
    }
    cx.update(|window, app| view.update(app, |view, cx| view.toggle_palette(window, cx)));
    redraw(cx);
    let sent_after_deny = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert_eq!(
        sent_after_deny, sent_after_exec,
        "rejected command must not write any bytes"
    );

    // 5. Disabling MCP while an approval is pending cancels it immediately without blocking UI (R1).
    let rx_cancel = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":155,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": "echo cancelled-by-disable"
            }}
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.banner");
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_mcp_enabled(false, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        0,
        "disabling MCP clears pending approvals immediately"
    );
    let cancel_outcome = pump_until_mcp_reply(cx, &rx_cancel);
    if let Ok(reply) = cancel_outcome {
        let cancel_json: serde_json::Value = serde_json::from_str(&reply.body).expect("json");
        assert_eq!(cancel_json["result"]["isError"].as_bool(), Some(true));
    }

    // 6. Approval timeout: returns structured approval_timed_out and prunes banner cleanly.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.mcp_set_approval_timeout_for_test(std::time::Duration::from_millis(120));
            view.set_mcp_enabled(true, cx);
        });
    });
    cx.run_until_parked();
    let short_port = cx.update(|_window, app| view.read(app).mcp_bound_port_for_test().expect("p"));
    let short_sid = mcp_initialize_session(cx, short_port, &token);
    let rx_timeout = spawn_mcp_post(
        short_port,
        Some(token.clone()),
        None,
        Some(short_sid),
        serde_json::json!({
            "jsonrpc":"2.0","id":16,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": "echo timed-out"
            }}
        })
        .to_string(),
    );
    let timeout_reply = pump_until_mcp_reply(cx, &rx_timeout).expect("timed out reply");
    let timeout_json: serde_json::Value = serde_json::from_str(&timeout_reply.body).expect("json");
    assert_eq!(timeout_json["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        timeout_json["result"]["structuredContent"]["error"]["code"].as_str(),
        Some("approval_timed_out")
    );
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        0,
        "timed-out approval banner is pruned cleanly"
    );
    let sent_after_timeout = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert_eq!(sent_after_timeout, sent_after_exec);
}

#[gpui::test]
fn mcp_approval_toctou_expired_front_never_approves_unseen_queued_command(cx: &mut TestAppContext) {
    let (view, cx) = remote_view_with_host(cx, |host| host.set_allow_mcp(true));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session_id = live_remote(cx, &view);

    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_mcp_enabled(true, cx));
    });
    cx.run_until_parked();
    let (port, token) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().expect("port"),
            v.mcp_token_for_test().expect("token"),
        )
    });

    let sid_a = mcp_initialize_session(cx, port, &token);
    let sid_b = mcp_initialize_session(cx, port, &token);
    let sid_c = mcp_initialize_session(cx, port, &token);

    // 1. Queue request A (benign draft) and wait for its banner to render with id_a bound.
    let rx_a = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid_a.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":301,"method":"tools/call",
            "params":{"name":"insert_terminal_text","arguments":{
                "session_id": session_id.to_string(),
                "text": "echo benign"
            }}
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    let id_a = cx
        .update(|_window, app| view.read(app).mcp_front_approval_id_for_test())
        .expect("id_a at front");

    // 2. Queue unseen request B (destructive command) behind A while A is still displayed.
    let rx_b = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid_b.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":302,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": "rm -rf /tmp/must-never-auto-approve"
            }}
        })
        .to_string(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test() == 2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        2
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_front_approval_id_for_test()),
        Some(id_a),
        "A is still the only prompt displayed to the user"
    );

    // 3. Cancel session A right before the user clicks Approve on A's rendered banner,
    //    without triggering a repaint first (reproducing the exact TOCTOU window).
    assert_eq!(
        mcp_http_delete_blocking(port, &token, &sid_a).expect("delete sid_a"),
        200
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if cx.update(|_window, app| view.read(app).mcp_front_approval_is_cancelled_for_test()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        cx.update(|_window, app| view.read(app).mcp_front_approval_is_cancelled_for_test()),
        "front request A must be cancelled before the stale click lands"
    );
    let _ = pump_until_mcp_reply(cx, &rx_a);

    // Clicking the already-rendered Approve button (bound to id_a) must NEVER approve B.
    click(cx, "mcp.approval.approve");
    cx.run_until_parked();

    let sent_after_stale_click = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert!(
        sent_after_stale_click.is_empty(),
        "stale click on expired A must NOT execute unseen queued command B: {sent_after_stale_click:?}"
    );
    let id_b = cx
        .update(|_window, app| view.read(app).mcp_front_approval_id_for_test())
        .expect("B remains pending and is now shown for review");
    assert_ne!(id_b, id_a);
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        1
    );
    assert!(
        cx.update(|_window, app| view.read(app).toast_titles())
            .iter()
            .any(|t| t
                == crate::app::copy::mcp_for(crate::app::copy::Locale::English)
                    .toast_approval_expired),
        "stale click surfaces expired-approval toast"
    );

    // 4. Also verify non-ID `mcp_approve_current_for_test` pops front BEFORE pruning:
    //    queue C behind B, cancel B via DELETE, then call mcp_approve_current_for_test.
    let rx_c = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(sid_c.clone()),
        serde_json::json!({
            "jsonrpc":"2.0","id":303,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session_id.to_string(),
                "command": "echo c-must-stay-pending"
            }}
        })
        .to_string(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test() == 2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        mcp_http_delete_blocking(port, &token, &sid_b).expect("delete sid_b"),
        200
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if cx.update(|_window, app| view.read(app).mcp_front_approval_is_cancelled_for_test()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_approve_current_for_test(cx));
    });
    cx.run_until_parked();
    let _ = pump_until_mcp_reply(cx, &rx_b);

    let sent_after_current_call = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session_id)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    });
    assert!(
        sent_after_current_call.is_empty(),
        "mcp_approve_current must never shift onto unseen queued request C"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        1,
        "C must still be waiting for explicit user review"
    );

    // Stale deny targeting already-expired id_a must also leave live C untouched.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_deny_request(id_a, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        1,
        "stale deny for id_a must never reject unseen request C"
    );

    // Explicitly reject C now that C is rendered in the banner.
    wait_for_mcp_approval(cx, &view, "mcp.approval.deny");
    click(cx, "mcp.approval.deny");
    let c_reply = pump_until_mcp_reply(cx, &rx_c).expect("C rejected");
    let c_json: serde_json::Value = serde_json::from_str(&c_reply.body).expect("json");
    assert_eq!(
        c_json["result"]["structuredContent"]["error"]["code"].as_str(),
        Some("approval_denied")
    );
}

/// Reject from the keyboard, like Approve, answers only the request the keyboard
/// arrived at: one that took the front under it is shown first (R5).
#[gpui::test]
fn a_keyboard_reject_never_answers_a_request_that_took_the_front_under_it(cx: &mut TestAppContext) {
    use crate::app::mcp::McpStop;
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session_id = live_remote(cx, &view);
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            view.update(app, |view, cx| view.mcp_focused_stop_for_test(window, cx))
        })
    };
    let exec = |command: &str| shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
        session_id: session_id.to_string(),
        session_label: "web".to_owned(),
        command: command.to_owned(),
    };
    let (first, first_call) = mcp_injected_approval(exec("echo first"), 120);
    let (second, mut second_call) = mcp_injected_approval(exec("echo second"), 120);
    let second_id = second.request_id();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.mcp_push_approval_for_test(first, cx);
            view.mcp_push_approval_for_test(second, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("f6");
    assert_eq!(focused(cx), Some(McpStop::ApprovalDeny));

    drop(first_call);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_front_approval_id_for_test()),
        Some(second_id)
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        mcp_injected_decision(&mut second_call).is_none(),
        "the press meant for the first request does not reject the second"
    );
    assert_eq!(focused(cx), Some(McpStop::ApprovalDeny));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(matches!(
        mcp_injected_decision(&mut second_call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
}
