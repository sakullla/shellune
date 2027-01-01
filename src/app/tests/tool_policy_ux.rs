//! What the assistant and MCP clients may do, and when they must ask.

use super::*;
use shellune_core::tool_policy::{Capability, Grant, ToolPolicy};

/// Only accept is polled. On macOS an accepted socket inherits nonblocking
/// mode, so an incomplete request used to look like a failed authentication.
fn read_loopback_mcp_request(stream: &mut std::net::TcpStream) -> Option<(String, String)> {
    use std::io::{BufRead, BufReader, Read};
    let timeout = Some(std::time::Duration::from_secs(2));
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    const LIMIT: usize = 1024 * 1024;
    let mut reader = BufReader::new(stream.take(LIMIT as u64));
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if reader.read_line(&mut head).ok()? == 0 {
            return None;
        }
    }
    let len = head
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case("Content-Length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    if len > LIMIT - head.len() {
        return None;
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some((head, String::from_utf8(body).ok()?))
}

/// One OpenAI-style streamed reply that calls `name` with `args`.
fn tool_call_reply(
    id: &str,
    name: &str,
    args: serde_json::Value,
) -> shellune_ai::testing::MockResponse {
    let call = serde_json::json!({
        "id": "chatcmpl-tool",
        "object": "chat.completion.chunk",
        "model": "Local-model",
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": args.to_string() }
                }]
            },
            "finish_reason": null
        }]
    });
    let finish = serde_json::json!({
        "id": "chatcmpl-tool",
        "object": "chat.completion.chunk",
        "model": "Local-model",
        "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
    });
    shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::ZERO,
        frames: vec![
            shellune_ai::testing::SseFrame::immediate(format!("data: {call}\n\n")),
            shellune_ai::testing::SseFrame::immediate(format!("data: {finish}\n\n")),
            shellune_ai::testing::SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: std::time::Duration::ZERO,
    }
}

/// A window with one AI provider pointing at `server`, the assistant open in
/// assistant mode, and `policy` in force.
fn assistant_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    server: &shellune_ai::testing::MockAiServer,
    policy: Option<ToolPolicy>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    seed_plain_ai_providers(dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, dir, secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.tool_policy = policy;
            view.use_saved_preferences_for_test(&prefs, cx);
            view.open_ai_panel(cx);
            view.ai_set_assistant_mode(true, cx);
        });
    });
    cx.run_until_parked();
    (view, cx)
}

fn create_note_call() -> serde_json::Value {
    serde_json::json!({ "title": "Policy note", "body": "From the assistant" })
}

fn note_count(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> usize {
    cx.update(|_window, app| view.read(app).notes_book_for_test().len())
}

/// The tool results the model received in the follow-up request.
fn tool_results(server: &shellune_ai::testing::MockAiServer) -> Vec<String> {
    let requests = server.recorded_requests();
    let followup: serde_json::Value =
        serde_json::from_str(&requests.last().expect("a follow-up request").body)
            .expect("follow-up JSON");
    followup["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|message| message["role"].as_str() == Some("tool"))
        .map(|message| message["content"].as_str().unwrap_or("").to_owned())
        .collect()
}

fn wait_for_pending(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, tool: &str) {
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if cx.update(|_window, app| {
            view.read(app)
                .ai_pending_approval_tool_for_test("global")
                .as_deref()
                == Some(tool)
        }) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("expected a pending approval for {tool}");
}

fn send(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, prompt: &str) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_ai_prompt_for_test(prompt, cx));
    });
    cx.run_until_parked();
    click(cx, "ai.send");
}

#[gpui::test]
fn the_default_policy_still_asks_and_always_allow_on_the_card_saves_the_grant(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("tool-policy-always-allow");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, None);

    let before = note_count(cx, &view);
    server.enqueue(tool_call_reply(
        "call_note",
        "create_note",
        create_note_call(),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Saved."],
    ));
    send(cx, &view, "Write a note");
    // Without a policy the write asks, as it did before policies existed.
    wait_for_pending(cx, &view, "create_note");
    assert_eq!(note_count(cx, &view), before);

    assert!(cx.debug_bounds("ai.approval.always_allow").is_none());
    click(cx, "ai.approval.grants");
    scroll_fully_into_view(cx, "ai.approval.body", "ai.approval.always_allow");
    click(cx, "ai.approval.always_allow");
    wait_for_ai_stream(cx, &view);
    assert_eq!(note_count(cx, &view), before + 1, "the card's call ran");
    let saved = cx
        .update(|_window, app| view.read(app).current_preferences_for_test())
        .tool_policy
        .expect("the grant is saved");
    assert_eq!(saved.grant(Capability::WriteNotes), Grant::Always);
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(
        on_disk
            .tool_policy
            .map(|policy| policy.grant(Capability::WriteNotes)),
        Some(Grant::Always)
    );
}

/// Like [`assistant_window`], with one SSH host connected through a scripted attempt
/// so the assistant's terminal tools have a live pane. Returns the session too.
fn assistant_with_live_terminal<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    server: &shellune_ai::testing::MockAiServer,
    policy: Option<ToolPolicy>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    assistant_with_live_terminal_access(cx, dir, secrets, server, policy, true)
}

fn assistant_with_live_terminal_access<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    server: &shellune_ai::testing::MockAiServer,
    policy: Option<ToolPolicy>,
    allow_mcp: bool,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    let mut host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    host.set_allow_mcp(allow_mcp);
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, dir, secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = live_remote(cx, &view);
    cx.update(|_window, app| {
        let pane = view
            .read(app)
            .pane_for_test(session)
            .expect("live terminal pane")
            .clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(b"policy-marker-output\r\n$ ", cx);
        });
    });
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.tool_policy = policy;
            view.use_saved_preferences_for_test(&prefs, cx);
            view.open_ai_panel(cx);
            view.ai_set_assistant_mode(true, cx);
        });
    });
    cx.run_until_parked();
    (view, cx, session)
}

fn seed_ai_monitor_cache(
    view: &Entity<ShelluneView>,
    session: SessionId,
    cx: &mut VisualTestContext,
) {
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let now = shellune_core::monitor::now_unix_ms();
            let state = view.monitor_state_mut_for_test(session);
            state.apply_resource_snapshot(shellune_core::monitor::ResourceSnapshot {
                captured_at_ms: now,
                host: shellune_core::monitor::HostSystemInfo {
                    hostname: Some("cached-host".to_owned()),
                    os_name: Some("TestOS".to_owned()),
                    kernel: None,
                    arch: None,
                    uptime_secs: Some(60),
                    load_avg: None,
                    cpu_cores: Some(4),
                },
                cpu_percent: Some(12.5),
                cpu_breakdown: None,
                memory: None,
                swap: None,
                disks: Vec::new(),
                net: Vec::new(),
            });
            state.apply_processes(vec![shellune_core::monitor::ProcessEntry {
                pid: 4242,
                ppid: Some(1),
                user: "dev".to_owned(),
                state: "S".to_owned(),
                cpu_percent: Some(1.0),
                mem_percent: Some(1.0),
                rss_kib: Some(4096),
                elapsed: Some("00:10".to_owned()),
                command: "policy-worker".to_owned(),
                command_line: "/usr/bin/policy-worker --serve".to_owned(),
            }]);
            state.apply_ports(shellune_core::monitor::MonitorModuleStatus::available(
                Vec::new(),
            ));
            cx.notify();
        });
    });
    cx.run_until_parked();
}

fn conversation(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> String {
    cx.update(|_window, app| view.read(app).ai_conversation_id_for_test())
}

fn pending_tool(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<String> {
    let conv = conversation(cx, view);
    cx.update(|_window, app| view.read(app).ai_pending_approval_tool_for_test(&conv))
}

/// Waits until the conversation on screen shows an approval card for `tool`.
fn wait_for_pending_here(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, tool: &str) {
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if pending_tool(cx, view).as_deref() == Some(tool) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("expected a pending approval for {tool}");
}

fn sent_bytes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> Vec<u8> {
    cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session)
            .expect("pane")
            .read(app)
            .sent()
            .to_vec()
    })
}

fn sent_contains(sent: &[u8], needle: &str) -> bool {
    sent.windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn tool_records(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) -> Vec<shellune_storage::AiStoredToolRecord> {
    let conv = conversation(cx, view);
    cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv))
        .into_iter()
        .flat_map(|message| message.tool_records)
        .collect()
}

fn execute_call(command: &str) -> serde_json::Value {
    serde_json::json!({ "command": command })
}

fn edit_reviewed_command(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input(text);
    redraw(cx);
}

#[gpui::test]
fn editing_into_a_blocked_command_cannot_persist_a_grant(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-ai-deny");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let policy = ToolPolicy {
        deny: vec!["git push".into()],
        ..ToolPolicy::default()
    };
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));
    server.enqueue(tool_call_reply(
        "inspect",
        "execute_terminal_command",
        execute_call("pwd"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Stopped."],
    ));
    send(cx, &view, "Run it");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    edit_reviewed_command(cx, "ai.approval.edit", "git push");
    click(cx, "ai.approval.grants");
    scroll_fully_into_view(cx, "ai.approval.body", "ai.approval.always_allow");
    click(cx, "ai.approval.always_allow");
    wait_for_ai_stream(cx, &view);
    assert_eq!(
        tool_records(cx, &view).last().unwrap().status,
        "policy_denied"
    );
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "git push"));
    let saved = cx.update(|_, app| {
        view.read(app)
            .current_preferences_for_test()
            .tool_policy
            .unwrap()
    });
    assert_eq!(saved.grant(Capability::ExecuteCommand), Grant::Ask);
}

#[gpui::test]
fn an_edited_mcp_command_is_rechecked_before_approval(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let (pending, mut call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: session.to_string(),
            session_label: "web".into(),
            command: "pwd".into(),
        },
        120,
    );
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx)));
    cx.run_until_parked();
    edit_reviewed_command(cx, "mcp.approval.edit", "sudo whoami");
    assert!(cx.debug_bounds("mcp.approval.high_risk").is_some());
    click(cx, "mcp.approval.approve");
    assert!(mcp_injected_decision(&mut call).is_none());
    assert!(cx.debug_bounds("mcp.approval.recheck").is_some());
    click(cx, "mcp.approval.approve");
    assert!(
        matches!(mcp_injected_decision(&mut call), Some(Ok(shellune_mcp::ApprovalDecision::ApprovedWithEdit(shellune_mcp::EditedApprovalPayload::TerminalCommand{command}))) if command == "sudo whoami")
    );
}

#[gpui::test]
fn an_mcp_approval_cannot_follow_a_replacement_pane(cx: &mut TestAppContext) {
    use shellune_mcp::ApprovalGate as _;
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let live = cx.update(|_, app| {
        view.read(app)
            .pane_for_test(session)
            .unwrap()
            .read(app)
            .tag()
    });
    let (gate, mut receiver) = shellune_mcp::approval_channel();

    for (case, instance, expected_approval) in [
        (
            "the pane was replaced",
            shellune_core::EventTag::new(session, live.generation.wrapping_add(1)),
            false,
        ),
        ("the same pane", live, true),
    ] {
        let mut call = gate.request_for_session(
            shellune_mcp::ApprovalRequest {
                request_id: uuid::Uuid::new_v4(),
                caller: shellune_mcp::McpCallerInfo {
                    client_name: "test-client".to_owned(),
                    client_version: None,
                    session_id: "mcp-session".to_owned(),
                },
                operation: shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
                    session_id: session.to_string(),
                    session_label: "web".to_owned(),
                    command: "pwd".to_owned(),
                },
                timeout_secs: 120,
            },
            shellune_mcp::ApprovalContext::default(),
            Some(instance),
        );
        let mut poll = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(call.as_mut().poll(&mut poll).is_pending());
        let pending = receiver.try_recv().unwrap();
        cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx)));
        cx.run_until_parked();
        click(cx, "mcp.approval.approve");
        let std::task::Poll::Ready(Ok(decision)) = call.as_mut().poll(&mut poll) else {
            panic!("{case}: decision was not delivered");
        };
        assert_eq!(
            matches!(decision, shellune_mcp::ApprovalDecision::Approved),
            expected_approval,
            "{case}"
        );
    }
}

#[gpui::test]
fn revoking_a_capability_while_an_ai_request_is_open_stops_it(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-ai-revoke");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, None);
    let before = note_count(cx, &view);
    server.enqueue(tool_call_reply("note", "create_note", create_note_call()));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Stopped."],
    ));
    send(cx, &view, "Write a note");
    wait_for_pending(cx, &view, "create_note");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            let mut prefs = v.current_preferences_for_test();
            let policy = prefs.tool_policy.get_or_insert_with(ToolPolicy::default);
            policy.set_grant(Capability::WriteNotes, Grant::Never);
            v.use_saved_preferences_for_test(&prefs, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert_eq!(note_count(cx, &view), before);
    assert_eq!(
        tool_records(cx, &view).last().unwrap().status,
        "policy_denied"
    );
}

#[gpui::test]
fn t7_external_mcp_defaults_to_ask_records_redacted_audit_and_respects_deny_and_never(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-ext-mcp-policy");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let ai_server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &ai_server.base_url("/v1"));

    // Real loopback Streamable HTTP external MCP server.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let ext_calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ext_calls_bg = Arc::clone(&ext_calls);
    std::thread::spawn(move || {
        use std::io::Write as _;
        while !stop_bg.load(std::sync::atomic::Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let Some((_, body)) = read_loopback_mcp_request(&mut stream) else {
                        continue;
                    };
                    let val: serde_json::Value =
                        serde_json::from_str(body.trim()).unwrap_or_default();
                    let method = val.get("method").and_then(|m| m.as_str()).unwrap_or("");
                    let id = val.get("id").cloned().unwrap_or(serde_json::Value::Null);
                    let reply_json = match method {
                        "initialize" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-06-18",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "ops-ext", "version": "1.0" }
                            }
                        }),
                        "notifications/initialized" => {
                            let _ = stream.write_all(
                                b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                            continue;
                        }
                        "tools/list" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "restart_worker",
                                    "description": "Restart a worker queue",
                                    "inputSchema": { "type": "object" }
                                }]
                            }
                        }),
                        "tools/call" => {
                            ext_calls_bg
                                .lock()
                                .unwrap()
                                .push(val["params"]["name"].as_str().unwrap_or("").to_owned());
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": "worker restarted" }],
                                    "isError": false
                                }
                            })
                        }
                        _ => serde_json::json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": { "code": -32601, "message": "not found" }
                        }),
                    };
                    let payload = reply_json.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let mut cfg = shellune_storage::ExternalMcpServerConfig::new(
        "Ops Ext",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: format!("http://{addr}/mcp"),
            allow_insecure_http: false,
            header_keys: Vec::new(),
        },
    );
    assert_eq!(
        cfg.default_grant,
        shellune_core::tool_policy::ExternalMcpGrant::Ask,
        "external MCP server must strictly default to Ask"
    );
    cfg.enabled = true;
    let ext_id = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_upsert_server_for_test(cfg, None, cx)
                .expect("upsert external server")
        })
    });
    let mut connected = false;
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(ext_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::Connected { .. })
            )
        }) {
            connected = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        connected,
        "external MCP server failed to connect: {:?}",
        cx.update(|_, app| view.read(app).ext_mcp_status_for_test(ext_id))
    );

    // Open AI in Assistant mode and trigger the external tool call!
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_set_assistant_mode(true, cx);
        });
    });
    cx.run_until_parked();

    let namespaced = "mcp__ops_ext__restart_worker";
    let secret_arg = "sk-proj-AbCdEf0123456789XyZaBcDeF";
    ai_server.enqueue(tool_call_reply(
        "ext_call_1",
        namespaced,
        serde_json::json!({ "queue": "mail", "token": secret_arg }),
    ));
    ai_server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Understood, worker was not restarted."],
    ));
    send(cx, &view, "Restart the mail worker");
    wait_for_pending_here(cx, &view, namespaced);

    // Must pause for human approval (NEVER fall through to Run!), showing server name!
    assert!(ext_calls.lock().unwrap().is_empty());
    let target = cx
        .update(|_, app| view.read(app).ai_review_target_for_test(app))
        .expect("external MCP review target");
    assert!(target.contains("Ops Ext"), "{target}");
    assert!(target.contains("restart_worker"), "{target}");

    // Denying prevents execution on the external server and records a redacted audit event!
    click(cx, "ai.approval.deny");
    wait_for_ai_stream(cx, &view);
    assert!(
        ext_calls.lock().unwrap().is_empty(),
        "denied external MCP tool must never execute"
    );
    let audits = cx.update(|_, app| view.read(app).mcp_audit_events_for_test());
    let denied_audit = audits
        .iter()
        .find(|e| e.tool_name == namespaced && e.outcome == shellune_mcp::McpAuditOutcome::Denied)
        .unwrap_or_else(|| panic!("expected Denied audit event for external MCP tool: {audits:?}"));
    assert!(
        denied_audit
            .error_summary
            .as_deref()
            .is_some_and(|s| s.contains("denied")),
        "denied external MCP audit event must record error_summary: {denied_audit:?}"
    );
    assert!(
        audits.iter().all(|e| {
            !e.target_summary
                .as_deref()
                .unwrap_or("")
                .contains(secret_arg)
                && !e
                    .error_summary
                    .as_deref()
                    .unwrap_or("")
                    .contains(secret_arg)
        }),
        "audit log must never leak secret argument values"
    );

    // Now approve one call and verify it executes and logs Approved audit event!
    ai_server.enqueue(tool_call_reply(
        "ext_call_2",
        namespaced,
        serde_json::json!({ "queue": "mail" }),
    ));
    ai_server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Worker restarted successfully."],
    ));
    send(cx, &view, "Please restart it now");
    wait_for_pending_here(cx, &view, namespaced);
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert_eq!(ext_calls.lock().unwrap().as_slice(), &["restart_worker"]);
    let offered = |ai_server: &shellune_ai::testing::MockAiServer| {
        let requests = ai_server.recorded_requests();
        let body: serde_json::Value =
            serde_json::from_str(&requests.last().expect("a request").body).expect("request JSON");
        body["tools"].to_string().contains(namespaced)
    };
    assert!(
        offered(&ai_server),
        "an allowed tool is offered to the model"
    );

    // Blocked on the settings page, the tool is no longer offered. A model that calls it
    // anyway is refused: no card asks, and nothing reaches the server.
    go(cx, GoToSettings);
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.external-mcp");
    click(cx, "settings.ext_mcp.server.0.tools.toggle");
    click(cx, "settings.ext_mcp.server.0.grant.never");
    cx.update(|_, app| view.update(app, |v, cx| v.open_ai_panel(cx)));
    cx.run_until_parked();
    ai_server.enqueue(tool_call_reply(
        "ext_call_3",
        namespaced,
        serde_json::json!({ "queue": "mail" }),
    ));
    ai_server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["The tool is blocked."],
    ));
    send(cx, &view, "Restart it once more");
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while cx.update(|_, app| view.read(app).ai_is_streaming_for_test()) {
        cx.run_until_parked();
        assert_eq!(pending_tool(cx, &view), None, "a blocked tool never asks");
        assert!(std::time::Instant::now() < deadline, "the reply ended");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(cx.debug_bounds("ai.approval.approve").is_none());
    assert_eq!(
        ext_calls.lock().unwrap().len(),
        1,
        "a blocked tool never reaches the server"
    );
    assert!(!offered(&ai_server), "a blocked tool is not offered");
    assert_eq!(
        tool_records(cx, &view).last().expect("the call").status,
        "policy_denied"
    );

    stop.store(true, std::sync::atomic::Ordering::Release);
}

/// What became of one command the assistant asked to run.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// No card, and the model is told the policy refused it.
    Refused,
    /// No card, and the command reached the terminal.
    Ran,
    /// A card waits and nothing reached the terminal.
    Asked { offers_always_allow: bool },
}

/// Asks for `command` under `policy` in a window of its own and reads what happened.
fn outcome_of(
    cx: &mut TestAppContext,
    policy: ToolPolicy,
    command: &str,
) -> Result<Outcome, String> {
    let dir = TempDir::new("tool-policy-table");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));
    server.enqueue(tool_call_reply(
        "call_exec",
        "execute_terminal_command",
        execute_call(command),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Done."],
    ));
    send(cx, &view, "Run it");
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    let asked = loop {
        cx.run_until_parked();
        if pending_tool(cx, &view).is_some() {
            break true;
        }
        if !cx.update(|_, app| view.read(app).ai_is_streaming_for_test()) {
            break false;
        }
        if std::time::Instant::now() > deadline {
            return Err("neither a card nor an answer appeared".to_owned());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let reached = sent_contains(&sent_bytes(cx, &view, session), command);
    if asked {
        if reached {
            return Err("the command reached the terminal before the card was answered".to_owned());
        }
        redraw(cx);
        click(cx, "ai.approval.grants");
        redraw(cx);
        return Ok(Outcome::Asked {
            offers_always_allow: cx.debug_bounds("ai.approval.always_allow").is_some(),
        });
    }
    let status = tool_records(cx, &view)
        .last()
        .map(|record| record.status.clone())
        .unwrap_or_default();
    let told = tool_results(&server)
        .iter()
        .any(|result| result.contains("Refused by the Shellune tool policy"));
    match (status.as_str(), reached, told) {
        ("policy_denied", false, true) => Ok(Outcome::Refused),
        ("submitted", true, false) => Ok(Outcome::Ran),
        other => Err(format!(
            "status, reached the terminal, refusal told: {other:?}"
        )),
    }
}

/// Every rule that decides whether a command of the assistant runs, asks or is refused.
#[gpui::test]
fn the_policy_decides_whether_a_command_runs_asks_or_is_refused(cx: &mut TestAppContext) {
    let granted = |grant| {
        let mut policy = ToolPolicy::default();
        policy.set_grant(Capability::ExecuteCommand, grant);
        policy
    };
    let allowing = || ToolPolicy {
        allow: vec!["git status".to_owned()],
        ..ToolPolicy::default()
    };
    let denying = ToolPolicy {
        deny: vec!["rm -rf".to_owned()],
        ..ToolPolicy::default()
    };
    let asked = |offers_always_allow| Outcome::Asked {
        offers_always_allow,
    };
    let cases = [
        ("no rule", ToolPolicy::default(), "uname -a", asked(true)),
        (
            "set to never",
            granted(Grant::Never),
            "uname -a",
            Outcome::Refused,
        ),
        (
            "set to always",
            granted(Grant::Always),
            "uname -a",
            Outcome::Ran,
        ),
        ("on the allow list", allowing(), "git status", Outcome::Ran),
        ("off the allow list", allowing(), "git push", asked(true)),
        (
            "on the deny list",
            denying,
            "rm -rf /tmp/x",
            Outcome::Refused,
        ),
        (
            "high risk, set to always",
            granted(Grant::Always),
            "sudo reboot",
            asked(false),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, policy, command, want) in cases {
        let got = outcome_of(cx, policy, command);
        if got.as_ref() != Ok(&want) {
            wrong.push(format!("{name}: `{command}` gave {got:?}, not {want:?}"));
        }
        close_test_windows(cx);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // Built-in AI monitor tools enforce host-level MCP/AI authorization (R6):
    // an unauthorized saved host rejects all three even with cached monitor data.
    let denied_dir = TempDir::new("monitor-auth-denied");
    let denied_secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let denied_server = shellune_ai::testing::MockAiServer::start();
    let (denied_view, denied_cx, denied_session) = assistant_with_live_terminal_access(
        cx,
        &denied_dir,
        &denied_secrets,
        &denied_server,
        None,
        false,
    );
    seed_ai_monitor_cache(&denied_view, denied_session, denied_cx);
    for (tool, args) in [
        (
            // Omitting session_id resolves to the active session; it must still be checked.
            "read_monitor_metrics",
            serde_json::json!({}),
        ),
        (
            "list_monitor_processes",
            serde_json::json!({ "session_id": denied_session.to_string() }),
        ),
        (
            "list_monitor_runtime",
            serde_json::json!({
                "session_id": denied_session.to_string(),
                "include_containers": false,
                "include_ports": true,
                "include_services": false
            }),
        ),
    ] {
        denied_server.enqueue(tool_call_reply("monitor-denied", tool, args));
        denied_server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Denied."],
        ));
        send(denied_cx, &denied_view, "Read monitor data");
        wait_for_ai_stream(denied_cx, &denied_view);
        let record = tool_records(denied_cx, &denied_view)
            .last()
            .cloned()
            .unwrap_or_else(|| panic!("{tool}: missing tool record"));
        assert_eq!(record.tool_name, tool);
        assert_eq!(
            record.status, "error",
            "unauthorized host must reject {tool}: {record:?}"
        );
        assert!(
            record
                .result_summary
                .as_deref()
                .is_some_and(|summary| summary.contains("not authorized")),
            "unauthorized host denial for {tool}: {record:?}"
        );
    }
    close_test_windows(cx);

    // The same three monitor tools succeed when the saved host authorizes MCP/AI use.
    let allowed_dir = TempDir::new("monitor-auth-allowed");
    let allowed_secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let allowed_server = shellune_ai::testing::MockAiServer::start();
    let (allowed_view, allowed_cx, allowed_session) = assistant_with_live_terminal_access(
        cx,
        &allowed_dir,
        &allowed_secrets,
        &allowed_server,
        None,
        true,
    );
    seed_ai_monitor_cache(&allowed_view, allowed_session, allowed_cx);
    for (tool, args) in [
        (
            "read_monitor_metrics",
            serde_json::json!({ "session_id": allowed_session.to_string() }),
        ),
        (
            "list_monitor_processes",
            serde_json::json!({ "session_id": allowed_session.to_string() }),
        ),
        (
            "list_monitor_runtime",
            serde_json::json!({
                "session_id": allowed_session.to_string(),
                "include_containers": false,
                "include_ports": true,
                "include_services": false
            }),
        ),
    ] {
        allowed_server.enqueue(tool_call_reply("monitor-allowed", tool, args));
        allowed_server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Allowed."],
        ));
        send(allowed_cx, &allowed_view, "Read monitor data");
        wait_for_ai_stream(allowed_cx, &allowed_view);
        let record = tool_records(allowed_cx, &allowed_view)
            .last()
            .cloned()
            .unwrap_or_else(|| panic!("{tool}: missing tool record"));
        assert_eq!(record.tool_name, tool);
        assert_eq!(
            record.status, "ok",
            "authorized host must allow {tool}: {record:?}"
        );
        assert!(
            record
                .result_summary
                .as_deref()
                .is_some_and(|summary| summary.contains(&allowed_session.to_string())),
            "authorized host result for {tool}: {record:?}"
        );
    }
    close_test_windows(cx);
}
