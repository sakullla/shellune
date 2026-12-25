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
    click(cx, "settings.ai.nav.tool-permissions");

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
        click_settings_category_in_bar(cx, "settings.category.workspace");
        scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.nav.tool-permissions");
        click(cx, "settings.ai.nav.tool-permissions");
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
    assert!(cx.debug_bounds("mcp.approval.always_allow").is_none());
    click(cx, "mcp.approval.grants");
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

/// Like [`assistant_window`], with one SSH host connected through a scripted attempt
/// so the assistant's terminal tools have a live pane. Returns the session too.
fn assistant_with_live_terminal<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    server: &shellune_ai::testing::MockAiServer,
    policy: Option<ToolPolicy>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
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

/// Asks the assistant to run `command` and returns once the model got its result.
fn run_command_call(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    server: &shellune_ai::testing::MockAiServer,
    command: &str,
) {
    server.enqueue(tool_call_reply(
        "call_exec",
        "execute_terminal_command",
        execute_call(command),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Done."],
    ));
    send(cx, view, "Run it");
    wait_for_ai_stream(cx, view);
}

#[gpui::test]
fn executing_commands_set_to_never_refuses_the_command_with_the_reason_in_the_transcript(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("tool-policy-exec-never");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::ExecuteCommand, Grant::Never);
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));

    run_command_call(cx, &view, &server, "uname -a");

    assert_eq!(pending_tool(cx, &view), None, "no card for a refused call");
    assert!(
        !sent_contains(&sent_bytes(cx, &view, session), "uname -a"),
        "nothing reaches the terminal"
    );
    let results = tool_results(&server);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].contains("Refused by the Shellune tool policy"),
        "{}",
        results[0]
    );
    let records = tool_records(cx, &view);
    let record = records
        .first()
        .expect("the refused call is in the transcript");
    assert_eq!(record.tool_name, "execute_terminal_command");
    assert_eq!(record.status, "policy_denied");
    assert!(
        record
            .result_summary
            .as_deref()
            .is_some_and(|summary| summary.contains("Refused by the Shellune tool policy")),
        "the transcript shows the reason: {:?}",
        record.result_summary
    );
}

#[gpui::test]
fn an_allow_listed_command_runs_without_a_card_and_others_still_ask(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-allow-list");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let policy = ToolPolicy {
        allow: vec!["git status".to_owned()],
        ..ToolPolicy::default()
    };
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));

    run_command_call(cx, &view, &server, "git status");
    assert_eq!(
        pending_tool(cx, &view),
        None,
        "the allow list skips the card"
    );
    assert!(
        sent_contains(&sent_bytes(cx, &view, session), "git status\r"),
        "the allowed command was submitted"
    );
    let records = tool_records(cx, &view);
    assert_eq!(
        records.last().map(|record| record.status.as_str()),
        Some("submitted")
    );

    server.enqueue(tool_call_reply(
        "call_push",
        "execute_terminal_command",
        execute_call("git push"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Pushed."],
    ));
    send(cx, &view, "Now push");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    assert!(cx.debug_bounds("ai.approval.approve").is_some());
    assert!(
        !sent_contains(&sent_bytes(cx, &view, session), "git push"),
        "a command off the list waits for the card"
    );
}

#[gpui::test]
fn a_deny_listed_command_is_refused_without_a_card(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-deny-list");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let policy = ToolPolicy {
        deny: vec!["rm -rf".to_owned()],
        ..ToolPolicy::default()
    };
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));

    run_command_call(cx, &view, &server, "rm -rf /tmp/x");

    assert_eq!(pending_tool(cx, &view), None);
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "rm -rf"));
    let results = tool_results(&server);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].contains("Refused by the Shellune tool policy"),
        "{}",
        results[0]
    );
    let records = tool_records(cx, &view);
    assert_eq!(
        records.first().map(|record| record.status.as_str()),
        Some("policy_denied")
    );
}

#[gpui::test]
fn a_high_risk_command_still_asks_when_executing_is_always_allowed(cx: &mut TestAppContext) {
    let dir = TempDir::new("tool-policy-high-risk");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::ExecuteCommand, Grant::Always);
    let (view, cx, session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));

    server.enqueue(tool_call_reply(
        "call_reboot",
        "execute_terminal_command",
        execute_call("sudo reboot"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Rebooting."],
    ));
    send(cx, &view, "Reboot the box");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    assert!(
        !sent_contains(&sent_bytes(cx, &view, session), "sudo reboot"),
        "high risk waits for the card even under Always"
    );
    assert!(
        cx.debug_bounds("ai.approval.always_allow").is_none(),
        "a high-risk card offers no always-allow"
    );
}

#[gpui::test]
fn reading_the_terminal_set_to_ask_shows_a_read_card_and_reads_only_after_approval(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("tool-policy-read-ask");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::ReadTerminal, Grant::Ask);
    let (view, cx, _session) =
        assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));

    server.enqueue(tool_call_reply(
        "call_read",
        "read_terminal_output",
        serde_json::json!({}),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["I see it."],
    ));
    send(cx, &view, "What is on my terminal?");
    wait_for_pending_here(cx, &view, "read_terminal_output");
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.approval.read_note").is_some(),
        "the card explains it is a read"
    );
    assert_eq!(
        server.recorded_requests().len(),
        1,
        "nothing is read before approval"
    );

    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    let results = tool_results(&server);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].contains("policy-marker-output"),
        "the approved read returns the terminal text: {}",
        results[0]
    );
    let records = tool_records(cx, &view);
    assert_eq!(
        records.first().map(|record| record.status.as_str()),
        Some("ok")
    );
}

#[gpui::test]
fn a_grant_changed_on_the_permissions_page_reaches_the_running_mcp_server(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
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

    // Never for executing commands, set on the page while the server runs.
    click(cx, "nav.settings");
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.tool-permissions");
    scroll_fully_into_view(
        cx,
        "settings.scroll",
        "settings.tool_policy.execute_command",
    );
    click(cx, "settings.tool_policy.execute_command.0");

    let rx = spawn_mcp_post(
        port,
        Some(token),
        None,
        Some(sid),
        serde_json::json!({
            "jsonrpc":"2.0","id":30,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id": session.to_string(),
                "command": "uname -a"
            }}
        })
        .to_string(),
    );
    let reply = pump_until_mcp_reply(cx, &rx).expect("a refused call replies at once");
    let json: serde_json::Value = serde_json::from_str(&reply.body).expect("json");
    assert_eq!(json["result"]["isError"].as_bool(), Some(true), "{json}");
    assert!(
        reply.body.contains("policy_denied"),
        "the server applies the new grant: {}",
        reply.body
    );
    assert!(
        cx.debug_bounds("mcp.approval.banner").is_none(),
        "a refused call never asks"
    );
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "uname -a"));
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
fn a_riskier_ai_edit_needs_a_fresh_single_approval(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-ai-risk");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) = assistant_with_live_terminal(cx, &dir, &secrets, &server, None);
    server.enqueue(tool_call_reply(
        "inspect",
        "execute_terminal_command",
        execute_call("pwd"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Done."],
    ));
    send(cx, &view, "Run it");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    assert!(cx.debug_bounds("ai.approval.payload").is_some());
    assert!(cx.debug_bounds("ai.approval.deny_reason").is_none());
    edit_reviewed_command(cx, "ai.approval.edit", "sudo whoami");
    assert!(cx.debug_bounds("ai.approval.high_risk").is_some());
    click(cx, "ai.approval.approve");
    assert!(cx.debug_bounds("ai.approval.recheck").is_some());
    assert!(!sent_contains(
        &sent_bytes(cx, &view, session),
        "sudo whoami"
    ));
    click(cx, "ai.approval.grants");
    assert!(cx.debug_bounds("ai.approval.always_allow").is_none());
    assert!(cx.debug_bounds("ai.approval.allow_session").is_none());
    click(cx, "ai.approval.grants");
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert!(sent_contains(
        &sent_bytes(cx, &view, session),
        "sudo whoami\r"
    ));
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "pwd\r"));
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

    for (instance, expected_approval) in [
        (
            shellune_core::EventTag::new(session, live.generation.wrapping_add(1)),
            false,
        ),
        (live, true),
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
            panic!("decision was not delivered");
        };
        assert_eq!(
            matches!(decision, shellune_mcp::ApprovalDecision::Approved),
            expected_approval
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
fn long_ai_commands_copy_in_full_and_keep_the_decisions_visible(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-ai-long");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) = assistant_with_live_terminal(cx, &dir, &secrets, &server, None);
    let command = (0..40)
        .map(|line| format!("echo review-line-{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    server.enqueue(tool_call_reply(
        "inspect",
        "execute_terminal_command",
        execute_call(&command),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Stopped."],
    ));
    send(cx, &view, "Run it");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    click(cx, "ai.approval.copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(command)
    );
    let folded = bounds_of(cx, "ai.approval.payload");
    click(cx, "ai.approval.expand");
    assert!(bounds_of(cx, "ai.approval.payload").size.height > folded.size.height);
    for (locale, zoom, dimensions) in [
        (Locale::English, Zoom::Compact, design_window()),
        (Locale::English, Zoom::Regular, narrow_window()),
        (Locale::Chinese, Zoom::Comfortable, narrow_window()),
    ] {
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.workspace_mut_for_test().set_locale(locale);
                v.set_zoom_for_test(zoom, cx);
            })
        });
        cx.simulate_resize(dimensions);
        redraw(cx);
        let viewport = cx.update(|window, _| window.viewport_size());
        for selector in [
            "ai.approval.approve",
            "ai.approval.deny",
            "ai.approval.expand",
            "ai.approval.copy",
        ] {
            assert_fits_inside(bounds_of(cx, selector), viewport, selector);
        }
    }
    cx.update(|window, app| {
        window.activate_window();
        view.update(app, |v, cx| v.focus_ai_prompt_for_test(window, cx));
    });
    redraw(cx);
    press_key(cx, "shift-tab");
    assert!(
        cx.update(|window, app| view.read(app).ai_deny_focused_for_test(window)),
        "enter review on deny"
    );
    press_key(cx, "tab");
    assert!(
        !cx.update(|window, app| view.read(app).ai_deny_focused_for_test(window)),
        "tab to next action"
    );
    press_key(cx, "escape");
    assert!(
        pending_tool(cx, &view).is_some(),
        "leaving the review did not execute the command"
    );
    press_key(cx, "shift-tab");
    redraw(cx);
    assert!(
        cx.update(|window, app| view.read(app).ai_deny_focused_for_test(window)),
        "return to deny"
    );
    press_key(cx, "enter");
    release_key(cx, "enter");
    cx.run_until_parked();
    assert!(
        pending_tool(cx, &view).is_none(),
        "Enter rejected the command"
    );
    wait_for_ai_stream(cx, &view);
    assert!(!sent_contains(
        &sent_bytes(cx, &view, session),
        "review-line-"
    ));
}

#[gpui::test]
fn a_non_object_read_uses_the_reviewed_session_after_switching_tabs(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-ai-read-origin");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut policy = ToolPolicy::default();
    policy.set_grant(Capability::ReadTerminal, Grant::Ask);
    let (view, cx, first) = assistant_with_live_terminal(cx, &dir, &secrets, &server, Some(policy));
    click(cx, "nav.hosts");
    click(cx, "hosts.more.0");
    click(cx, "host.menu.connect");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"unreviewed-session-output\r\n".to_vec()),
                ],
                cx,
            );
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| view.update(app, |v, cx| v.pump_remote_once(cx)));
    cx.run_until_parked();
    let second = cx.update(|_, app| view.read(app).active_session().unwrap());
    assert_ne!(first, second);
    show_remote_terminal(cx, &view, first);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_set_assistant_mode(true, cx);
        })
    });
    cx.run_until_parked();
    server.enqueue(tool_call_reply(
        "read",
        "read_terminal_output",
        serde_json::Value::Null,
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Done."],
    ));
    send(cx, &view, "Read the terminal");
    wait_for_pending_here(cx, &view, "read_terminal_output");
    show_remote_terminal(cx, &view, second);
    cx.update(|_, app| view.update(app, |v, cx| v.open_ai_panel(cx)));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(second)
    );
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    let result = tool_results(&server);
    assert!(result[0].contains("policy-marker-output"), "{result:?}");
    assert!(!result[0].contains("unreviewed-session-output"));
}

#[gpui::test]
fn waiting_for_a_shell_exit_distinguishes_failure_success_and_timeout(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-shell-exit");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) = assistant_with_live_terminal(cx, &dir, &secrets, &server, None);
    for (command, exit, status) in [
        ("false", Some(1), "error"),
        ("true", Some(0), "ok"),
        ("sleep 10", None, "command_timed_out"),
    ] {
        server.enqueue(tool_call_reply(
            "execute",
            "execute_terminal_command",
            serde_json::json!({
                "command": command,
                "wait_for_completion": true,
                "wait_timeout_secs": 1,
            }),
        ));
        server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Received."],
        ));
        send(cx, &view, command);
        wait_for_pending_here(cx, &view, "execute_terminal_command");
        click(cx, "ai.approval.approve");
        assert!(sent_contains(&sent_bytes(cx, &view, session), command));
        if let Some(code) = exit {
            feed_session(
                cx,
                &view,
                session,
                &block_bytes(command, "", &format!("133;D;{code}")),
            );
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        wait_for_ai_stream(cx, &view);
        let records = tool_records(cx, &view);
        assert_eq!(records.last().unwrap().status, status, "{command}");
    }
}

fn reject_next_input(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, session: SessionId) {
    cx.update(|_, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, _| pane.reject_next_writes_for_test(1));
    });
}

#[gpui::test]
fn ai_reports_a_rejected_write_without_waiting_for_an_exit(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-ai-refused-input");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) = assistant_with_live_terminal(cx, &dir, &secrets, &server, None);
    for wait in [false, true] {
        server.enqueue(tool_call_reply(
            "refused",
            "execute_terminal_command",
            serde_json::json!({"command": "pwd", "wait_for_completion": wait}),
        ));
        server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Stopped."],
        ));
        send(cx, &view, "Run pwd");
        wait_for_pending_here(cx, &view, "execute_terminal_command");
        reject_next_input(cx, &view, session);
        click(cx, "ai.approval.approve");
        wait_for_ai_stream(cx, &view);
        assert!(!sent_contains(&sent_bytes(cx, &view, session), "pwd"));
        assert_eq!(tool_records(cx, &view).last().unwrap().status, "error");
    }
}

#[gpui::test]
fn mcp_correlates_waits_and_exits_and_never_marks_refused_input_submitted(cx: &mut TestAppContext) {
    use shellune_mcp::McpAuditOutcome;
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(true, cx)));
    cx.run_until_parked();
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);
    let running = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).mcp_running_commands_for_test())
    };
    let run = |cx: &mut VisualTestContext, id: i32, wait: bool| {
        let rx = spawn_mcp_post(
            port,
            Some(token.clone()),
            None,
            Some(sid.clone()),
            serde_json::json!({
                "jsonrpc":"2.0", "id": id, "method":"tools/call",
                "params":{"name":"execute_terminal_command","arguments":{
                    "session_id":session.to_string(), "command":"pwd",
                    "wait_for_completion":wait, "wait_timeout_secs": 2
                }}
            })
            .to_string(),
        );
        wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
        let approval = cx.update(|_, app| view.read(app).mcp_front_approval_id_for_test().unwrap());
        click(cx, "mcp.approval.approve");
        (approval, rx)
    };
    let audit = |cx: &mut VisualTestContext, id: uuid::Uuid| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let events = cx.update(|_, app| view.read(app).mcp_audit_events_for_test());
            if let Some(event) = events.into_iter().find(|event| event.id == id) {
                return event.outcome;
            }
            assert!(std::time::Instant::now() < deadline, "no audit for {id}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let wait_until_running = |cx: &mut VisualTestContext, id: uuid::Uuid| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if running(cx).contains(&id) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no progress for {id}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        redraw(cx);
        assert!(cx.debug_bounds("mcp.command.progress").is_some());
    };
    reject_next_input(cx, &view, session);
    let (refused, rx) = run(cx, 2, false);
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(
        response.body.contains("did not accept"),
        "{}",
        response.body
    );
    assert_eq!(audit(cx, refused), McpAuditOutcome::Failed);
    assert!(running(cx).is_empty());
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "pwd"));

    // Correlate two consecutive requests only after the previous program exited.
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("pwd", "private previous output", "133;D;0"),
    );
    let (first, rx1) = run(cx, 3, true);
    wait_until_running(cx, first);
    let (second, rx2) = run(cx, 4, true);
    wait_until_running(cx, second);
    assert_eq!(running(cx), vec![first, second]);
    let poll = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(120));
        cx.run_until_parked();
    };
    poll(cx);
    assert_eq!(running(cx), vec![first, second]);
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("pwd", "first output", "133;D;7"),
    );
    poll(cx);
    let response = pump_until_mcp_reply(cx, &rx1).unwrap();
    assert!(response.body.contains("first output"), "{}", response.body);
    assert!(!response.body.contains("private previous output"));
    assert_eq!(audit(cx, first), McpAuditOutcome::Failed);
    assert_eq!(running(cx), vec![second]);
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("pwd", "second output", "133;D;0"),
    );
    poll(cx);
    let response = pump_until_mcp_reply(cx, &rx2).unwrap();
    assert!(response.body.contains("second output"), "{}", response.body);
    assert!(!response.body.contains("first output"));
    assert_eq!(audit(cx, second), McpAuditOutcome::CommandSucceeded);
    assert!(running(cx).is_empty());

    let (unrelated, rx) = run(cx, 5, true);
    wait_until_running(cx, unrelated);
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("other", "unrelated output", "133;D;0"),
    );
    poll(cx);
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(!response.body.contains("unrelated output"));
    assert_eq!(audit(cx, unrelated), McpAuditOutcome::CommandUnknown);
    let (idle, rx) = run(cx, 6, true);
    wait_until_running(cx, idle);
    feed_session(cx, &view, session, b"unrelated scrollback\r\n");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(!response.body.contains("unrelated scrollback"));
    assert_eq!(audit(cx, idle), McpAuditOutcome::CommandUnknown);
    assert!(running(cx).is_empty());

    let (timed_out, rx) = run(cx, 7, true);
    wait_until_running(cx, timed_out);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3));
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(!response.body.contains("unrelated scrollback"));
    assert_eq!(audit(cx, timed_out), McpAuditOutcome::CommandTimedOut);
    assert!(running(cx).is_empty());

    let (cancelled, rx) = run(cx, 8, true);
    wait_until_running(cx, cancelled);
    let cancel = spawn_mcp_post(port, Some(token.clone()), None, Some(sid.clone()),
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":8}}).to_string());
    assert_eq!(pump_until_mcp_reply(cx, &cancel).unwrap().status, 202);
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(!response.body.contains("approval_cancelled"));
    let data: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let result = &data["result"]["structuredContent"];
    assert_eq!(result["submitted"], true);
    assert_eq!(result["completion_source"], "wait_cancelled");
    assert!(
        result["hint"]
            .as_str()
            .unwrap()
            .contains("may still be running")
    );
    assert_eq!(audit(cx, cancelled), McpAuditOutcome::CommandWaitCancelled);
    assert!(running(cx).is_empty());

    // No shell marker has identified the request yet. A later manual command
    // with exactly the same spelling cannot resolve the outstanding wait.
    let (interrupted, rx) = run(cx, 9, true);
    wait_until_running(cx, interrupted);
    type_terminal_input(cx, &view, session, "pwd\r");
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("pwd", "private manual result", "133;D;0"),
    );
    poll(cx);
    let response = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(!response.body.contains("private manual result"));
    assert_eq!(audit(cx, interrupted), McpAuditOutcome::CommandUnknown);
    assert!(running(cx).is_empty());
}

#[gpui::test]
fn both_reviews_show_the_local_account_for_identically_named_connections(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-review-saved-login");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let hosts = ["ops-a", "ops-b"].map(|user| stored_host("web", "10.0.0.1", 22, user, None));
    seed(&dir.store(), hosts.to_vec());
    let (view, cx) = assistant_window(cx, &dir, &secrets, &server, None);
    let mut local_targets = Vec::new();
    for host in &hosts {
        let host_id = host.id().to_string();
        assert!(cx.update(|_, app| view.read(app).book().connection(host.id()).is_some()));
        server.enqueue(tool_call_reply(
            "connect",
            "connect_host",
            serde_json::json!({"host_id": host_id}),
        ));
        server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Cancelled."],
        ));
        send(cx, &view, &format!("Connect to {}", host.user()));
        wait_for_pending_here(cx, &view, "connect_host");
        let ai = cx
            .update(|_, app| view.read(app).ai_review_target_for_test(app))
            .unwrap();
        assert!(ai.contains(host.user()) && ai.contains(&host_id), "{ai}");
        click(cx, "ai.approval.deny");
        wait_for_ai_stream(cx, &view);
        local_targets.push(ai);
    }
    for (host, ai) in hosts.into_iter().zip(local_targets) {
        let record = shellune_core::ConnectionRecord::Ssh(host.clone());
        let summary = shellune_mcp::McpHostSummary::for_review(&record, |_| None).unwrap();
        let op = shellune_mcp::ApprovalOperation::connect_host(summary);
        assert!(!serde_json::to_string(&op).unwrap().contains(host.user()));
        let (pending, _reply) = mcp_injected_approval(op, 120);
        cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx)));
        cx.run_until_parked();
        let mcp = cx
            .update(|_, app| view.read(app).mcp_review_target_for_test(app))
            .unwrap();
        assert_eq!(ai, mcp);
        assert!(cx.debug_bounds("mcp.approval.full_target").is_some());
        click(cx, "mcp.approval.deny");
    }
}

fn type_terminal_input(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
    text: &str,
) {
    cx.update(|_, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.receive_broadcast(&crate::app::terminal::BroadcastInput::Text(text.into()), cx);
        });
    });
}

#[gpui::test]
fn ai_does_not_submit_a_line_edited_during_approval(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-ai-edit-during-approval");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, session) = assistant_with_live_terminal(cx, &dir, &secrets, &server, None);
    server.enqueue(tool_call_reply(
        "draft",
        "execute_terminal_command",
        execute_call("pwd"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Stopped."],
    ));
    send(cx, &view, "Run pwd");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    type_terminal_input(cx, &view, session, "echo ");
    let draft = sent_bytes(cx, &view, session);
    assert!(draft.ends_with(b"echo "));
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert_eq!(sent_bytes(cx, &view, session), draft);
    assert_eq!(tool_records(cx, &view).last().unwrap().status, "error");
}

#[gpui::test]
fn mcp_cancellation_before_dispatch_and_existing_drafts_prevent_writes(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(true, cx)));
    cx.run_until_parked();
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);
    let post = |id: i32, name: &str, args: serde_json::Value| {
        spawn_mcp_post(
            port,
            Some(token.clone()),
            None,
            Some(sid.clone()),
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":name, "arguments":args}
            })
            .to_string(),
        )
    };
    let insert = |id| {
        post(
            id,
            "insert_terminal_text",
            serde_json::json!({"session_id":session.to_string(),"text":"echo "}),
        )
    };
    let before = sent_bytes(cx, &view, session);
    let rx = insert(2);
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    // Hold the UI thread between approval and dispatch. Cancellation on the
    // protocol runtime must disarm the queued insert even before UI resumes.
    cx.update(|_, app| {
        view.update(app, |v, cx| v.mcp_approve_current_for_test(cx));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !view.read(app).mcp_call_queued_for_test() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let cancel = mcp_http_post_blocking(port, Some(&token), None, Some(&sid),
            &serde_json::json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}).to_string()).unwrap();
        assert_eq!(cancel.status, 202);
        let reply = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().unwrap();
        assert!(reply.body.contains("request_cancelled"), "{}", reply.body);
    });
    cx.run_until_parked();
    assert_eq!(sent_bytes(cx, &view, session), before);
    for (id, capability) in [(20, Capability::TypeText), (21, Capability::ExecuteCommand)] {
        let rx = if capability == Capability::TypeText {
            insert(id)
        } else {
            post(
                id,
                "execute_terminal_command",
                serde_json::json!({"session_id":session.to_string(), "command":"pwd"}),
            )
        };
        wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
        cx.update(|_, app| {
            view.update(app, |v, cx| v.mcp_approve_current_for_test(cx));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !view.read(app).mcp_call_queued_for_test() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            view.update(app, |v, cx| {
                let mut prefs = v.current_preferences_for_test();
                prefs
                    .tool_policy
                    .get_or_insert_default()
                    .set_grant(capability, Grant::Never);
                v.use_saved_preferences_for_test(&prefs, cx);
            });
        });
        let reply = pump_until_mcp_reply(cx, &rx).unwrap();
        assert!(reply.body.contains("policy_denied"), "{}", reply.body);
        assert_eq!(sent_bytes(cx, &view, session), before);
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                let mut prefs = v.current_preferences_for_test();
                prefs.tool_policy = None;
                v.use_saved_preferences_for_test(&prefs, cx);
            })
        });
    }
    let rx = insert(3);
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    click(cx, "mcp.approval.approve");
    assert!(
        pump_until_mcp_reply(cx, &rx)
            .unwrap()
            .body
            .contains("inserted_bytes")
    );
    let draft = sent_bytes(cx, &view, session);
    assert!(draft.ends_with(b"echo "));
    let rx = post(
        4,
        "execute_terminal_command",
        serde_json::json!({"session_id":session.to_string(), "command":"pwd"}),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    click(cx, "mcp.approval.approve");
    let reply = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(reply.body.contains("approval_denied"), "{}", reply.body);
    assert_eq!(sent_bytes(cx, &view, session), draft);
    // Even if an approval bypasses the UI check, the final writer must
    // preserve the line and reject the automatic Enter.
    let rx = post(
        5,
        "execute_terminal_command",
        serde_json::json!({"session_id":session.to_string(), "command":"pwd"}),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_approve_current_for_test(cx)));
    let reply = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(reply.body.contains("invalid_input"), "{}", reply.body);
    assert_eq!(sent_bytes(cx, &view, session), draft);
}

#[gpui::test]
fn queued_multiline_and_manual_input_never_supply_another_requests_output(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(true, cx)));
    cx.run_until_parked();
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);
    let run = |cx: &mut VisualTestContext, id, command: &str, wait: bool| {
        let rx = spawn_mcp_post(
            port,
            Some(token.clone()),
            None,
            Some(sid.clone()),
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"execute_terminal_command","arguments":{
                "session_id":session.to_string(),"command":command,"wait_for_completion":wait
            }}})
            .to_string(),
        );
        wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
        click(cx, "mcp.approval.approve");
        rx
    };
    feed_session(cx, &view, session, b"\x1b[?2004l");
    let first = run(cx, 2, "echo first\npwd", false);
    assert!(
        pump_until_mcp_reply(cx, &first)
            .unwrap()
            .body
            .contains("submitted")
    );
    assert!(sent_bytes(cx, &view, session).ends_with(b"echo first\rpwd\r"));
    for id in [3, 4] {
        if id == 4 {
            feed_session(cx, &view, session, &block_bytes("sleep", "", ""));
            type_terminal_input(cx, &view, session, "pwd\r");
        }
        let rx = run(cx, id, "pwd", true);
        let reply = pump_until_mcp_reply(cx, &rx).unwrap();
        let data: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        let result = &data["result"]["structuredContent"];
        assert_eq!(result["completion_source"], "unverified", "{result}");
        assert!(result["exit_code"].is_null() && result["output"].is_null());
        if id == 3 {
            feed_session(
                cx,
                &view,
                session,
                &block_bytes("echo first", "first", "133;D;0"),
            );
        } else {
            feed_session(cx, &view, session, &osc_bytes("133;D;0"));
        }
        feed_session(
            cx,
            &view,
            session,
            &block_bytes("pwd", "private earlier command", "133;D;7"),
        );
        feed_session(
            cx,
            &view,
            session,
            &block_bytes("pwd", "actual result", "133;D;0"),
        );
    }
}

#[gpui::test]
fn a_foreground_reader_cannot_claim_a_later_manual_command(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(true, cx)));
    cx.run_until_parked();
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);
    feed_session(cx, &view, session, &block_bytes("read -r answer", "", ""));
    let rx = spawn_mcp_post(
        port,
        Some(token),
        None,
        Some(sid),
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                "name":"execute_terminal_command","arguments":{
                    "session_id":session.to_string(),"command":"pwd","wait_for_completion":true
                }
            }
        })
        .to_string(),
    );
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    click(cx, "mcp.approval.approve");
    let reply = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(sent_bytes(cx, &view, session).ends_with(b"pwd\r"));
    feed_session(cx, &view, session, &osc_bytes("133;D;0"));
    type_terminal_input(cx, &view, session, "pwd\r");
    feed_session(
        cx,
        &view,
        session,
        &block_bytes("pwd", "late manual output", "133;D;0"),
    );
    let data: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
    let result = &data["result"]["structuredContent"];
    assert_eq!(result["completion_source"], "unverified");
    assert!(result["output"].is_null() && result["exit_code"].is_null());
}

#[gpui::test]
fn a_continuation_cannot_complete_a_different_reviewed_command(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    feed_session(cx, &view, session, b"\x1b[?2004l");
    let submit = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|_, app| {
            let pane = view.read(app).pane_for_test(session).unwrap().clone();
            pane.update(app, |pane, cx| pane.submit_reviewed_command(text, cx))
        })
    };
    // An ordinary command without integration does not need an OSC marker.
    type_terminal_input(cx, &view, session, "date\r");
    assert!(submit(cx, "ls").is_ok());
    assert!(submit(cx, "pwd").is_ok());
    for line in [
        "if true\r",
        "for x in a b\r",
        "echo \\x\x7f\r",
        "cmd &&\r",
        "echo '\r",
    ] {
        for key in line.chars() {
            type_terminal_input(cx, &view, session, &key.to_string());
        }
        let before = sent_bytes(cx, &view, session);
        assert!(submit(cx, "pwd").is_err(), "{line:?}");
        assert_eq!(sent_bytes(cx, &view, session), before);
        type_terminal_input(cx, &view, session, "\x03");
    }
    feed_session(cx, &view, session, b"\x1b[?2004h");
    assert!(submit(cx, "ls").is_ok());
    assert!(submit(cx, "if").is_ok());
    assert!(submit(cx, "pwd").is_err());
    type_terminal_input(cx, &view, session, "\x03");
    feed_session(cx, &view, session, b"\x1b[?2004l");
    for reviewed in [false, true] {
        if reviewed {
            assert!(submit(cx, "echo \\").is_ok());
        } else {
            for key in ["echo ", "\\", "\r"] {
                type_terminal_input(cx, &view, session, key);
            }
        }
        feed_session(cx, &view, session, b"\r\n> ");
        let before = sent_bytes(cx, &view, session);
        assert!(matches!(
            submit(cx, "pwd"),
            Err(crate::app::terminal::ReviewedInputError::Draft)
        ));
        assert_eq!(sent_bytes(cx, &view, session), before);
        type_terminal_input(cx, &view, session, "\x03");
        assert!(submit(cx, "pwd").is_ok());
    }

    feed_session(cx, &view, session, b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    type_terminal_input(cx, &view, session, "echo \\\r");
    feed_session(cx, &view, session, b"echo \\\r\n> ");
    assert!(submit(cx, "pwd").is_err());
    feed_session(cx, &view, session, b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    assert!(submit(cx, "pwd").is_ok());
}

#[gpui::test]
fn a_host_recording_survives_model_switch_and_single_approval(cx: &mut TestAppContext) {
    let dir = TempDir::new("workspace-host-log-approval");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![stored_host("staging", "10.0.0.5", 22, "deploy", None)],
    );
    let providers = seed_plain_ai_providers(&dir, &["First", "Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    type_into(cx, "hosts.search", "staging");
    let session = live_remote(cx, &view);
    let log_action = |cx: &mut VisualTestContext, selector| {
        click(cx, "session.more");
        click(cx, "session.more.logs");
        if selector == "session.more.log_start" {
            hover(cx, selector);
            let _ = crate::app::components::take_shown_tooltip();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(800));
            cx.run_until_parked();
            redraw(cx);
            let tip = crate::app::components::take_shown_tooltip().unwrap();
            assert!(tip.contains("secrets") || tip.contains("敏感"));
        }
        click(cx, selector);
    };
    log_action(cx, "session.more.log_start");
    assert!(cx.debug_bounds("terminal.log.indicator").is_some());
    feed_session(cx, &view, session, b"staging-output-only\r\n");
    click(cx, "session.sidebar");
    click(cx, "ai.provider.trigger");
    click(cx, "ai.provider.pick.1");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_active_provider_for_test()),
        Some(providers[1])
    );
    cx.update(|_, app| view.update(app, |v, cx| v.ai_set_assistant_mode(true, cx)));
    server.enqueue(tool_call_reply(
        "inspect",
        "execute_terminal_command",
        execute_call("pwd"),
    ));
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Submitted."],
    ));
    send(cx, &view, "Check the working directory");
    wait_for_pending_here(cx, &view, "execute_terminal_command");
    assert!(!sent_contains(&sent_bytes(cx, &view, session), "pwd"));
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert!(sent_contains(&sent_bytes(cx, &view, session), "pwd"));
    click(cx, "session.sidebar");
    log_action(cx, "session.more.log_stop");
    log_action(cx, "session.more.log_history");
    type_into(cx, "logs.search", "10.0.0.5");
    press_key(cx, "enter");
    let text = cx.update(|_, app| {
        view.read(app)
            .session_logs_for_test()
            .unwrap()
            .1
            .unwrap()
            .to_owned()
    });
    assert!(text.contains("staging-output-only"));
    assert!(!text.contains("remote ready"));
    assert!(
        !text.contains("pwd"),
        "unacknowledged keystrokes are not output"
    );
}

fn serial_approval_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    SessionId,
    Arc<FakePort>,
) {
    let mut book = HostBook::new();
    let record = serial_record("console", "COM3");
    let host = record.id();
    book.insert_connection(record).unwrap();
    dir.store().save(&book).unwrap();
    let (view, cx) = sync_window(cx, dir, secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let (link, _device, peer) = scripted_serial();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.queue_scripted_serial_for_test("COM3", link);
            view.connect_saved_connection_for_test(host, cx);
        })
    });
    cx.run_until_parked();
    let session = cx.update(|_, app| view.read(app).active_session().unwrap());
    (view, cx, session, peer)
}

fn reopen_serial_during_approval(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> (Arc<FakePort>, Arc<FakePort>) {
    let (link, device, peer) = scripted_serial();
    let (pane, old) = cx.update(|_, app| {
        view.update(app, |view, cx| {
            let pane = view.pane_of(session).unwrap().clone();
            let old = pane.read(cx).tag();
            assert!(pane.read(cx).is_live());
            view.queue_scripted_serial_for_test("COM3", link);
            view.switch_serial_baud_for_test(session, 9600, cx);
            assert!(!pane.read(cx).is_live());
            assert!(!view.workspace().session_accepts_event(old));
            (pane, old)
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        let current = view.read(app).workspace().session(session).unwrap().tag();
        assert_ne!(current, old);
        assert_eq!(pane.read(app).tag(), current);
        assert!(pane.read(app).is_live());
    });
    (device, peer)
}

#[gpui::test]
fn serial_baud_switch_invalidates_pending_ai_commands(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-serial-ai");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx, session, _peer) = serial_approval_window(cx, &dir, &secrets);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_set_assistant_mode(true, cx);
        })
    });
    cx.run_until_parked();
    let request = |cx: &mut VisualTestContext, command| {
        server.enqueue(tool_call_reply(
            command,
            "execute_terminal_command",
            execute_call(command),
        ));
        server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Done."],
        ));
        send(cx, &view, command);
        wait_for_pending_here(cx, &view, "execute_terminal_command");
    };
    request(cx, "pwd");
    let (device, _next_peer) = reopen_serial_during_approval(cx, &view, session);
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert_eq!(tool_records(cx, &view).last().unwrap().status, "error");
    assert!(device.written().is_empty());
    request(cx, "whoami");
    click(cx, "ai.approval.approve");
    wait_for_ai_stream(cx, &view);
    assert!(wait_for(|| device.written().starts_with(b"whoami")));
}

#[gpui::test]
fn serial_baud_switch_invalidates_pending_mcp_commands(cx: &mut TestAppContext) {
    let dir = TempDir::new("policy-serial-mcp");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx, session, _peer) = serial_approval_window(cx, &dir, &secrets);
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(true, cx)));
    cx.run_until_parked();
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let sid = mcp_initialize_session(cx, port, &token);
    let request = |id: i32, command: &str| {
        spawn_mcp_post(
            port,
            Some(token.clone()),
            None,
            Some(sid.clone()),
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"execute_terminal_command",
                    "arguments":{"session_id":session.to_string(),"command":command}}
            })
            .to_string(),
        )
    };
    let rx = request(2, "pwd");
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    let (device, _next_peer) = reopen_serial_during_approval(cx, &view, session);
    click(cx, "mcp.approval.approve");
    let reply = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(reply.body.contains("approval_denied"), "{}", reply.body);
    assert!(device.written().is_empty());
    let rx = request(3, "whoami");
    wait_for_mcp_approval(cx, &view, "mcp.approval.approve");
    click(cx, "mcp.approval.approve");
    let reply = pump_until_mcp_reply(cx, &rx).unwrap();
    assert!(
        wait_for(|| device.written().starts_with(b"whoami")),
        "{}",
        reply.body
    );
}

#[gpui::test]
fn serial_reopen_blocks_tab_detach_only_until_the_link_is_ready(cx: &mut TestAppContext) {
    let dir = TempDir::new("serial-reopen-detach");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx, session, _peer) = serial_approval_window(cx, &dir, &secrets);
    let (link, _device, _next_peer) = scripted_serial();
    let tab = cx.update(|_, app| {
        view.update(app, |view, cx| {
            let tab = view.workspace().layout().active_tab_id().unwrap();
            view.queue_scripted_serial_for_test("COM3", link);
            view.switch_serial_baud_for_test(session, 9600, cx);
            assert!(view.detach_tab(tab, cx).is_none());
            tab
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            assert!(view.pane_of(session).unwrap().read(cx).is_live());
            assert!(view.detach_tab(tab, cx).is_some());
        })
    });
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
        use std::io::{Read as _, Write as _};
        while !stop_bg.load(std::sync::atomic::Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        if let Some(end) = header_end
                            && raw.len() >= end + content_len
                        {
                            break;
                        }
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&chunk[..n]);
                                if header_end.is_none()
                                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    let head = String::from_utf8_lossy(&raw[..pos]);
                                    content_len = head
                                        .lines()
                                        .find_map(|line| {
                                            let (k, v) = line.split_once(':')?;
                                            k.trim()
                                                .eq_ignore_ascii_case("content-length")
                                                .then(|| v.trim().parse::<usize>().ok())
                                                .flatten()
                                        })
                                        .unwrap_or(0);
                                    header_end = Some(pos + 4);
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let body = header_end
                        .and_then(|end| raw.get(end..))
                        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                        .unwrap_or_default();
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

    stop.store(true, std::sync::atomic::Ordering::Release);
}
