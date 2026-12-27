//! The assistant's conversation, its files and its providers.

use super::*;

#[gpui::test]
fn the_send_shortcut_streams_a_reply_and_a_failed_turn_can_be_retried(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-send-shortcut");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.focus_ai_prompt_for_test(window, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ai.send_hint").is_none(),
        "shortcut hint stays in the Send tooltip instead of consuming a footer row"
    );

    // Nothing typed: the shortcut sends nothing.
    press_key(cx, "secondary-enter");
    assert!(server.recorded_requests().is_empty());
    assert!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"))
            .is_empty()
    );

    // A plain Enter is a new line; the shortcut sends.
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 500,
        headers: Vec::new(),
        body: r#"{"error":{"message":"upstream exploded"}}"#.to_owned(),
    });
    type_here(cx, "check disk");
    press_key(cx, "enter");
    type_here(cx, "usage");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("check disk\nusage".to_owned())
    );
    press_key(cx, "secondary-enter");
    wait_for_ai_stream(cx, &view);
    assert_eq!(server.recorded_requests().len(), 1);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(String::new()),
        "a sent prompt leaves the composer"
    );

    // The failure is shown with Retry, which sends the same prompt again.
    assert!(cx.debug_bounds("ai.error").is_some());
    assert!(cx.debug_bounds("ai.retry").is_some());
    let (error, retryable) = cx.update(|_window, app| view.read(app).ai_retry_state_for_test());
    assert!(error.is_some() && retryable);
    // The notice is the transcript's last entry, right under the question that failed,
    // and opens with the kind's short reason: the provider answered 500 (R9).
    let lines = bounds_of(cx, "ai.transcript.lines");
    let asked = bounds_of(cx, "ai.msg.0");
    let notice = bounds_of(cx, "ai.error");
    assert_inside_bounds(notice, lines, "the notice in the transcript");
    assert!(notice.top() >= asked.bottom(), "{notice:?} under {asked:?}");
    assert!(
        notice.bottom() <= bounds_of(cx, "ai.composer").top(),
        "the notice is above the composer"
    );
    let kind = cx.update(|_window, app| view.read(app).ai_failure_kind_for_test());
    assert_eq!(
        kind,
        Some(crate::app::ai::AiFailureKind::ServiceUnavailable { status: 500 })
    );
    // Its icon and words sit on one line; its buttons on the next, side by side.
    let icon = bounds_of(cx, "ai.error.icon");
    let reason = bounds_of(cx, "ai.failure.reason");
    assert!(
        (icon.center().y - reason.center().y).abs() < px(1.0),
        "the icon is centred on its words: {icon:?} {reason:?}"
    );
    assert!(icon.left() < reason.left());
    let retry = bounds_of(cx, "ai.retry");
    for selector in [
        "ai.failure.change_model",
        "ai.failure.provider_settings",
        "ai.failure.details",
    ] {
        let button = bounds_of(cx, selector);
        assert!(
            (button.center().y - retry.center().y).abs() < px(0.5),
            "{selector} sits in the row of Retry"
        );
        assert_inside_bounds(button, notice, selector);
    }
    assert!(retry.top() >= reason.bottom() - px(0.5));
    // The raw error waits behind Details; it is the client's own redacted words.
    assert!(cx.debug_bounds("ai.failure.detail").is_none());
    click(cx, "ai.failure.details");
    let detail = bounds_of(cx, "ai.failure.detail");
    assert_inside_bounds(
        detail,
        bounds_of(cx, "ai.error"),
        "the details unfold in the notice",
    );
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("upstream exploded"))
    );
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Run `df -h`."],
    ));
    click(cx, "ai.retry");
    wait_for_ai_stream(cx, &view);
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert!(
        recorded[1].body.contains("check disk\\nusage"),
        "{}",
        recorded[1].body
    );
    // Drawn bounds outlive the element in the test window, so the state is read.
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_retry_state_for_test()),
        (None, false),
        "a turn that went through leaves no error and nothing to retry"
    );
    let messages = cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"));
    assert_eq!(
        messages.last().map(|message| message.content.as_str()),
        Some("Run `df -h`.")
    );
}

fn activate_focused_button(cx: &mut VisualTestContext) {
    press_key(cx, "enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn retrying_an_unreadable_chat_file_keeps_new_turns_separate_from_recovered_history(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("chat-recover-after-send");
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let store = shellune_storage::AiHistoryStore::at(dir.path());
    std::fs::write(store.path(), b"unreadable history").unwrap();
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.set_ai_prompt_for_test("new question", cx);
        })
    });
    cx.run_until_parked();
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["reply while offline"],
    ));
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);
    let id = cx.update(|_, app| view.read(app).ai_conversation_id_for_test());
    assert_ne!(id, "global");
    let messages = cx.update(|_, app| view.read(app).ai_history_messages_for_test(&id));
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].content, "reply while offline");
    assert_eq!(std::fs::read(store.path()).unwrap(), b"unreadable history");
    click(cx, "ai.history_read_error.retry");
    assert_eq!(std::fs::read(store.path()).unwrap(), b"unreadable history");
    cx.update(|_, app| view.update(app, |view, cx| view.set_ai_prompt_for_test("draft", cx)));
    let mut old = shellune_storage::AiHistoryBook::new();
    old.push_message(
        "global",
        None,
        shellune_storage::AiHistoryMessage::user("recovered question", 12),
    );
    store.save(&old).unwrap();
    click(cx, "ai.history_read_error.retry");
    assert!(cx.debug_bounds("ai.history_read_error").is_none());
    let both = store.load().expect("restored and temporary histories");
    assert_eq!(both.threads_for_scope("global").len(), 2);
    assert_eq!(both.get("global"), old.get("global"));
    assert_eq!(both.get(&id).unwrap().messages, messages);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        id
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("draft".into())
    );
    assert_eq!(server.recorded_requests().len(), 1);
}

#[gpui::test]
fn choosing_an_example_keeps_a_draft_and_an_ime_candidate_never_submits_it(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("chat-draft-ime");
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    click(cx, "nav.ai");
    let draft = "Keep these details";
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_ai_send_on_enter(true, cx);
            view.set_ai_prompt_for_test(draft, cx);
        })
    });
    cx.run_until_parked();
    click(cx, "ai.example.0");
    click(cx, "ai.example.0");
    let example = crate::app::copy::ai_for(Locale::English).example_one;
    let expected = format!("{draft}\n{example}");
    let text = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app).unwrap())
    };
    assert_eq!(text(cx), expected);
    let area = cx.update(|window, app| {
        let area = view.read(app).ai_prompt_area_for_test().unwrap();
        area.update(app, |area, cx| {
            area.replace_and_mark_text_in_range(None, "zh", None, window, cx)
        });
        area
    });
    for key in ["down", "tab", "enter", "secondary-enter"] {
        press_key(cx, key);
        assert!(
            !cx.update(|_, app| view.read(app).picker_open_for_test()),
            "{key}"
        );
        assert_eq!(text(cx), expected, "{key}");
    }
    assert!(!cx.update(|_, app| view.read(app).ai_is_streaming_for_test()));
    assert!(server.recorded_requests().is_empty());
    cx.update(|window, app| {
        area.update(app, |area, cx| {
            area.replace_text_in_range(None, "中文", window, cx)
        })
    });
    assert_eq!(text(cx), format!("{expected}中文"));
}

#[gpui::test]
fn ai_provider_saved_key_needs_a_fresh_destination_decision_for_every_request(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("provider-key-destination");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let mut book = shellune_core::AiProviderBook::new();
    let original = "https://initial.example.invalid/v1";
    let protocol = shellune_core::AiProtocol::OpenAiCompatible;
    let id = book
        .create("Gateway", protocol, original, "chat", false, true)
        .unwrap();
    seed_ai_providers_and_vault(
        &dir,
        secrets.as_ref(),
        &book,
        &[(id, "fixture-provider-secret")],
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.run_until_parked();
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    assert!(cx.debug_bounds("settings.ai.reuse_key").is_none());
    let update = |cx: &mut VisualTestContext, url: &str| {
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.set_ai_provider_form_for_test("Gateway", protocol, url, "chat", "", cx)
            })
        });
        cx.run_until_parked();
        redraw(cx);
    };
    let address = server.base_url("/v1");
    update(cx, &address);
    assert!(cx.debug_bounds("settings.ai.reuse_key").is_some());
    for action in [
        "settings.ai.editor.test",
        "settings.ai.editor.fetch_models",
        "settings.ai.editor.save",
    ] {
        scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.editor.fetch_models");
        click(cx, action);
        assert!(
            cx.debug_bounds("settings.ai.editor.problem").is_some(),
            "{action} failed to request a decision"
        );
        assert!(
            cx.update(|_, app| view.read(app).ai_provider_test_state_for_test())
                .is_none()
        );
        assert_eq!(
            cx.update(|_, app| view
                .read(app)
                .ai_providers_book_for_test()
                .get(id)
                .unwrap()
                .base_url()
                .to_owned()),
            original
        );
    }
    assert!(server.recorded_requests().is_empty());
    activate_focused_button(cx);
    assert!(cx.debug_bounds("settings.ai.editor.problem").is_none());
    update(cx, &server.base_url("/new"));
    click(cx, "settings.ai.editor.save");
    assert!(
        cx.debug_bounds("settings.ai.editor.problem").is_some(),
        "the approval for /v1 cannot be reused"
    );
    click(cx, "settings.ai.reuse_key");
    click(cx, "settings.ai.editor.save");
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .get(id)
            .unwrap()
            .base_url()
            .to_owned()),
        server.base_url("/new")
    );
    assert!(server.recorded_requests().is_empty());
}
