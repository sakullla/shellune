//! AI action permissions (T7, R4): the tool policy as the built-in assistant applies
//! it, the "always allow" shortcut of the approval card, and the settings page.

use super::*;
use shellune_core::tool_policy::{Capability, Grant, ToolPolicy};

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
fn a_capability_set_to_never_refuses_the_call_and_tells_the_model_why(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-never");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::WriteNotes, Grant::Never);
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, Some(policy));

    let before = note_count(cx, &view);
    server.enqueue(tool_call_reply(
        "call_note",
        "create_note",
        create_note_call(),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Understood."],
    ));
    send(cx, &view, "Write a note");
    wait_for_ai_stream(cx, &view);

    assert_eq!(
        note_count(cx, &view),
        before,
        "a refused call writes nothing"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_pending_approval_tool_for_test("global")),
        None,
        "a refused call never shows an approval card"
    );
    let results = tool_results(&server);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].contains("Refused by the Shellune tool policy"),
        "the model is told the policy refused the call: {}",
        results[0]
    );
    let history = cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"));
    let record = history
        .iter()
        .flat_map(|message| message.tool_records.iter())
        .next()
        .expect("the refused call is in the transcript");
    assert_eq!(record.status, "policy_denied");
}

#[gpui::test]
fn reading_the_terminal_set_to_never_refuses_reads_before_any_session_is_looked_up(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("tool-policy-read-never");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::ReadTerminal, Grant::Never);
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, Some(policy));

    server.enqueue(tool_call_reply(
        "call_read",
        "read_terminal_output",
        serde_json::json!({}),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Okay."],
    ));
    send(cx, &view, "What is on my terminal?");
    wait_for_ai_stream(cx, &view);

    let results = tool_results(&server);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].contains("Refused by the Shellune tool policy"),
        "{}",
        results[0]
    );
}

#[gpui::test]
fn a_capability_set_to_always_runs_without_a_card(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-always");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::WriteNotes, Grant::Always);
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, Some(policy));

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
    wait_for_ai_stream(cx, &view);

    assert_eq!(note_count(cx, &view), before + 1, "the call ran");
    let history = cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"));
    let record = history
        .iter()
        .flat_map(|message| message.tool_records.iter())
        .next()
        .expect("the call is in the transcript");
    assert_eq!(record.status, "ok");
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

#[gpui::test]
async fn the_permissions_page_sets_grants_edits_the_lists_and_resets(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-page");
    let (view, cx) = settings_view(cx, &dir);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "settings.category.workspace");

    // Never for executing commands (the first segment).
    scroll_fully_into_view(
        cx,
        "settings.scroll",
        "settings.tool_policy.execute_command",
    );
    click(cx, "settings.tool_policy.execute_command.0");
    let saved = || {
        shellune_storage::PreferencesStore::at(dir.path())
            .load()
            .tool_policy
    };
    assert_eq!(
        saved().map(|policy| policy.grant(Capability::ExecuteCommand)),
        Some(Grant::Never)
    );

    // Ask for reading the terminal explains what MCP clients get.
    assert!(
        cx.debug_bounds("settings.tool_policy.read_ask_note")
            .is_none()
    );
    scroll_fully_into_view(cx, "settings.scroll", "settings.tool_policy.read_terminal");
    click(cx, "settings.tool_policy.read_terminal.1");
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.tool_policy.read_ask_note")
            .is_some()
    );
    assert_eq!(
        saved().map(|policy| policy.grant(Capability::ReadTerminal)),
        Some(Grant::Ask)
    );

    // An allow-list entry is added from its field, normalized.
    scroll_fully_into_view(cx, "settings.scroll", "settings.tool_policy.allow.input");
    click(cx, "settings.tool_policy.allow.input");
    cx.simulate_input("git   status");
    click(cx, "settings.tool_policy.allow.add");
    assert_eq!(
        saved().map(|policy| policy.allow),
        Some(vec!["git status".to_owned()])
    );
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.tool_policy.allow.entry.0")
            .is_some()
    );

    // Removing it, then resetting, leaves no policy in the file.
    click(cx, "settings.tool_policy.allow.remove.0");
    assert_eq!(saved().map(|policy| policy.allow), Some(Vec::new()));
    scroll_fully_into_view(cx, "settings.scroll", "settings.tool_policy.reset");
    click(cx, "settings.tool_policy.reset");
    assert_eq!(saved(), None, "the default policy is stored as nothing");
}

#[gpui::test]
async fn the_permissions_page_fits_the_minimum_window_in_both_languages(cx: &mut TestAppContext) {
    for locale in [Locale::English, Locale::Chinese] {
        // A fresh window per language, so each starts at the top of the page.
        let dir = TempDir::new("tool-policy-fit");
        let (view, cx) = settings_view(cx, &dir);
        cx.simulate_resize(narrow_window());
        cx.run_until_parked();
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                cx.notify();
            });
        });
        click(cx, "settings.category.workspace");
        redraw(cx);
        let window = cx.update(|window, _app| window.viewport_size());
        for selector in [
            "settings.tool_policy.read_terminal",
            "settings.tool_policy.connect_host",
            "settings.tool_policy.allow.input",
            "settings.tool_policy.deny.add",
        ] {
            scroll_fully_into_view(cx, "settings.scroll", selector);
            let bounds = bounds_of(cx, selector);
            assert!(
                bounds.origin.x >= px(0.0) && bounds.right() <= window.width + px(0.5),
                "{selector} overflows the window in {locale:?}: {bounds:?}"
            );
        }
    }
}

#[gpui::test]
fn always_allow_on_the_mcp_banner_approves_and_saves_the_grant(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-mcp-always");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let (pending, mut call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::CreateNote {
            title: "From an MCP client".to_owned(),
            tags: Vec::new(),
            scope: "global".to_owned(),
            body: "Body".to_owned(),
        },
        120,
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_push_approval_for_test(pending, cx));
    });
    cx.run_until_parked();
    click(cx, "mcp.approval.always_allow");

    assert!(matches!(
        mcp_injected_decision(&mut call),
        Some(Ok(shellune_mcp::ApprovalDecision::Approved))
    ));
    let saved = cx
        .update(|_window, app| view.read(app).current_preferences_for_test())
        .tool_policy
        .expect("the grant is saved");
    assert_eq!(saved.grant(Capability::WriteNotes), Grant::Always);
}

#[gpui::test]
fn a_high_risk_mcp_request_offers_no_always_allow(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-mcp-high-risk");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let (pending, _call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::SftpDeletePath {
            session_id: "s".to_owned(),
            session_label: "prod".to_owned(),
            remote_path: "/tmp/x".to_owned(),
            recursive: false,
        },
        120,
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_push_approval_for_test(pending, cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp.approval.banner").is_some());
    assert!(cx.debug_bounds("mcp.approval.always_allow").is_none());
}
