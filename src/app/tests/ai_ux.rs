//! AI chat tests: transcript, code blocks, failures, the composer and the empty page.

use super::*;

#[gpui::test]
fn an_ai_reply_draws_markdown_with_each_code_block_once_and_copies_whole(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-markdown-reply");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let reply = "# Reload nginx\n\n- check the config with `nginx -t`\n- then **reload** it\n\n```sh\nnginx -t\n```\n\nIf it passes:\n\n```sh\nsystemctl reload nginx\n```\n";
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "How do I reload nginx?",
                cx,
            );
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::Assistant,
                reply,
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    // The text around the code is drawn as Markdown blocks, none of them carrying a
    // fence: the fences became the two code cards.
    let blocks = shellune_core::parse_markdown(reply);
    let mut text_blocks = 0;
    for (n, block) in blocks.iter().enumerate() {
        if let shellune_core::MdBlock::Code(_) = block {
            continue;
        }
        text_blocks += 1;
        let selector = &format!("ai.msg.1.md.{n}");
        assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        let text: String = match block {
            shellune_core::MdBlock::Heading { inlines, .. }
            | shellune_core::MdBlock::Paragraph(inlines)
            | shellune_core::MdBlock::Quote(inlines)
            | shellune_core::MdBlock::ListItem { inlines, .. } => inlines
                .iter()
                .map(shellune_core::MdInline::plain_text)
                .collect(),
            _ => String::new(),
        };
        assert!(
            !text.contains("```"),
            "no raw fence is drawn as text: {text:?}"
        );
    }
    assert_eq!(text_blocks, 4, "a heading, two list items and a paragraph");

    // Each code block is drawn once, in place, with its three buttons.
    let first = bounds_of(cx, "ai.msg.1.code_block.0");
    let between = bounds_of(cx, "ai.msg.1.md.4");
    let second = bounds_of(cx, "ai.msg.1.code_block.1");
    assert!(first.origin.y < between.origin.y && between.origin.y < second.origin.y);
    assert!(cx.debug_bounds("ai.msg.1.code_block.2").is_none());
    for index in 0..2 {
        for button in ["copy", "insert", "run"] {
            let selector = &format!("ai.msg.1.code.{button}.{index}");
            assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        }
    }
    assert!(
        cx.debug_bounds("ai.msg.1.insert.0").is_none(),
        "the old second copy of the code under the reply is gone"
    );

    // The user's words sit on the right, the reply on the left.
    let asked = bounds_of(cx, "ai.msg.0");
    let answered = bounds_of(cx, "ai.msg.1");
    assert!(asked.right() > answered.right() - px(1.0));
    assert!(asked.left() > answered.left());

    // Copying the message puts the whole original text on the clipboard.
    click(cx, "ai.msg.1.copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(reply.to_owned())
    );
}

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

#[gpui::test]
fn many_providers_share_one_drop_down_and_clearing_the_chat_asks_first(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-provider-dropdown");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let ids = seed_plain_ai_providers(
        &dir,
        &["Alpha", "Bravo", "Charlie", "Delta", "Echo"],
        "http://127.0.0.1:9/v1",
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.open_ai_panel(cx));
    });
    cx.run_until_parked();

    // Five providers: one trigger, no row of buttons.
    assert!(cx.debug_bounds("ai.provider.trigger").is_some());
    for index in 0..5 {
        let selector = &format!("ai.provider.pick.{index}");
        assert!(
            cx.debug_bounds(selector).is_none(),
            "{selector} waits in the list"
        );
    }
    let trigger = bounds_of(cx, "ai.provider.trigger");
    let toolbar = bounds_of(cx, "ai.toolbar");
    assert!(toolbar.size.height <= trigger.size.height * 2.0, "one line");
    // The model sits in the composer card's own bottom row, with attach and Send,
    // and every part of the panel stays inside the full-screen Chat workspace.
    let workspace = bounds_of(cx, "ai.fullscreen");
    let composer = bounds_of(cx, "ai.composer");
    for selector in ["ai.toolbar", "ai.composer", "ai.send"] {
        assert_inside_bounds(bounds_of(cx, selector), workspace, selector);
    }
    for selector in ["ai.provider.trigger", "ai.attach.trigger", "ai.send"] {
        assert_inside_bounds(bounds_of(cx, selector), toolbar, selector);
    }
    assert_inside_bounds(toolbar, composer, "ai.toolbar");
    assert!(
        trigger.size.width <= toolbar.size.width * 0.7 + px(1.0),
        "a long model name leaves attach and Send their room"
    );
    click(cx, "ai.provider.trigger");
    assert!(cx.debug_bounds("ai.model.heading").is_some());
    assert!(cx.debug_bounds("ai.model.manage").is_some());
    assert!(cx.debug_bounds("ai.provider.pick.3.detail").is_some());
    click(cx, "ai.provider.pick.3");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_active_provider_for_test()),
        Some(ids[3])
    );
    assert!(!cx.update(|_window, app| view.read(app).picker_open_for_test()));

    click(cx, "ai.provider.trigger");
    type_into(cx, "picker.search", "bravo");
    press_key(cx, "escape");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_active_provider_for_test()),
        Some(ids[3])
    );
    click(cx, "ai.provider.trigger");
    type_into(cx, "picker.search", "bravo");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_active_provider_for_test()),
        Some(ids[1])
    );

    // An empty conversation offers examples that fill the composer.
    assert!(cx.debug_bounds("ai.empty_chat").is_some());
    click(cx, "ai.example.1");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(
            crate::app::copy::ai_for(crate::app::copy::Locale::English)
                .example_two
                .to_owned()
        )
    );

    // Clearing asks first: Cancel keeps the history, Clear empties it.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "hello",
                cx,
            );
        });
    });
    cx.run_until_parked();
    click(cx, "ai.more");
    click(cx, "ai.clear_chat");
    assert!(cx.debug_bounds("ai.clear_confirm_bar").is_some());
    assert!(cx.update(|_window, app| view.read(app).ai_pending_clear_for_test()));
    click(cx, "ai.clear.cancel");
    // Drawn bounds outlive the element in the test window, so the state is read.
    assert!(!cx.update(|_window, app| view.read(app).ai_pending_clear_for_test()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"))
            .len(),
        1,
        "cancel keeps the conversation"
    );
    click(cx, "ai.more");
    click(cx, "ai.clear_chat");
    click(cx, "ai.clear.confirm");
    assert!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"))
            .is_empty()
    );
    assert!(cx.debug_bounds("ai.empty_chat").is_some());
}

/// A reply's code block names Copy, Insert and Run in words, keeps the saves in its
/// More menu, and a long line scrolls inside the block (R8). A note's code block keeps
/// its row of icons.
#[gpui::test]
fn ai_code_blocks_name_their_actions_keep_the_saves_in_more_and_long_lines_scroll(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-code-labeled");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    ai_with_replies(cx, &view, &[(User, "how?"), (Assistant, AI_CODE_REPLY)]);

    // Copy, Insert and Run carry their names, in one row of one height on the card.
    assert_eq!(
        crate::app::markdown::labeled_code_in_words_for_test("ai.msg.1", 0),
        Some(true),
        "the toolbar has room for text labels"
    );
    let copy = bounds_of(cx, "ai.msg.1.code.copy.0");
    let insert = bounds_of(cx, "ai.msg.1.code.insert.0");
    let run = bounds_of(cx, "ai.msg.1.code.run.0");
    let more = bounds_of(cx, "ai.msg.1.code.more.0");
    for (name, button) in [("insert", insert), ("run", run), ("more", more)] {
        assert!(
            (button.center().y - copy.center().y).abs() < px(0.5),
            "{name} sits in the row of copy"
        );
    }
    assert!((insert.size.height - copy.size.height).abs() < px(0.5));
    assert!(copy.right() <= insert.left() && insert.right() <= run.left());
    assert!(run.right() <= more.left(), "More ends the row");
    for (button, label) in [
        (copy, "ai.msg.1.code.copy.0.label"),
        (insert, "ai.msg.1.code.insert.0.label"),
        (run, "ai.msg.1.code.run.0.label"),
    ] {
        assert_inside_bounds(bounds_of(cx, label), button, label);
    }
    assert!(
        copy.size.width > copy.size.height,
        "a worded button is wider than an icon: {copy:?}"
    );
    let card = bounds_of(cx, "ai.msg.1.code_block.0");
    assert!(
        more.right() <= card.right() + px(0.5),
        "the buttons stay on the card"
    );
    let header = bounds_of(cx, "ai.msg.1.code.header.0");
    assert!(header.size.height <= copy.size.height + px(0.5), "one row");

    // The saves are not on the row: they wait in More.
    for selector in ["ai.msg.1.code.save_snippet.0", "ai.msg.1.code.save_note.0"] {
        assert!(
            cx.debug_bounds(selector).is_none(),
            "{selector} waits in More"
        );
    }
    click(cx, "ai.msg.1.code.more.0");
    let (_, rows) = cx
        .update(|_window, app| view.read(app).picker_drawn_for_test())
        .expect("the More menu is open");
    assert_eq!(
        rows,
        vec![
            "ai.msg.1.code.save_snippet.0".to_owned(),
            "ai.msg.1.code.save_note.0".to_owned()
        ]
    );
    let menu = bounds_of(cx, "ai.msg.1.code.save_snippet.0");
    assert!(
        menu.top() >= more.bottom() - px(0.5),
        "the menu hangs under More"
    );
    press_key(cx, "escape");
    assert!(!cx.update(|_window, app| view.read(app).picker_open_for_test()));

    // The dialog is not beside a terminal: Insert and Run stay in place, unavailable.
    let before = cx.update(|_window, app| view.read(app).toast_titles().len());
    click(cx, "ai.msg.1.code.run.0");
    click(cx, "ai.msg.1.code.insert.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).toast_titles().len()),
        before,
        "an unavailable Run or Insert does nothing"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_code_target_for_test(app)),
        None,
        "no terminal is named"
    );
    // Copy works and says so in place.
    click(cx, "ai.msg.1.code.copy.0");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(
            "systemctl reload nginx && journalctl -u nginx --since today --no-pager | tail -n 200 | grep -v healthcheck-probe-from-the-load-balancer"
                .to_owned()
        )
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).copied_feedback_for_test())
            .as_deref(),
        Some("ai.msg.1.code.copy.0")
    );
    // The long command is not wrapped and not cut: its block scrolls sideways.
    let room = crate::app::markdown::code_scroll_room_for_test("ai.msg.1", 0);
    assert!(room > 0.0, "the long line scrolls inside its block: {room}");
    let body = bounds_of(cx, "ai.msg.1.code.body.0");
    assert!(body.right() <= card.right() + px(0.5));

    // A code block drawn anywhere else - a note, the probe - keeps its square icons.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_markdown_probe_for_test("```sh\nnginx -t\n```\n", cx);
        });
    });
    cx.run_until_parked();
    let probe_copy = bounds_of(cx, "probe.code.copy.0");
    let probe_run = bounds_of(cx, "probe.code.run.0");
    assert!(
        (probe_copy.size.width - probe_copy.size.height).abs() < px(0.5),
        "a note's buttons stay square icons: {probe_copy:?}"
    );
    assert_eq!(probe_run.size, probe_copy.size);
    assert!(cx.debug_bounds("probe.code.copy.0.label").is_none());
    assert!(cx.debug_bounds("probe.code.more.0").is_none());
    assert_eq!(
        crate::app::markdown::labeled_code_in_words_for_test("probe", 0),
        None
    );
}

/// Insert and Run name the terminal they reach, Run warns about a destructive command
/// and, with no live terminal, both say why they are unavailable (R8).
#[test]
fn labeled_code_hints_name_the_terminal_or_say_why_not() {
    use crate::app::markdown::labeled_terminal_hints;
    let shared = crate::app::copy::shared_for(Locale::English);
    let (insert, run) = labeled_terminal_hints(true, Some("web"), false, Locale::English);
    assert_eq!(insert.as_ref(), "Insert into web (not run)");
    assert_eq!(run.as_ref(), "Run in web (asks before sending)");
    let (_, risky) = labeled_terminal_hints(true, Some("web"), true, Locale::English);
    assert!(
        risky.contains("web") && risky.starts_with("Caution"),
        "{risky}"
    );
    let (insert, run) = labeled_terminal_hints(true, Some("web"), false, Locale::Chinese);
    assert_eq!(insert.as_ref(), "插入到 web（不执行）");
    assert_eq!(run.as_ref(), "在 web 中运行（发送前确认）");
    // A live terminal without a name falls back to the plain hints.
    let (insert, run) = labeled_terminal_hints(true, Some("  "), false, Locale::English);
    assert_eq!(insert.as_ref(), shared.code_insert_hint);
    assert_eq!(run.as_ref(), shared.code_run_hint);
    // No live terminal: both say why, whatever the name.
    let (insert, run) = labeled_terminal_hints(false, Some("web"), true, Locale::English);
    assert_eq!(insert.as_ref(), shared.code_no_terminal);
    assert_eq!(run.as_ref(), shared.code_no_terminal);
}

/// Beside a live terminal, Insert and Run name its tab; the docked panel and full page
/// keep the language left, actions right, and stay on one row across widths/locales (R8).
#[gpui::test]
fn the_side_panel_and_page_code_toolbar_names_terminal_and_aligns_insets(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-side-code-labeled");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, AI_CODE_REPLY.to_owned()),
        ],
    );
    let session = cx
        .update(|_window, app| view.read(app).active_session())
        .expect("a live session");
    let tab = cx.update(|_window, app| view.read(app).tab_trusted_title_for_test(session));
    assert!(!tab.is_empty());
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_code_target_for_test(app)),
        Some(tab),
        "Insert and Run name the terminal's tab"
    );

    let mut seen_words = false;
    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_capture_locale(locale, cx);
            });
        });
        let row =
            cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height());
        let mut words_before = false;
        for width in [crate::app::view::SIDE_PANEL_MIN_WIDTH, 380.0, 480.0, 640.0] {
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_side_panel_width_for_test(width, cx)
                });
            });
            cx.run_until_parked();
            let what = format!("{locale:?} at a {width} panel");
            let panel = bounds_of(cx, "ai.side_panel");
            let header = bounds_of(cx, "ai.msg.1.code.header.0");
            assert!(header.size.height <= row + px(0.5), "{what}: one row");
            let words = assert_labeled_code_row_spans_its_insets(cx, &view, "ai.msg.1", &what);
            for selector in [
                "ai.msg.1.code.copy.0",
                "ai.msg.1.code.insert.0",
                "ai.msg.1.code.run.0",
                "ai.msg.1.code.more.0",
            ] {
                let button = bounds_of(cx, selector);
                assert_inside_horizontally(button, panel, &format!("{what}: {selector}"));
                assert_inside_horizontally(
                    button,
                    header,
                    &format!("{what}: {selector} in the row"),
                );
            }
            let run = bounds_of(cx, "ai.msg.1.code.run.0");
            if words {
                assert!(run.size.width > run.size.height, "{what}: Run in words");
                seen_words = true;
                words_before = true;
            } else {
                assert!(
                    !words_before,
                    "{what}: a wider panel never goes back to icons"
                );
                assert!((run.size.width - run.size.height).abs() < px(0.5));
            }
        }
    }
    assert!(seen_words, "a wide panel draws the words");

    // The full page aligns the language and actions in both locales.
    click(cx, "ai.side.expand");
    redraw(cx);
    for (locale, window) in [
        (Locale::English, design_window()),
        (Locale::Chinese, wide_representative_window()),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_capture_locale(locale, cx);
            });
        });
        cx.simulate_resize(window);
        cx.run_until_parked();
        let what = format!("full page {locale:?} {window:?}");
        assert_labeled_code_row_spans_its_insets(cx, &view, "ai.msg.1", &what);
    }
}

/// Where a reply's code row is too narrow for words, it draws icons on one line; both
/// icon and word forms keep language at the left inset and actions at the right inset (R8).
#[gpui::test]
fn a_reply_code_row_switches_between_icons_and_words_at_inset_edges(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-code-row-fallback");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let row = cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height());
    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.set_capture_locale(locale, cx));
        });
        let mut seen_icons = false;
        let mut seen_words = false;
        for width in [160.0, 220.0, 300.0, 380.0, 480.0, 640.0] {
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.show_labeled_markdown_probe_for_test(
                        "```a-long-language-name\nsystemctl reload nginx\n```\n",
                        width,
                        cx,
                    );
                });
            });
            cx.run_until_parked();
            let what = format!("{locale:?} {width} row");
            let probe = bounds_of(cx, "probe.markdown");
            let header = bounds_of(cx, "probe.code.header.0");
            assert!(header.size.height <= row + px(0.5), "{what}: one line");
            let words = assert_labeled_code_row_spans_its_insets(cx, &view, "probe", &what);
            let copy = bounds_of(cx, "probe.code.copy.0");
            let run = bounds_of(cx, "probe.code.run.0");
            let more = bounds_of(cx, "probe.code.more.0");
            assert!(copy.right() <= run.left() && run.right() <= more.left());
            assert_inside_horizontally(more, probe, &format!("{what}: More"));
            assert!((more.center().y - copy.center().y).abs() < px(0.5));
            if words {
                assert!(copy.size.width > copy.size.height, "{what}: words");
                seen_words = true;
            } else {
                assert!(!seen_words, "{what}: a wider row never goes back to icons");
                assert!((copy.size.width - copy.size.height).abs() < px(0.5));
                seen_icons = true;
            }
        }
        assert!(seen_icons, "{locale:?}: narrow row draws icons");
        assert!(seen_words, "{locale:?}: wide row draws words");
    }
}

/// The selectors of a labelled code row's language, actions and ends, by its prefix.
fn labeled_code_row_selectors(prefix: &str) -> [&'static str; 5] {
    match prefix {
        "ai.msg.1" => [
            "ai.msg.1.code.header.0",
            "ai.msg.1.code.lang.0",
            "ai.msg.1.code.copy.0",
            "ai.msg.1.code.more.0",
            "ai.msg.1.code.actions.0",
        ],
        "probe" => [
            "probe.code.header.0",
            "probe.code.lang.0",
            "probe.code.copy.0",
            "probe.code.more.0",
            "probe.code.actions.0",
        ],
        other => panic!("no labelled code row is drawn under {other}"),
    }
}

/// Asserts the labelled code row under `prefix` holds its language at the row's left
/// inset and ends its actions, More last, at the row's right inset; returns whether
/// the row is in words.
fn assert_labeled_code_row_spans_its_insets(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    prefix: &str,
    what: &str,
) -> bool {
    use crate::app::theme::spacing;
    let [header, lang, copy, more, actions] = labeled_code_row_selectors(prefix);
    let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    let header = bounds_of(cx, header);
    let lang = bounds_of(cx, lang);
    let copy = bounds_of(cx, copy);
    let more = bounds_of(cx, more);
    let actions = bounds_of(cx, actions);
    let words = crate::app::markdown::labeled_code_in_words_for_test(prefix, 0)
        .expect("the labelled row is drawn");
    let form = if words { "words" } else { "icons" };
    let right_edge = header.right() - metrics.scale(spacing::HALF);
    let left_edge = header.left() + metrics.scale(spacing::TIGHT);
    assert!(
        (more.right() - right_edge).abs() < px(0.5),
        "{what} ({form}): More ends at the row's right inset: more {more:?}, row {header:?}, actions {actions:?}, lang {lang:?}, copy {copy:?}"
    );
    assert!(
        (actions.right() - right_edge).abs() < px(0.5),
        "{what} ({form}): the actions end at the row's right inset: {actions:?}, row {header:?}"
    );
    assert!(
        (lang.left() - left_edge).abs() < px(0.5),
        "{what} ({form}): the language stays at the row's left inset: {lang:?}, row {header:?}"
    );
    assert!(
        lang.right() <= copy.left() + px(0.5),
        "{what} ({form}): the language is left of the actions: {lang:?}, copy {copy:?}"
    );
    assert!(
        copy.left() >= actions.left() - px(0.5),
        "{what} ({form}): Copy opens the actions"
    );
    words
}

#[gpui::test]
fn the_latest_reply_keeps_its_actions_and_earlier_messages_reveal_them_in_place(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-reply-actions-shown");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(
        cx,
        &view,
        &[
            (User, "one"),
            (Assistant, "First."),
            (User, "two"),
            (Assistant, "Second."),
        ],
    );
    let pinned = |cx: &mut VisualTestContext, idx| {
        cx.update(|_window, app| view.read(app).ai_reply_actions_pinned_for_test(idx))
    };
    assert!(
        pinned(cx, 3),
        "the latest reply offers actions without hovering"
    );
    let toolbar = bounds_of(cx, "ai.msg.1.actions");
    let earlier = bounds_of(cx, "ai.msg.1");
    let latest = bounds_of(cx, "ai.msg.3");
    assert_inside_bounds(toolbar, earlier, "earlier reply toolbar");
    assert!(toolbar.bottom() <= bounds_of(cx, "ai.msg.1.md.0").top() + px(0.5));
    assert!(
        bounds_of(cx, "ai.msg.3.actions").top()
            >= bounds_of(cx, "ai.msg.3.md.0").bottom() - px(0.5)
    );
    assert!(!pinned(cx, 1), "an earlier reply waits for the pointer");
    // A question's Edit and Copy wait for the pointer too (R7).
    assert!(!pinned(cx, 0), "the first question waits for the pointer");
    assert!(!pinned(cx, 2), "the last question waits for the pointer");
    // Every message keeps the room of its actions, shown or not, so nothing jumps.
    assert!(cx.debug_bounds("ai.msg.1.actions").is_some());
    assert!(cx.debug_bounds("ai.msg.3.actions").is_some());
    let question = bounds_of(cx, "ai.msg.2");
    let tools = bounds_of(cx, "ai.msg.2.actions");
    assert!(
        tools.right() <= question.left(),
        "the edit tools cover text: {tools:?} in {question:?}"
    );
    assert!((tools.center().y - question.center().y).abs() < px(1.0));
    assert!(
        latest.top() - question.bottom() < tools.size.height,
        "a hidden toolbar left an empty row"
    );
    assert!(cx.debug_bounds("ai.msg.0.actions").is_some());
    assert!(cx.debug_bounds("ai.msg.0.edit").is_some());
    assert!(cx.debug_bounds("ai.msg.1.edit").is_none());

    // A menu opened on an earlier reply keeps its row shown.
    click(cx, "ai.msg.1.more");
    assert!(pinned(cx, 1));
    press_key(cx, "escape");
    assert!(!pinned(cx, 1));

    // So does the keyboard: Shift+Tab reaches the transcript on the last reply, ↑
    // moves to the one before.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.focus_ai_prompt_for_test(window, cx));
    });
    cx.run_until_parked();
    press_key(cx, "shift-tab");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(3)
    );
    assert!(pinned(cx, 3), "the keyboard shows the last reply's actions");
    assert!(cx.debug_bounds("ai.msg.3.keyboard").is_some());
    // ↑ stops on the question before the reply: its Edit and Copy show (R7).
    press_key(cx, "up");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(2)
    );
    assert!(pinned(cx, 2), "the keyboard shows the question's actions");
    assert_eq!(question, bounds_of(cx, "ai.msg.2"));
    assert_eq!(tools, bounds_of(cx, "ai.msg.2.actions"));
    assert!(
        pinned(cx, 3),
        "the last reply stays usable as keys leave it"
    );
    assert!(cx.debug_bounds("ai.msg.2.keyboard").is_some());
    // Enter on a question opens its own menu: edit and resend, and copy.
    press_key(cx, "enter");
    let (_, rows) = cx
        .update(|_window, app| view.read(app).picker_drawn_for_test())
        .expect("the question's menu is open");
    assert_eq!(
        rows,
        vec![
            "ai.msg.2.menu.edit".to_owned(),
            "ai.msg.2.menu.copy".to_owned()
        ]
    );
    assert!(pinned(cx, 2));
    click(cx, "ai.msg.2.menu.copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("two".to_owned())
    );
    assert!(!cx.update(|_window, app| view.read(app).picker_open_for_test()));
    // The keys come back to the transcript and walk on to the earlier reply.
    press_key(cx, "up");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(1)
    );
    assert!(pinned(cx, 1));
    assert!(cx.debug_bounds("ai.msg.1.keyboard").is_some());
    // ↑ reaches the first question and stops there.
    press_key(cx, "up");
    press_key(cx, "up");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(0)
    );
    press_key(cx, "down");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(1)
    );
    // Tab goes back to the composer and the mark goes with the keys.
    press_key(cx, "tab");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        None
    );
    assert!(!pinned(cx, 1));
    assert!(
        pinned(cx, 3),
        "back at rest, the latest actions remain visible"
    );

    // The last reply's menu shows its row while open, like any other.
    click(cx, "ai.msg.3.more");
    assert!(pinned(cx, 3));
    press_key(cx, "escape");
    assert!(pinned(cx, 3));
    assert_eq!(toolbar, bounds_of(cx, "ai.msg.1.actions"));
    assert_eq!(earlier, bounds_of(cx, "ai.msg.1"));
    assert_eq!(latest, bounds_of(cx, "ai.msg.3"));
}

#[gpui::test]
fn a_transcript_scrolled_up_holds_its_position_marks_new_text_and_jumps_back(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-scroll-unread");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // An earlier conversation long enough that the transcript already overflows: the
    // scroll assertions then measure a real box from the first chunk on.
    let earlier = "An earlier answer about the same outage. ".repeat(30);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for _ in 0..3 {
                view.ai_push_history_for_test(
                    "global",
                    shellune_storage::AiMessageRole::Assistant,
                    &earlier,
                    cx,
                );
            }
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    // Ten slow chunks: the reply grows while the test scrolls, one chunk at a time.
    let line = "The answer keeps going with more detail about the failing service. ";
    let mut frames: Vec<shellune_ai::testing::SseFrame> =
        (0..10).map(|_| openai_chunk_frame(line)).collect();
    frames.push(shellune_ai::testing::SseFrame::immediate(
        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"model\":\"Local-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    ));
    frames.push(shellune_ai::testing::SseFrame::immediate(
        "data: [DONE]\n\n",
    ));
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::ZERO,
        frames,
        tail_delay: std::time::Duration::ZERO,
    });

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("what broke", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    cx.run_until_parked();

    // Sending brings the reader to the end, following the text as it arrives.
    let (offset, max, follow, unread) =
        cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(max > 1.0, "the transcript overflows: {max}");
    assert!(follow, "sending follows the end");
    assert!(!unread);
    assert!(
        (offset + max).abs() < 1.0,
        "following sits at the end: {offset} of {max}"
    );

    // The reader wheels up to the top: nothing below moves them again.
    wheel_ai_transcript(cx, 1000.0);
    let (offset, max_at_scroll, follow, unread) =
        cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert_eq!(offset, 0.0, "the transcript is at its top");
    assert!(!follow, "a scroll away from the end stops following");
    assert!(!unread, "nothing arrived unseen yet");

    // A later chunk leaves that position alone and says so.
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    let mut arrived = false;
    let mut seen = (0.0, 0.0, true, false, 0);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let (offset, max, follow, unread) =
            cx.update(|_window, app| view.read(app).ai_transcript_for_test());
        seen = (offset, max, follow, unread, seen.4 + 1);
        if max > max_at_scroll + 1.0 {
            assert_eq!(offset, 0.0, "new text does not move the reader: {offset}");
            assert!(!follow);
            assert!(unread, "the new text is marked unseen");
            arrived = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        arrived,
        "the reply kept streaming after the scroll: {seen:?} from {max_at_scroll}"
    );
    assert!(
        cx.debug_bounds("ai.transcript.jump").is_some(),
        "the way back to the newest text is shown"
    );

    // The affordance goes back down and follows again.
    click(cx, "ai.transcript.jump");
    let (offset, max, follow, unread) =
        cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(follow, "jumping back restores following");
    assert!(!unread, "seen text is no longer marked");
    assert!(
        (offset + max).abs() < 1.0,
        "the transcript is back at its end: {offset} of {max}"
    );

    // The rest of the reply lands once, in one message, with nothing repeated.
    wait_for_ai_stream(cx, &view);
    let messages = cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"));
    assert_eq!(
        messages.len(),
        5,
        "three earlier replies, one question, one reply"
    );
    assert_eq!(
        messages[4]
            .content
            .matches("The answer keeps going")
            .count(),
        10,
        "every chunk appears once: {}",
        messages[4].content
    );
    let (offset, max, follow, unread) =
        cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(follow && !unread);
    assert!((offset + max).abs() < 1.0);
}

#[gpui::test]
fn a_failure_and_its_retry_stay_with_the_conversation_that_asked(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-failure-switch");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, (first, asking), (second, other)) = two_ai_conversations(cx, &dir, &server);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                &other,
                shellune_storage::AiMessageRole::Assistant,
                "An earlier answer about the database.",
                cx,
            );
            view.set_ai_prompt_for_test("why is web slow", cx);
        });
    });
    cx.run_until_parked();

    // The asking conversation's reply streams slowly, then breaks.
    let mut frames: Vec<shellune_ai::testing::SseFrame> = (0..3)
        .map(|_| openai_chunk_frame("The pool is full. "))
        .collect();
    frames.push(shellune_ai::testing::SseFrame::delayed(
        std::time::Duration::from_millis(200),
        "data: {broken\n\n",
    ));
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::ZERO,
        frames,
        tail_delay: std::time::Duration::ZERO,
    });
    click(cx, "ai.send");
    wait_for_ai_stream_past(cx, &view, 0);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test()),
        (None, false, true),
        "the asking conversation offers Stop"
    );

    // Elsewhere there is no Stop for it; the banner says another chat is streaming
    // while this conversation keeps its own isolated draft (R4).
    show_remote_terminal(cx, &view, second);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test()),
        (None, false, false),
        "another conversation offers neither Stop nor Retry for it"
    );
    assert!(
        cx.debug_bounds("ai.streaming_elsewhere").is_some(),
        "the other conversation says a reply is streaming elsewhere"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_ai_prompt_for_test("db draft", cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("db draft".to_owned()),
        "the other conversation holds its own isolated draft"
    );

    // It fails while the other conversation is on screen: nothing of it shows here.
    wait_for_ai_stream(cx, &view);
    let (error, retryable) = cx.update(|_window, app| view.read(app).ai_retry_state_for_test());
    assert!(error.is_some() && retryable, "the failure is kept");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test()),
        (None, false, false),
        "the failure and its Retry are not shown in another conversation"
    );
    // Even a direct retry from here sends nothing and writes nothing here.
    cx.update(|_window, app| view.update(app, |view, cx| view.ai_retry_last(cx)));
    cx.run_until_parked();
    assert_eq!(server.recorded_requests().len(), 1, "no second request");
    let here = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&other));
    assert_eq!(here.len(), 1, "this conversation is unchanged");

    // Back in the asking conversation: its failure, and its Retry.
    show_remote_terminal(cx, &view, first);
    let (shown, can_retry, stop) =
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test());
    assert!(shown.is_some() && can_retry && !stop, "{shown:?}");
    assert!(cx.debug_bounds("ai.retry").is_some());
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Raise the pool size."],
    ));
    click(cx, "ai.retry");
    wait_for_ai_stream(cx, &view);
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[1].body.contains("why is web slow"));
    assert!(
        !recorded[1]
            .body
            .contains("An earlier answer about the database"),
        "Retry carries the asking conversation's history, not another's: {}",
        recorded[1].body
    );
    let here = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&other));
    assert_eq!(
        here.len(),
        1,
        "the other conversation still holds only its own"
    );
    assert!(
        here.iter()
            .all(|message| !message.content.contains("why is web slow"))
    );
    let there = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&asking));
    assert_eq!(
        there.last().map(|message| message.content.as_str()),
        Some("Raise the pool size."),
        "the retried reply lands where it was asked"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_retry_state_for_test()),
        (None, false)
    );
}

/// Main actions remain reachable with long content in both languages and themes.
#[gpui::test]
fn ai_mcp_and_notes_keep_actions_in_view_across_themes_and_locales(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-mcp-notes-themes");
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // MCP settings: the page scrolls down, so only its sides are measured.
    click(cx, "settings.category.mcp-server");
    check_themes_and_languages(
        &view,
        cx,
        "MCP settings",
        &[],
        &[
            "settings.card.mcp-server",
            "settings.mcp.status.label",
            "settings.mcp.enabled",
        ],
    );

    // A long note a client asks to create, unfolded.
    let body = (1..=120)
        .map(|step| {
            format!("Step {step}: check the nginx configuration and record the rollback point.")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (pending, _call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::CreateNote {
            title: "A long runbook title that has to wrap in the approval banner ".repeat(2),
            tags: vec!["nginx".to_owned(), "rollback".to_owned()],
            scope: "global".to_owned(),
            body,
        },
        120,
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_push_approval_for_test(pending, cx));
    });
    cx.run_until_parked();
    click(cx, "mcp.approval.expand");
    check_themes_and_languages(
        &view,
        cx,
        "MCP approval",
        &[
            "mcp.approval.banner",
            "mcp.approval.operation",
            "mcp.approval.footer",
            "mcp.approval.deny",
            "mcp.approval.approve",
        ],
        &[],
    );
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        0
    );

    // The AI dialog with a long Markdown reply and an unbroken code line.
    click(cx, "nav.hosts");
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    let conversation = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    let reply = format!(
        "# Where the 502 comes from\n\n{}\n\n```sh\ncurl -sS https://status.example.invalid/health?probe={}\n```\n",
        "Check the upstream first, then compare the gateway timeout with its latency. ".repeat(20),
        "x".repeat(300),
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                &conversation,
                shellune_storage::AiMessageRole::User,
                "Why does the gateway return 502?",
                cx,
            );
            view.ai_push_history_for_test(
                &conversation,
                shellune_storage::AiMessageRole::Assistant,
                &reply,
                cx,
            );
        });
    });
    cx.run_until_parked();
    check_themes_and_languages(
        &view,
        cx,
        "AI workspace",
        &[
            "ai.fullscreen",
            "ai.transcript",
            "ai.composer",
            "ai.input",
            "ai.send",
        ],
        &["ai.transcript.lines"],
    );
    click(cx, "nav.hosts");
    assert_eq!(destination_of(&view, cx), Destination::Hosts);

    // A new note with a long body in the notes dialog.
    cx.update(|_window, app| view.update(app, |view, cx| view.open_new_note_tool(cx)));
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_set_editor_body_for_test(
                &(1..=80)
                    .map(|step| format!("{step}. Check upstream pool {step} and record it."))
                    .collect::<Vec<_>>()
                    .join("\n"),
                cx,
            );
        });
    });
    cx.run_until_parked();
    check_themes_and_languages(
        &view,
        cx,
        "Note editor",
        &[
            "notes.editor.fields",
            "notes.editor.scope.trigger",
            "notes.editor.body",
            "notes.editor.save",
            "notes.editor.cancel",
        ],
        &[],
    );
}

#[gpui::test]
fn t5_ai_multi_thread_lifecycle_timestamps_context_pills_and_delete_confirm(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t5-ai-multi-thread");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    let note_id = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let note_id = view
                .notes_create_for_test(
                    "Nginx Runbook",
                    vec!["nginx".to_owned()],
                    shellune_core::NoteScope::Global,
                    "Check `nginx -t`.",
                    cx,
                )
                .expect("note");
            view.attach_note_to_ai(note_id, cx);
            note_id
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ai.thread_bar").is_some());
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        1
    );

    // Let the "Attached to AI" toast expire so it does not sit over the bottom-right Send button.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();

    // Send turn in first thread with an attached note chip -> records timestamp + context pill.
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Thread one answer."],
    ));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("First thread ask", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);

    let thread1 = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    let msgs1 = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&thread1));
    assert_eq!(msgs1.len(), 2);
    assert!(msgs1[0].created_unix > 0);
    assert_eq!(
        msgs1[0].context_labels,
        vec!["Note: Nginx Runbook".to_owned()]
    );
    assert!(cx.debug_bounds("ai.msg.0.time").is_some());
    assert!(cx.debug_bounds("ai.msg.0.ctx.0").is_some());

    // In full-screen AI with the Chrome sidebar visible, there is a single "+ New conversation"
    // action in the sidebar (no duplicate inline thread switcher or "+" in the canvas header, R4).
    assert!(cx.debug_bounds("ai.sidebar").is_some());
    assert!(cx.debug_bounds("ai.sidebar.new").is_some());
    assert!(cx.debug_bounds("ai.thread.new").is_none());
    assert!(cx.debug_bounds("ai.thread.trigger").is_none());

    // Create a second thread via the sidebar's + New conversation and send an independent prompt.
    click(cx, "ai.sidebar.new");
    let thread2 = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    assert_ne!(thread1, thread2, "New chat allocates a distinct thread id");
    assert!(cx.debug_bounds("ai.empty_chat").is_some());

    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Thread two answer."],
    ));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("Second thread ask", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);

    // Rename thread 2 inline and verify persistence.
    click(cx, "ai.more");
    click(cx, "ai.thread.rename");
    assert!(cx.debug_bounds("ai.thread.rename_bar").is_some());
    press_key(cx, "secondary-a");
    type_here(cx, "Database Investigation");
    click(cx, "ai.thread.rename.save");
    let threads = cx.update(|_window, app| view.read(app).ai_threads_for_current_scope_for_test());
    assert_eq!(threads.len(), 2);
    assert!(
        threads
            .iter()
            .any(|(id, title)| id == &thread2 && title.as_deref() == Some("Database Investigation")),
        "renamed title persisted: {threads:?}"
    );

    // Switch back to thread 1 via the Chrome conversation sidebar (two threads created
    // within the same second may share updated_unix, so select the sidebar row that lands
    // on thread1).
    let thread2_idx = threads
        .iter()
        .position(|(id, _)| id == &thread2)
        .expect("thread2 listed in dropdown");
    redraw(cx);
    for selector in ["ai.sidebar.item.0", "ai.sidebar.item.1"] {
        click(cx, selector);
        if cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()) == thread1 {
            break;
        }
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        thread1
    );

    // Collapse the sidebar and verify the chat canvas expands left and reveals the inline switcher.
    let bar_with_sidebar = bounds_of(cx, "ai.thread_bar");
    click(cx, "ai.fullscreen.sidebar.toggle");
    redraw(cx);
    let bar_collapsed = bounds_of(cx, "ai.thread_bar");
    assert!(
        bar_collapsed.left() + px(150.0) < bar_with_sidebar.left(),
        "collapsing sidebar expands chat sheet left: {bar_collapsed:?} vs {bar_with_sidebar:?}"
    );
    assert!(cx.debug_bounds("ai.thread.trigger").is_some());
    assert!(cx.debug_bounds("ai.thread.new").is_some());

    // Switch back to thread 2 via the collapsed-mode inline dropdown, then re-expand sidebar.
    click(cx, "ai.thread.trigger");
    click(cx, &format!("ai.thread.pick.{thread2_idx}"));
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        thread2
    );
    click(cx, "ai.fullscreen.sidebar.toggle");
    redraw(cx);
    assert!(
        bounds_of(cx, "ai.thread_bar").left() > bar_collapsed.left() + px(150.0),
        "re-expanding sidebar restores side-by-side chat sheet placement"
    );
    click(cx, "ai.more");
    click(cx, "ai.thread.delete");
    assert!(cx.debug_bounds("ai.thread.delete_confirm_bar").is_some());
    click(cx, "ai.thread.delete.cancel");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_threads_for_current_scope_for_test().len()),
        2
    );
    click(cx, "ai.more");
    click(cx, "ai.thread.delete");
    click(cx, "ai.thread.delete.confirm");
    let remaining =
        cx.update(|_window, app| view.read(app).ai_threads_for_current_scope_for_test());
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].0, thread1);
    let _ = note_id;
}

#[gpui::test]
fn t5_ai_regenerate_edit_resend_and_retry_without_duplicating(cx: &mut TestAppContext) {
    let dir = TempDir::new("t5-ai-retry-regen-edit");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.set_ai_prompt_for_test("check memory pressure", cx);
        });
    });
    cx.run_until_parked();

    // 1. Failing turn followed by Retry must NOT duplicate the user turn in history.
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 500,
        headers: Vec::new(),
        body: r#"{"error":{"message":"temporary upstream failure"}}"#.to_owned(),
    });
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);

    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Run `free -h`."],
    ));
    click(cx, "ai.retry");
    wait_for_ai_stream(cx, &view);

    let conv_id = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    let msgs = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert_eq!(
        msgs.len(),
        2,
        "Retry must reuse the failed user turn instead of duplicating it: {msgs:?}"
    );
    assert_eq!(msgs[0].role, shellune_storage::AiMessageRole::User);
    assert_eq!(msgs[0].content, "check memory pressure");
    assert_eq!(msgs[1].content, "Run `free -h`.");

    // 2. Regenerate replaces the completed assistant reply without duplicating the user turn.
    assert!(cx.debug_bounds("ai.msg.1.regenerate").is_some());
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Inspect `/proc/meminfo` and `vmstat 1`."],
    ));
    click(cx, "ai.msg.1.regenerate");
    wait_for_ai_stream(cx, &view);

    let msgs = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert_eq!(
        msgs.len(),
        2,
        "Regenerate keeps single user turn + new reply"
    );
    assert_eq!(msgs[0].content, "check memory pressure");
    assert_eq!(msgs[1].content, "Inspect `/proc/meminfo` and `vmstat 1`.");

    // 3. Edit & Resend loads the user turn into composer, Escape cancels, and resend truncates.
    assert!(cx.debug_bounds("ai.msg.0.edit").is_some());
    click(cx, "ai.msg.0.edit");
    assert!(cx.debug_bounds("ai.editing_banner").is_some());
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("check memory pressure".to_owned())
    );
    press_key(cx, "escape");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(String::new())
    );
    assert_eq!(destination_of(&view, cx), Destination::Ai);

    click(cx, "ai.msg.0.edit");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("check swap usage instead", cx);
        });
    });
    cx.run_until_parked();
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Run `swapon --show`."],
    ));
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);

    let msgs = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert_eq!(
        msgs.len(),
        2,
        "Edit & Resend replaces turn 0 and subsequent replies"
    );
    assert_eq!(msgs[0].content, "check swap usage instead");
    assert_eq!(msgs[1].content, "Run `swapon --show`.");
}

#[gpui::test]
fn t5_ai_grouped_attach_dedup_chip_preview_and_note_review_flow(cx: &mut TestAppContext) {
    let dir = TempDir::new("t5-ai-attach-notes-preview");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test(
                "Redis Failover Runbook",
                vec!["redis".to_owned(), "prod".to_owned()],
                shellune_core::NoteScope::Global,
                "Check `redis-cli info replication` before failover.",
                cx,
            )
            .expect("note 1");
            view.notes_create_for_test(
                "Nginx 502 Checklist",
                vec!["nginx".to_owned()],
                shellune_core::NoteScope::Global,
                "Check upstream socket.",
                cx,
            )
            .expect("note 2");
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::Assistant,
                "# Disk Cleanup\n\nRun `journalctl --vacuum-time=7d`.",
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    // Standalone modal mode (no active terminal): + Attach is grouped, searchable,
    // disables terminal items, and attaches searched Runbook notes.
    click(cx, "ai.attach.trigger");
    let (searchable, rows) = cx
        .update(|_window, app| view.read(app).picker_drawn_for_test())
        .expect("attach picker open");
    assert!(
        searchable,
        "+ Attach picker should always support searching notes"
    );
    assert!(rows.iter().any(|r| r == "ai.attach.selection"));
    assert!(rows.iter().any(|r| r == "ai.attach.host"));
    assert!(rows.iter().any(|r| r.starts_with("ai.attach.note.")));

    // Clicking disabled terminal item in standalone modal mode does NOT attach anything.
    click(cx, "ai.attach.selection");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        0
    );

    // Reopen + Attach so search input holds focus, search for Redis note, and attach it.
    press_key(cx, "escape");
    click(cx, "ai.attach.trigger");
    type_here(cx, "redis");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        1
    );

    // Attaching the exact same note again deduplicates (count stays 1).
    click(cx, "ai.attach.trigger");
    type_here(cx, "redis");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        1,
        "duplicate note attachment must be deduplicated"
    );

    // Clicking the chip opens the inline content/size preview card; Escape closes it.
    click(cx, "ai.chip.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_preview_chip_for_test()),
        Some(0)
    );
    assert!(cx.debug_bounds("ai.chip.preview_card").is_some());
    assert!(cx.debug_bounds("ai.chip.preview.size").is_some());
    press_key(cx, "escape");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_preview_chip_for_test()),
        None
    );
    assert_eq!(destination_of(&view, cx), Destination::Ai);

    // Save as note opens the pre-filled Note Editor for review before saving.
    let notes_before = cx.update(|_window, app| view.read(app).notes_book_for_test().len());
    click(cx, "ai.msg.0.more");
    click(cx, "ai.msg.0.save_edit");
    assert_eq!(destination_of(&view, cx), Destination::Notes);
    let (title, tags, body) = cx
        .update(|_window, app| view.read(app).notes_editor_values_for_test(app))
        .expect("Note Editor should be pre-filled for review");
    assert_eq!(title, "Disk Cleanup");
    assert_eq!(tags, "ai");
    assert!(body.contains("journalctl --vacuum-time=7d"));
    assert_eq!(
        cx.update(|_window, app| view.read(app).notes_book_for_test().len()),
        notes_before,
        "Save as note waits for user confirmation in the Note Editor"
    );
}

#[gpui::test]
fn chat_history_toggle_keeps_the_draft_and_example_input_usable(cx: &mut TestAppContext) {
    let dir = TempDir::new("chat-history-draft");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    click(cx, "nav.ai");
    assert!(cx.debug_bounds("ai.sidebar").is_some());
    click(cx, "ai.fullscreen.sidebar.toggle");
    assert!(cx.debug_bounds("ai.sidebar").is_none());
    click(cx, "ai.example.0");
    let draft = cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app).unwrap());
    assert!(!draft.is_empty());
    assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    click(cx, "ai.fullscreen.sidebar.toggle");
    assert!(cx.debug_bounds("ai.sidebar").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(draft)
    );
    click(cx, "ai.composer.input");
    assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
}

/// Consolidated protected-domain scenario covering: a_missing_provider_is_explained_instead_of_a_silent_send, retry_repeats_the_failed_turn_and_leaves_the_new_draft_alone, ai_provider_dirty_guard_covers_keyboard_steps, ai_provider_dirty_guard_covers_settings_search.
#[gpui::test]
fn r12_ai_missing_provider_retry_draft_preservation_and_provider_dirty_guards(
    cx: &mut TestAppContext,
) {
    // --- a_missing_provider_is_explained_instead_of_a_silent_send ---
    {
        let dir = TempDir::new("ai-no-provider");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
        cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("ai.no_providers").is_some(),
            "the panel says no provider is configured"
        );
        assert!(
            cx.debug_bounds("ai.open_settings").is_some(),
            "and offers the way to configure one"
        );
        assert!(
            cx.debug_bounds("ai.send").is_some(),
            "the composer stays reachable, with Send explaining why it is unavailable"
        );
        click(cx, "ai.send");
        assert!(
            cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"))
                .is_empty(),
            "nothing was sent or recorded"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).ai_retry_state_for_test()),
            (None, false),
            "no turn failed: there was none to send"
        );
    }
    close_test_windows(cx);
    // --- retry_repeats_the_failed_turn_and_leaves_the_new_draft_alone ---
    {
        let dir = TempDir::new("ai-retry-draft");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let server = shellune_ai::testing::MockAiServer::start();
        seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
        let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.open_ai_panel(cx);
                view.set_ai_prompt_for_test("first ask", cx);
            });
        });
        cx.run_until_parked();

        server.enqueue(shellune_ai::testing::MockResponse::Json {
            status: 500,
            headers: Vec::new(),
            body: r#"{"error":{"message":"upstream exploded"}}"#.to_owned(),
        });
        click(cx, "ai.send");
        wait_for_ai_stream(cx, &view);
        let (error, retryable) = cx.update(|_window, app| view.read(app).ai_retry_state_for_test());
        assert!(
            error.is_some() && retryable,
            "the failure is offered for retry"
        );

        // Words typed after the failure are not the words Retry sends, nor are they lost.
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_ai_prompt_for_test("second draft", cx)
            });
        });
        cx.run_until_parked();
        server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
            "Local-model",
            &["Try `df -h`."],
        ));
        click(cx, "ai.retry");
        wait_for_ai_stream(cx, &view);

        let recorded = server.recorded_requests();
        assert_eq!(recorded.len(), 2, "one request for the turn and one retry");
        assert!(
            recorded[1].body.contains("first ask"),
            "Retry sends the turn that failed: {}",
            recorded[1].body
        );
        assert!(
            !recorded[1].body.contains("second draft"),
            "Retry does not send the new draft: {}",
            recorded[1].body
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
            Some("second draft".to_owned()),
            "the composer keeps what was typed"
        );
        let messages =
            cx.update(|_window, app| view.read(app).ai_history_messages_for_test("global"));
        assert_eq!(
            messages.last().map(|message| message.content.as_str()),
            Some("Try `df -h`.")
        );
    }
    close_test_windows(cx);
    // --- ai_provider_dirty_guard_covers_keyboard_steps ---
    {
        let dir = TempDir::new("ai-provider-dirty-settings");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
        click(cx, "settings.category.workspace");
        click(cx, "settings.ai.add");
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_ai_provider_form_for_test(
                    "Dirty",
                    shellune_core::AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:11434/v1",
                    "local",
                    "",
                    cx,
                );
            });
        });

        click(cx, "settings.category.appearance");
        assert!(
            cx.debug_bounds("settings.ai.editor.discard_guard")
                .is_some()
        );
        click(cx, "settings.ai.editor.keep");
        assert_eq!(
            cx.update(|_window, app| view.read(app).settings_page_id().0),
            "workspace"
        );
        click(cx, "settings.category.appearance");
        click(cx, "settings.ai.editor.discard");
        assert_eq!(
            cx.update(|_window, app| view.read(app).settings_page_id().0),
            "appearance"
        );

        for (selector, expected_category) in [
            ("settings.category.terminal", "terminal"),
            ("settings.category.about", "about"),
        ] {
            click(cx, "settings.category.workspace");
            click(cx, "settings.ai.add");
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_ai_provider_form_for_test(
                        "Dirty",
                        shellune_core::AiProtocol::OpenAiCompatible,
                        "http://127.0.0.1:11434/v1",
                        "local",
                        "",
                        cx,
                    );
                });
            });
            click(cx, selector);
            assert!(
                cx.debug_bounds("settings.ai.editor.discard_guard")
                    .is_some()
            );
            click(cx, "settings.ai.editor.discard");
            assert_eq!(
                cx.update(|_window, app| view.read(app).settings_page_id().0),
                expected_category
            );
        }

        click(cx, "settings.category.workspace");
        click(cx, "settings.ai.add");
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_ai_provider_form_for_test(
                    "Dirty",
                    shellune_core::AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:11434/v1",
                    "local",
                    "",
                    cx,
                );
            });
        });
        let settings_focus = cx.update(|_window, app| {
            view.read(app)
                .destination_focus(Destination::Settings)
                .clone()
        });
        cx.update(|window, _app| window.focus(&settings_focus));
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings.ai.editor.discard_guard")
                .is_some()
        );
        click(cx, "settings.ai.editor.discard");
    }
    close_test_windows(cx);
    // --- ai_provider_dirty_guard_covers_settings_search ---
    {
        let dir = TempDir::new("ai-provider-dirty-search");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
        click(cx, "settings.category.workspace");
        click(cx, "settings.ai.add");
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_ai_provider_form_for_test(
                    "Dirty",
                    shellune_core::AiProtocol::OpenAiCompatible,
                    "http://127.0.0.1:11434/v1",
                    "local",
                    "",
                    cx,
                );
            });
        });
        click(cx, "settings.search.open");
        cx.simulate_input("modules");
        cx.run_until_parked();
        click(cx, "settings.search.result.modules");
        assert!(cx.debug_bounds("settings.search.results").is_none());
        assert!(
            cx.debug_bounds("settings.ai.editor.discard_guard")
                .is_some()
        );
        click(cx, "settings.ai.editor.discard");
        assert_eq!(
            cx.update(|_window, app| view.read(app).settings_page_id()),
            ("workspace", "modules")
        );
    }
}

/// Every kind of failure opens its notice with a short reason in both languages; none
/// repeats the provider's own message, which waits behind Details (R9).
#[test]
fn every_failure_kind_has_a_short_reason_without_the_raw_message() {
    use crate::app::ai::AiFailureKind;
    use shellune_ai::AiError;
    let secret = "sk-live-0123456789abcdef";
    let errors = [
        (
            AiError::Authentication {
                status: 401,
                message: format!("bad key {secret}"),
            },
            AiFailureKind::Auth,
        ),
        (
            AiError::RateLimited {
                status: 429,
                retry_after_secs: Some(30),
                message: secret.to_owned(),
            },
            AiFailureKind::RateLimited {
                retry_after: Some(30),
            },
        ),
        (
            AiError::RateLimited {
                status: 529,
                retry_after_secs: None,
                message: secret.to_owned(),
            },
            AiFailureKind::RateLimited { retry_after: None },
        ),
        (AiError::Timeout, AiFailureKind::Timeout),
        (
            AiError::Network {
                reason: secret.to_owned(),
            },
            AiFailureKind::Network,
        ),
        (
            AiError::Provider {
                status: 503,
                message: secret.to_owned(),
            },
            AiFailureKind::ServiceUnavailable { status: 503 },
        ),
        (
            AiError::Provider {
                status: 400,
                message: secret.to_owned(),
            },
            AiFailureKind::Provider { status: 400 },
        ),
        (
            AiError::Provider {
                status: 0,
                message: secret.to_owned(),
            },
            AiFailureKind::Provider { status: 0 },
        ),
        (
            AiError::InvalidResponse {
                reason: secret.to_owned(),
            },
            AiFailureKind::InvalidResponse,
        ),
        (
            AiError::InvalidConfig {
                reason: secret.to_owned(),
            },
            AiFailureKind::Config,
        ),
        (
            AiError::InsecureHttpNotConfirmed {
                host: "example.invalid".to_owned(),
            },
            AiFailureKind::Config,
        ),
        (AiError::EmptyRequest, AiFailureKind::Other),
    ];
    let mut english = std::collections::HashSet::new();
    for (error, kind) in errors {
        assert_eq!(AiFailureKind::of(&error), kind, "{error}");
        for locale in [Locale::English, Locale::Chinese] {
            let reason = kind.reason(locale);
            assert!(!reason.trim().is_empty(), "{kind:?}");
            assert!(!reason.contains(secret), "{kind:?}: {reason}");
            assert!(
                !reason.contains('{'),
                "{kind:?} fills its placeholders: {reason}"
            );
            assert!(reason.chars().count() <= 100, "{kind:?} is short: {reason}");
        }
        english.insert(kind.reason(Locale::English));
    }
    assert!(
        AiFailureKind::RateLimited {
            retry_after: Some(30)
        }
        .reason(Locale::English)
        .contains("30")
    );
    assert!(
        AiFailureKind::ServiceUnavailable { status: 503 }
            .reason(Locale::Chinese)
            .contains("503")
    );
    assert!(
        english.len() >= 10,
        "the kinds read differently: {english:?}"
    );
}

/// The token count's tooltip says whether the provider reported the usage or it is
/// estimated from the text, and the mode switch's tooltip names the mode in force and
/// tells the two modes apart (R10).
#[gpui::test]
fn the_token_count_and_the_mode_switch_explain_themselves(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-usage-mode-hints");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let ux = crate::app::copy::ai_ux::ai_ux_for(Locale::English);
    let strings = crate::app::copy::ai_for(Locale::English);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "how full is the disk?",
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ai.context.budget").is_none(),
        "far from the limit the composer shows no usage"
    );
    let (count, tip) = cx
        .update(|_window, app| view.read(app).ai_usage_for_test())
        .expect("a count is shown");
    assert!(count.starts_with('~'), "an estimate is marked: {count}");
    assert!(
        tip.starts_with("Estimated from the text") && tip.contains("no usage"),
        "{tip}"
    );

    // A reply whose provider reported its usage: the count is the reported one.
    let conversation = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut reply = shellune_storage::AiHistoryMessage::new(
                shellune_storage::AiMessageRole::Assistant,
                "About 80%.",
                crate::app::notes::now_unix(),
            );
            reply.usage = Some(shellune_storage::AiStoredUsage {
                input_units: 95_000,
                output_units: 1_000,
                total_units: 96_000,
            });
            view.ai_push_message_for_test(&conversation, reply, cx);
        });
    });
    cx.run_until_parked();
    let (count, tip) = cx
        .update(|_window, app| view.read(app).ai_usage_for_test())
        .expect("a count is shown");
    assert!(!count.starts_with('~'), "{count}");
    assert!(
        tip.starts_with("Reported by the provider") && tip.contains("96000"),
        "{tip}"
    );
    // 75% of the model's 128k window: the composer says so (R6).
    redraw(cx);
    assert!(cx.debug_bounds("ai.context.budget").is_some());
    assert!(cx.debug_bounds("ai.thread.usage").is_some());

    // The mode switch names the mode in force and says what both do.
    let tip = cx.update(|_window, app| view.read(app).ai_mode_tooltip_for_test());
    let assistant_first = tip.starts_with(&format!("Mode: {}.", strings.mode_assistant));
    let first_mode = if assistant_first {
        strings.mode_assistant
    } else {
        strings.mode_pure_chat
    };
    assert!(tip.starts_with(&format!("Mode: {first_mode}.")), "{tip}");
    assert_eq!(
        tip,
        crate::app::copy::fill(ux.mode_hint, &[("mode", first_mode)])
    );
    assert!(
        tip.contains("Pure Chat only talks") && tip.contains("approval"),
        "{tip}"
    );
    click(cx, "ai.mode.toggle");
    let switched = cx.update(|_window, app| view.read(app).ai_mode_tooltip_for_test());
    assert_ne!(switched, tip, "the tooltip follows the mode");
    let second_mode = if first_mode == strings.mode_assistant {
        strings.mode_pure_chat
    } else {
        strings.mode_assistant
    };
    assert!(
        switched.starts_with(&format!("Mode: {second_mode}.")),
        "{switched}"
    );
}

/// Rests the pointer on `selector` until its tooltip is drawn, and returns the words
/// the tooltip says.
fn ai_tooltip_of(cx: &mut VisualTestContext, selector: &'static str) -> Option<String> {
    hover(cx, selector);
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    crate::app::components::take_shown_tooltip()
}

/// A display-only terminal on screen with the AI docked beside it on an empty
/// conversation; the terminal ran `blocks` (R11).
fn ai_beside_blocks<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    base_url: &str,
    blocks: &[(&str, &str, &str)],
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(dir, &["Local"], base_url);
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::LocalShells);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_capture_session(LocalShell::new("sh", "sh"), b"", Some(window), cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("the terminal is on screen");
    feed_blocks(&pane, cx, blocks);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ai.side_panel").is_some(),
        "the AI is docked beside the terminal"
    );
    (view, cx)
}

/// Beside a terminal whose last command failed, the empty page suggests diagnosing it
/// and asking about the recent output. Each card attaches its context, puts a question
/// in the composer and gives it the keyboard, but sends nothing (R11).
#[gpui::test]
fn a_suggestion_beside_a_terminal_attaches_its_context_and_waits_for_send(cx: &mut TestAppContext) {
    use shellune_ai::ContextChip;
    let dir = TempDir::new("ai-suggest-attach");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx) = ai_beside_blocks(
        cx,
        &dir,
        &server.base_url("/v1"),
        &[
            ("cargo build", "Finished", "133;D;0"),
            (
                "cargo clippy --workspace",
                "error: one lint failed",
                "133;D;1",
            ),
        ],
    );
    let diagnose = bounds_of(cx, "ai.empty.diagnose_failed");
    let recent = bounds_of(cx, "ai.empty.recent_output");
    let example = bounds_of(cx, "ai.example.0");
    assert!(
        diagnose.bottom() <= recent.top() && recent.bottom() <= example.top(),
        "the terminal's suggestions come before the generic examples: \
         {diagnose:?} {recent:?} {example:?}"
    );
    assert!(
        cx.debug_bounds("ai.example.1").is_none(),
        "three suggestions at most"
    );
    let ux = crate::app::copy::ai_ux::ai_ux_for(Locale::English);
    let tip = ai_tooltip_of(cx, "ai.empty.diagnose_failed").unwrap_or_default();
    assert!(
        tip.starts_with("cargo clippy") && tip.ends_with(ux.empty_attach_hint),
        "the row names the command and says it attaches and does not send: {tip}"
    );
    let conversation = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());

    click(cx, "ai.empty.diagnose_failed");
    let chips = cx.update(|_window, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert!(
        chips.iter().any(|chip| matches!(
            chip,
            ContextChip::CommandBlock(block)
                if block.command.contains("cargo clippy") && block.exit_code == Some(1)
        )),
        "the failed command is attached: {chips:?}"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(
            crate::app::copy::ai_for(Locale::English)
                .diagnose_failed_prompt
                .to_owned()
        ),
        "the question is prepared in the composer"
    );
    assert!(
        cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "the composer has the keyboard, ready for Send"
    );
    assert!(server.recorded_requests().is_empty(), "nothing was sent");
    assert!(!cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()));
    assert!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conversation))
            .is_empty(),
        "no turn was recorded"
    );
    assert!(
        cx.debug_bounds("ai.empty_chat").is_some(),
        "the conversation is still empty"
    );

    // Something typed is never replaced: the output is attached beside the draft.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("my own words", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.empty.recent_output");
    let chips = cx.update(|_window, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert!(
        chips
            .iter()
            .any(|chip| matches!(chip, ContextChip::RecentTerminalOutput { .. })),
        "the recent output is attached: {chips:?}"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("my own words".to_owned())
    );

    // With the composer empty, the card prepares its own question.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_ai_prompt_for_test("", cx));
    });
    cx.run_until_parked();
    click(cx, "ai.empty.recent_output");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some(ux.recent_output_prompt.to_owned())
    );
    assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    assert!(server.recorded_requests().is_empty(), "nothing was sent");
    assert!(!cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()));
}

/// A conversation falls under the section of the local day it was last updated on:
/// the day turns at local midnight, today's and yesterday's sections are one day
/// each, the previous 7 days end a week back, and a section with nothing is left out
/// (R12).
#[test]
fn the_conversation_list_sections_by_local_day_and_leaves_empty_ones_out() {
    const DAY: u64 = 86_400;
    let sections = ShelluneView::ai_history_sections_for_test;
    // 2023-11-14 22:13:20 UTC is 06:13:20 on the 15th eight hours east.
    let now = 1_700_000_000;
    let east = 8 * 3600;
    // Local midnight of the 15th, eight hours east.
    let midnight = 1_699_977_600;
    let updated = [
        now,
        midnight,
        midnight - 1,
        midnight - DAY,
        midnight - DAY - 1,
        midnight - 5 * DAY - 1,
        midnight - 6 * DAY - 1,
        0,
    ];
    assert_eq!(
        sections(&updated, now, east),
        vec![
            ("today", 0..2),
            ("yesterday", 2..4),
            ("week", 4..6),
            ("earlier", 6..8),
        ]
    );
    // At UTC the same moments fall on other days: the zone decides.
    assert_eq!(
        sections(&[now, midnight - 1], now, 0),
        vec![("today", 0..2)],
        "both are on the 14th at UTC"
    );
    // A section with nothing in it is not drawn.
    assert_eq!(
        sections(&[now, midnight - 30 * DAY], now, east),
        vec![("today", 0..1), ("earlier", 1..2)]
    );
    // A time ahead of the clock reads as today; no conversation, no section.
    assert_eq!(sections(&[now + 2 * DAY], now, east), vec![("today", 0..1)]);
    assert!(sections(&[], now, east).is_empty());
}

/// The full-screen list is sectioned by date, newest first; a search's matches are
/// sectioned the same way; every scope filter says what it holds (R12).
#[gpui::test]
fn the_conversation_list_shows_date_sections_and_explains_its_filters(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::User;
    const DAY: u64 = 86_400;
    let dir = TempDir::new("ai-history-sections");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let now = crate::app::notes::now_unix();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for (id, text, at) in [
                ("global", "nginx returns 502", now),
                ("thread:yesterday", "rotate logs", now - DAY),
                ("thread:week", "exit code 137", now - 3 * DAY),
                ("thread:earlier", "nginx timer backup", now - 40 * DAY),
            ] {
                view.ai_push_history_at_for_test(id, User, text, at, cx);
            }
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ai.sidebar").is_some());

    // Each heading sits right above the first conversation of its section.
    let sections = [
        ("ai.sidebar.group.today", "ai.sidebar.item.0"),
        ("ai.sidebar.group.yesterday", "ai.sidebar.item.1"),
        ("ai.sidebar.group.week", "ai.sidebar.item.2"),
        ("ai.sidebar.group.earlier", "ai.sidebar.item.3"),
    ];
    let mut above = None;
    for (heading, first) in sections {
        let heading_box = bounds_of(cx, heading);
        let row = bounds_of(cx, first);
        assert!(
            heading_box.bottom() <= row.top() + px(0.5),
            "{heading} is above {first}: {heading_box:?} {row:?}"
        );
        if let Some(previous) = above {
            assert!(
                heading_box.top() + px(0.5) >= previous,
                "{heading} follows the section before it"
            );
        }
        above = Some(row.bottom());
    }

    let drawn = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).ai_sidebar_sections_for_test(app))
    };
    assert_eq!(
        drawn(cx),
        vec![
            ("today", 0..1),
            ("yesterday", 1..2),
            ("week", 2..3),
            ("earlier", 3..4),
        ]
    );

    // A search is sectioned too, and sections it empties are not drawn.
    type_into(cx, "ai.sidebar.search", "nginx");
    redraw(cx);
    assert_eq!(drawn(cx), vec![("today", 0..1), ("earlier", 1..2)]);
    let today = bounds_of(cx, "ai.sidebar.group.today");
    let earlier = bounds_of(cx, "ai.sidebar.group.earlier");
    let first = bounds_of(cx, "ai.sidebar.item.0");
    let second = bounds_of(cx, "ai.sidebar.item.1");
    assert!(
        today.bottom() <= first.top() + px(0.5)
            && first.bottom() <= earlier.top() + px(0.5)
            && earlier.bottom() <= second.top() + px(0.5),
        "the matches sit under their own headings: {today:?} {first:?} {earlier:?} {second:?}"
    );
    // A search without a match says so, draws no heading and offers nothing to start.
    type_into(cx, "ai.sidebar.search", "zzzz");
    redraw(cx);
    assert!(drawn(cx).is_empty());
    assert!(cx.debug_bounds("ai.sidebar.empty").is_some());
    assert!(cx.debug_bounds("ai.sidebar.empty.new").is_none());
    clear_field(cx, "ai.sidebar.search", 9);
    redraw(cx);
    assert_eq!(drawn(cx).len(), 4);

    // Every filter explains itself, each in its own words.
    let ux = crate::app::copy::ai_ux::ai_ux_for(Locale::English);
    let mut hints = Vec::new();
    for (selector, hint) in [
        ("ai.sidebar.scope.all", ux.scope_all_hint),
        ("ai.sidebar.scope.global", ux.scope_global_hint),
        ("ai.sidebar.scope.hosts", ux.scope_hosts_hint),
        ("ai.sidebar.scope.sessions", ux.scope_sessions_hint),
    ] {
        assert_eq!(
            ai_tooltip_of(cx, selector).as_deref(),
            Some(hint),
            "{selector}"
        );
        hints.push(hint);
    }
    hints.sort_unstable();
    hints.dedup();
    assert_eq!(hints.len(), 4);
}

/// Asserts that `selector` was drawn wholly inside the transcript's scroll viewport.
fn assert_in_transcript_viewport(cx: &mut VisualTestContext, selector: &str, what: &str) {
    let viewport = bounds_of(cx, "ai.transcript.lines");
    let inner = bounds_of(cx, selector);
    assert!(
        inner.size.height > px(0.0) && inner.size.width > px(0.0),
        "{what}: {selector} was measured with an empty box: {inner:?}"
    );
    assert!(
        inner.top() >= viewport.top() - px(0.5) && inner.bottom() <= viewport.bottom() + px(0.5),
        "{what}: {selector} is not inside the transcript's viewport: {inner:?} in {viewport:?}"
    );
}

#[gpui::test]
fn workspace_ux_model_picker_protects_drafts_and_distinguishes_duplicate_sources(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-duplicate-model");
    seed(
        &dir.store(),
        vec![stored_host("Alpha", "10.0.0.1", 22, "qa", None)],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let first = shellune_ai::testing::MockAiServer::start();
    let second = shellune_ai::testing::MockAiServer::start();
    let mut book = shellune_core::AiProviderBook::new();
    for server in [&first, &second] {
        book.create(
            "Gateway",
            shellune_core::AiProtocol::OpenAiCompatible,
            server.base_url("/v1"),
            "shared",
            false,
            false,
        )
        .unwrap();
    }
    shellune_storage::AiProviderStore::at(dir.path())
        .save(&book)
        .unwrap();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let _session = live_remote(cx, &view);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.set_ai_send_on_enter(true, cx);
            v.attach_selection_text_to_ai("attached bytes".to_owned(), cx);
            v.set_ai_prompt_for_test("unsent", cx);
        })
    });
    redraw(cx);
    let source = second
        .base_url("")
        .trim_end_matches('/')
        .split_once("://")
        .unwrap()
        .1
        .to_owned();
    press_key(cx, "tab");
    assert!(cx.debug_bounds("picker.search").is_some());
    type_here(cx, &source);
    press_key(cx, "enter");
    assert!(
        cx.update(|_, app| view.read(app).ai_model_tooltip_for_test().unwrap())
            .contains(&source)
    );
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            assert_eq!(v.ai_prompt_text_for_test(cx).as_deref(), Some("unsent"));
            assert_eq!(v.ai_context_len_for_test(), 1);
            assert!(!v.ai_is_streaming_for_test());
            v.set_ai_prompt_for_test("/explain", cx);
            v.focus_ai_prompt_for_test(window, cx);
        })
    });
    redraw(cx);
    press_key(cx, "alt-down");
    assert!(cx.update(|_, app| view.read(app).picker_open_for_test()));
    type_here(cx, &source);
    assert_eq!(
        cx.update(|_, app| view.read(app).picker_query_for_test(app)),
        Some(source.clone())
    );
    press_key(cx, "enter");
    assert!(!cx.update(|_, app| view.read(app).picker_open_for_test()));
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("/explain")
    );
    assert!(first.recorded_requests().is_empty() && second.recorded_requests().is_empty());
    second.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "shared",
        &["ok"],
    ));
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_ai_prompt_for_test("please inspect", cx);
            v.ai_send_prompt(cx);
        })
    });
    wait_for_ai_stream(cx, &view);
    assert!(first.recorded_requests().is_empty());
    assert_eq!(second.recorded_requests().len(), 1);
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_ai_prompt_for_test("restore draft", cx);
            v.attach_selection_text_to_ai("new attachment".to_owned(), cx);
            v.ai_start_edit_turn(0, window, cx);
        })
    });
    redraw(cx);
    click(cx, "session.sidebar.ai");
    click(cx, "session.sidebar.ai");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_cancel_edit_turn(cx);
            assert_eq!(
                v.ai_prompt_text_for_test(cx).as_deref(),
                Some("restore draft")
            );
            assert_eq!(v.ai_context_len_for_test(), 1);
        })
    });
}

fn assert_provider_action_visible(cx: &mut VisualTestContext, scroll: &str, button: &str) {
    let footer = bounds_of(cx, "settings.ai.editor.footer");
    assert_inside_bounds(bounds_of(cx, button), footer, button);
    assert!(
        footer.top() >= bounds_of(cx, scroll).bottom() - px(0.5),
        "provider footer covers a field"
    );
    let viewport = cx.update(|window, _| window.viewport_size());
    assert_fits_inside(footer, viewport, button);
}

fn activate_focused_button(cx: &mut VisualTestContext) {
    press_key(cx, "enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn workspace_ux_provider_settings_search_test_and_save_by_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-keyboard");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    redraw(cx);
    press_key(cx, "secondary-f");
    type_here(cx, "api key");
    activate_focused_button(cx);
    assert!(cx.debug_bounds("settings.ai.add").is_some());
    activate_focused_button(cx);
    assert!(cx.debug_bounds("settings.ai.editor").is_some());
    type_here(cx, "Loopback");
    press_key(cx, "tab");
    press_key(cx, "secondary-a");
    type_here(cx, &server.base_url("/v1"));
    press_key(cx, "tab");
    type_here(cx, "local-model");
    for expected in ["fetch", "api_key", "extra", "advanced", "test"] {
        press_key(cx, "tab");
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .ai_provider_focused_field_for_test(window, app)),
            Some(expected)
        );
    }
    redraw(cx);
    assert_provider_action_visible(cx, "settings.scroll", "settings.ai.editor.test");
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "local-model",
        &["ok"],
    ));
    activate_focused_button(cx);
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while std::time::Instant::now() < deadline
        && cx.debug_bounds("settings.ai.editor.test.ok").is_none()
    {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(server.recorded_requests().len(), 1);
    assert!(cx.debug_bounds("settings.ai.editor.test.ok").is_some());
    press_key(cx, "tab");
    press_key(cx, "tab");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .providers()
            .len()),
        1
    );
}

#[gpui::test]
fn workspace_ux_provider_discard_and_rules_have_keyboard_decisions(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-discard-keyboard");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    let search = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|window, app| {
            window.focus(view.read(app).destination_focus(Destination::Settings))
        });
        redraw(cx);
        press_key(cx, "secondary-f");
        type_here(cx, text);
        activate_focused_button(cx);
        activate_focused_button(cx);
    };
    search(cx, "api key");
    type_here(cx, "unsaved");
    for expected in [
        "base_url", "model", "fetch", "api_key", "extra", "advanced", "test", "cancel",
    ] {
        press_key(cx, "tab");
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .ai_provider_focused_field_for_test(window, app)),
            Some(expected)
        );
    }
    activate_focused_button(cx);
    redraw(cx);
    assert!(cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
    assert_provider_action_visible(cx, "settings.scroll", "settings.ai.editor.keep");
    activate_focused_button(cx);
    assert!(!cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_provider_editor_name_for_test(app))
            .as_deref(),
        Some("unsaved")
    );
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
    press_key(cx, "tab");
    activate_focused_button(cx);
    assert!(
        cx.update(|_, app| view.read(app).ai_provider_editor_id_for_test())
            .is_none()
    );
    assert!(cx.update(|_, app| {
        view.read(app)
            .ai_providers_book_for_test()
            .providers()
            .is_empty()
    }));
    for (input, key) in [("keep me", "tab"), (" unsaved", "shift-tab")] {
        search(cx, "slash");
        redraw(cx);
        assert!(
            cx.debug_bounds("settings.ai.global_rule.editor").is_some(),
            "{key} did not open"
        );
        type_here(cx, input);
        press_key(cx, key);
        redraw(cx);
        let selector = if key == "tab" {
            "settings.ai.global_rule.save"
        } else {
            "settings.ai.global_rule.cancel"
        };
        let button = bounds_of(cx, selector);
        let clip = bounds_of(cx, "settings.scroll");
        assert!(clip.contains(&button.center()), "{key} {button:?} {clip:?}");
        activate_focused_button(cx);
        redraw(cx);
        assert!(!cx.update(|_, app| view.read(app).ai_global_rule_open_for_test()));
        assert!(cx.debug_bounds("settings.ai.global_rule.edit").is_some());
        assert_eq!(
            cx.update(|_, app| view
                .read(app)
                .ai_providers_book_for_test()
                .global_system_prompt()
                .map(str::to_owned))
                .as_deref(),
            Some("keep me")
        );
    }
}

#[gpui::test]
fn workspace_ux_rule_entries_and_edits_by_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-rule-entry");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let hosts = seed(
        &dir.store(),
        vec![stored_host("home", "10.0.0.3", 22, "qa", None)],
    );
    let id = hosts.hosts()[0].id();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    redraw(cx);
    press_key(cx, "secondary-f");
    type_here(cx, "slash");
    activate_focused_button(cx);
    let tab_to = |cx: &mut VisualTestContext, selector: &'static str| {
        press_key(cx, "tab");
        redraw(cx);
        let target = bounds_of(cx, selector);
        let clip = bounds_of(cx, "settings.scroll");
        assert!(
            clip.contains(&target.center()),
            "{selector} {target:?} {clip:?}"
        );
    };
    tab_to(cx, "settings.ai.host_rule.add");
    activate_focused_button(cx);
    type_here(cx, "host only");
    tab_to(cx, "settings.ai.host_rule.save");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .host_system_prompt(id)
            .map(str::to_owned))
            .as_deref(),
        Some("host only")
    );
    tab_to(cx, "settings.ai.host_rule.edit.0");
    activate_focused_button(cx);
    type_here(cx, " modified");
    press_key(cx, "shift-tab");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .host_system_prompt(id)
            .map(str::to_owned))
            .as_deref(),
        Some("host only")
    );
    tab_to(cx, "settings.ai.host_rule.edit.0");
    tab_to(cx, "settings.ai.slash.add");
    activate_focused_button(cx);
    type_here(cx, "quick");
    press_key(cx, "tab");
    type_here(cx, "Quick");
    press_key(cx, "tab");
    type_here(cx, "Explain");
    tab_to(cx, "settings.ai.slash.save");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .slash_templates()
            .len()),
        1
    );
    tab_to(cx, "settings.ai.slash.edit.0");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app))
            .as_deref(),
        Some("quick")
    );
    press_key(cx, "shift-tab");
    activate_focused_button(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app)),
        None
    );
    tab_to(cx, "settings.ai.slash.edit.0");
}

#[gpui::test]
fn chat_manages_and_switches_five_thousand_models_without_losing_the_draft(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-model-catalog");
    seed(
        &dir.store(),
        vec![stored_host("Alpha", "10.0.0.1", 22, "qa", None)],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let id = seed_plain_ai_providers(&dir, &["Gateway"], &server.base_url("/v1"))[0];
    let store = shellune_storage::AiProviderStore::at(dir.path());
    let mut book = store.load().unwrap();
    book.set_provider_models(id, (1..5000).map(|i| format!("model-{i:04}")))
        .unwrap();
    store.save(&book).unwrap();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let _session = live_remote(cx, &view);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.attach_selection_text_to_ai("attached bytes".to_owned(), cx);
            v.set_ai_prompt_for_test("unsent", cx);
        })
    });
    redraw(cx);
    click(cx, "ai.provider.trigger");
    assert!(cx.debug_bounds("ai.provider.pick.0").is_some());
    assert!(cx.debug_bounds("ai.provider.pick.4999").is_none());
    click(cx, "ai.model.manage");
    assert!(cx.debug_bounds("ai.models.body").is_some());
    click(cx, "settings.ai.models.toggle");
    assert!(cx.debug_bounds("settings.ai.model.pick.4999").is_none());
    click(cx, "settings.ai.models.filter");
    type_here(cx, "4999");
    click(cx, "settings.ai.model.pick.0");
    click(cx, "settings.ai.models.toggle");
    scroll_wholly_into_view(cx, "ai.models.body", "settings.ai.editor.extra_input");
    click(cx, "settings.ai.editor.extra_input");
    type_here(cx, "extra-a, extra-b");
    assert_provider_action_visible(cx, "ai.models.body", "settings.ai.editor.save");
    click(cx, "settings.ai.editor.save");
    redraw(cx);
    let book = store.load().unwrap();
    let provider = book.get(id).unwrap();
    assert_eq!(provider.model(), "model-4999");
    assert_eq!(provider.all_models().len(), 5002);
    assert!(provider.has_model("Gateway-model"));
    assert!(cx.update(|_, app| view.read(app).picker_open_for_test()));
    type_here(cx, "extra-b");
    press_key(cx, "enter");
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(v.ai_model_tooltip_for_test().unwrap().contains("extra-b"));
        assert_eq!(v.ai_prompt_text_for_test(app).as_deref(), Some("unsent"));
        assert_eq!(v.ai_context_len_for_test(), 1);
    });
    click(cx, "ai.provider.trigger");
    click(cx, "ai.model.add");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_ai_provider_form_for_test(
                "Second",
                shellune_core::AiProtocol::OpenAiCompatible,
                &server.base_url("/v1"),
                "other-model",
                "",
                cx,
            )
        })
    });
    redraw(cx);
    assert_provider_action_visible(cx, "ai.models.body", "settings.ai.editor.save");
    click(cx, "settings.ai.editor.save");
    redraw(cx);
    assert_eq!(store.load().unwrap().providers().len(), 2);
    type_here(cx, "other-model");
    press_key(cx, "enter");
    assert!(
        cx.update(|_, app| view.read(app).ai_model_tooltip_for_test().unwrap())
            .contains("other-model")
    );
}

#[gpui::test]
fn model_discovery_bulk_selection_is_limited_to_matching_ids(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-model-discovery-bulk");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let id = seed_plain_ai_providers(&dir, &["Gateway"], &server.base_url("/v1"))[0];
    let data: Vec<_> = (0..5000)
        .map(|i| serde_json::json!({"id":format!("model-{i:04}")}))
        .collect();
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: serde_json::json!({"data":data}).to_string(),
    });
    let (_view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    click(cx, "settings.ai.editor.fetch_models");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while cx.debug_bounds("settings.ai.models.filter").is_none()
        && std::time::Instant::now() < deadline
    {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(cx.debug_bounds("settings.ai.model.pick.0").is_some());
    assert!(cx.debug_bounds("settings.ai.model.pick.4999").is_none());
    click(cx, "settings.ai.models.filter");
    type_here(cx, "model-49");
    click(cx, "settings.ai.models.all");
    click(cx, "settings.ai.model.toggle.0");
    click(cx, "settings.ai.models.toggle");
    assert_provider_action_visible(cx, "settings.scroll", "settings.ai.editor.save");
    click(cx, "settings.ai.editor.save");
    let book = shellune_storage::AiProviderStore::at(dir.path())
        .load()
        .unwrap();
    let provider = book.get(id).unwrap();
    assert_eq!(provider.models().len(), 99);
    assert!(provider.has_model("model-4999"));
    assert!(!provider.has_model("model-4900"));
    assert!(!provider.has_model("model-4899"));
    assert_eq!(provider.model(), "Gateway-model");
}

// ---------------------------------------------------------------------------
// AI panel polish: one head, flat replies, copy and recovery actions, named icon
// buttons, the composer's focus ring and narrow row, reply navigation and the move
// between the side panel and the full page (R4, R6).
// ---------------------------------------------------------------------------

/// A conversation of `count` messages, questions and replies in turn, each long
/// enough to wrap over a few lines.
fn ai_long_conversation(count: usize) -> Vec<(shellune_storage::AiMessageRole, String)> {
    use shellune_storage::AiMessageRole::{Assistant, User};
    (0..count)
        .map(|idx| {
            let role = if idx % 2 == 0 { User } else { Assistant };
            (
                role,
                format!("Message {idx}: {}", "the service restarts again ".repeat(6)),
            )
        })
        .collect()
}

/// The first message of `count` whose box reaches below the transcript's top edge.
fn ai_first_message_in_view(cx: &mut VisualTestContext, count: usize) -> usize {
    let viewport = bounds_of(cx, "ai.transcript.lines");
    (0..count)
        .find(|idx| {
            let selector = &format!("ai.msg.{idx}");
            cx.debug_bounds(selector)
                .is_some_and(|message| message.bottom() > viewport.top() + px(1.0))
        })
        .expect("a message is in view")
}

/// In the docked panel the conversation's row is the head (R6), the focused composer
/// draws its focus ring, and narrowing the panel folds mode/token count into tooltips (R4).
#[gpui::test]
fn the_side_panel_head_composer_focus_ring_and_narrow_folding(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-side-one-head");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, AI_CODE_REPLY.to_owned()),
        ],
    );
    let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    let head = bounds_of(cx, "ai.side_panel.head");
    assert!(
        head.size.height < metrics.control_height() * 2.0,
        "one row: {head:?}"
    );
    let panel = bounds_of(cx, "ai.side_panel");
    let input = bounds_of(cx, "ai.input");
    let inset = metrics.scale(theme::spacing::SNUG);
    assert!((input.left() - panel.left() - inset).abs() < px(1.0));
    assert!((panel.right() - input.right() - inset).abs() < px(1.5));

    // Focused composer shows its ring.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.focus_ai_prompt_for_test(window, cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.debug_bounds("ai.composer.focused").is_some());

    // Usual width shows the worded mode toggle; min width folds it.
    assert!(!cx.update(|_window, app| view.read(app).ai_composer_compact_for_test()));
    let wide_mode = bounds_of(cx, "ai.mode.toggle");
    assert!(wide_mode.size.width > metrics.compact_control_height() + px(4.0));

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_side_panel_width_for_test(crate::app::view::SIDE_PANEL_MIN_WIDTH, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).ai_composer_compact_for_test()));
    let narrow_mode = bounds_of(cx, "ai.mode.toggle");
    assert!(narrow_mode.size.width <= metrics.compact_control_height() + px(0.5));
    let panel = bounds_of(cx, "ai.side_panel");
    assert_inside_horizontally(bounds_of(cx, "ai.send"), panel, "Send stays in the panel");
    assert!(
        cx.update(|_window, app| view.read(app).ai_usage_for_test())
            .is_some()
    );
    let tooltip = cx
        .update(|_window, app| view.read(app).ai_model_tooltip_for_test())
        .expect("the model is named");
    let shown = ai_tooltip_of(cx, "ai.provider.trigger").unwrap_or_default();
    assert!(shown.starts_with(&tooltip) && shown.contains("token"));
}

/// An opened tool call copies its input and its result, each from its own button
/// named by its tooltip (R4).
#[gpui::test]
fn a_tool_call_copies_its_input_and_its_result(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-tool-copy");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "disk?",
                cx,
            );
            let mut reply = shellune_storage::AiHistoryMessage::new(
                shellune_storage::AiMessageRole::Assistant,
                "The disk is fine.",
                1,
            );
            reply
                .tool_records
                .push(shellune_storage::AiStoredToolRecord {
                    tool_name: "terminal_run".to_owned(),
                    target: Some("web".to_owned()),
                    status: "ok".to_owned(),
                    input_summary: Some("df -h /".to_owned()),
                    result_summary: Some("/dev/sda1 40G 12G 28G 30% /".to_owned()),
                    redacted: false,
                    duration_ms: Some(120),
                });
            view.ai_push_message_for_test("global", reply, cx);
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ai.msg.1.tool.0").is_some());
    assert!(
        cx.debug_bounds("ai.msg.1.tool.0.input.copy").is_none(),
        "a closed call shows its one-line summary only"
    );
    click(cx, "ai.msg.1.tool.0.toggle");
    let hit = cx.update(|_window, app| view.read(app).metrics_for_test().hit_target());
    for (selector, text, hint) in [
        ("ai.msg.1.tool.0.input.copy", "df -h /", "Copy input"),
        (
            "ai.msg.1.tool.0.result.copy",
            "/dev/sda1 40G 12G 28G 30% /",
            "Copy result",
        ),
    ] {
        let button = bounds_of(cx, selector);
        assert!(
            button.size.width >= hit - px(0.5) && button.size.height >= hit - px(0.5),
            "{selector} is a full hit target: {button:?}"
        );
        assert_eq!(ai_tooltip_of(cx, selector).as_deref(), Some(hint));
        click(cx, selector);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(text.to_owned()),
            "{selector} copies its text"
        );
    }
}

/// While a reply streams, a code block already written offers Copy; Insert and Run
/// wait for the finished reply (R4).
#[gpui::test]
fn a_streaming_code_block_can_be_copied_before_the_reply_ends(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-stream-code-copy");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let mut frames = vec![openai_chunk_frame("Check it:\\n\\n```sh\\nuptime\\n```\\n")];
    frames.extend((0..10).map(|_| openai_chunk_frame("More words. ")));
    frames.push(shellune_ai::testing::SseFrame::immediate(
        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"model\":\"Local-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    ));
    frames.push(shellune_ai::testing::SseFrame::immediate(
        "data: [DONE]\n\n",
    ));
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::ZERO,
        frames,
        tail_delay: std::time::Duration::ZERO,
    });
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.set_ai_prompt_for_test("load?", cx);
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream_past(cx, &view, "Check it:\n\n```sh\nuptime\n```\n".len() - 1);
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()),
        "the reply is still being written"
    );
    assert!(
        cx.debug_bounds("ai.stream.code.copy.0").is_some(),
        "the streamed code block offers Copy"
    );
    assert!(cx.debug_bounds("ai.stream.code.insert.0").is_none());
    assert!(cx.debug_bounds("ai.stream.code.run.0").is_none());
    click(cx, "ai.stream.code.copy.0");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("uptime".to_owned())
    );
    wait_for_ai_stream(cx, &view);
}

/// Unreadable provider and history files say so over the conversation with Retry,
/// which reads them again once they are fixed, and the providers' banner opens their
/// settings (R4).
#[gpui::test]
fn unreadable_ai_files_can_be_read_again_from_their_banners(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-storage-retry");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    std::fs::write(dir.path().join("ai_providers.json"), "{ not json").expect("write");
    std::fs::write(dir.path().join("ai_history.json"), "{ not json").expect("write");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    for selector in [
        "ai.providers_read_error",
        "ai.providers_read_error.retry",
        "ai.providers_read_error.settings",
        "ai.history_read_error",
        "ai.history_read_error.retry",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
    }
    assert!(cx.debug_bounds("ai.history_read_error.settings").is_none());

    let problems = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).ai_storage_problems_for_test())
    };
    assert_eq!(problems(cx), (true, true, false));
    // Still broken: the banner stays.
    click(cx, "ai.providers_read_error.retry");
    assert_eq!(problems(cx), (true, true, false));
    // The providers' banner leads to their settings.
    click(cx, "ai.providers_read_error.settings");
    assert_eq!(destination_of(&view, cx), Destination::Settings);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();

    // Fixed on disk: Retry reads it and the banner goes.
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    click(cx, "ai.providers_read_error.retry");
    assert_eq!(
        problems(cx),
        (false, true, false),
        "the providers read again"
    );
    assert_eq!(
        cx.update(|_window, app| view
            .read(app)
            .ai_providers_book_for_test()
            .providers()
            .len()),
        1
    );
    std::fs::remove_file(dir.path().join("ai_history.json")).expect("remove");
    click(cx, "ai.history_read_error.retry");
    assert_eq!(
        problems(cx),
        (false, false, false),
        "the history reads again"
    );
}

/// The find bar's close, a chip's remove and a chip preview's close are icon buttons
/// of the full hit target, each named by its tooltip (R4, R6).
#[gpui::test]
fn the_ai_icon_buttons_are_full_targets_named_by_their_tooltips(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-icon-buttons");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(cx, &view, &[(User, "one"), (Assistant, "First.")]);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_selection_text_to_ai("journalctl -u nginx".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    let hit = cx.update(|_window, app| view.read(app).metrics_for_test().hit_target());
    let full = |cx: &mut VisualTestContext, selector: &'static str| {
        let button = bounds_of(cx, selector);
        assert!(
            button.size.width >= hit - px(0.5) && button.size.height >= hit - px(0.5),
            "{selector} is a full hit target: {button:?}"
        );
    };

    full(cx, "ai.chip.remove.0");
    let remove = ai_tooltip_of(cx, "ai.chip.remove.0").expect("the remove button is named");
    assert!(remove.starts_with("Remove "), "{remove}");
    click(cx, "ai.chip.0");
    full(cx, "ai.chip.preview.close");
    assert_eq!(
        ai_tooltip_of(cx, "ai.chip.preview.close").as_deref(),
        Some("Close preview")
    );
    click(cx, "ai.chip.preview.close");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_preview_chip_for_test()),
        None,
        "the preview is closed"
    );
    click(cx, "ai.chip.remove.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        0,
        "the chip is removed"
    );

    full(cx, "ai.fullscreen.find");
    assert!(
        ai_tooltip_of(cx, "ai.fullscreen.find")
            .is_some_and(|hint| hint.starts_with("Find in chat") && hint.ends_with('F'))
    );
    click(cx, "ai.fullscreen.find");
    full(cx, "ai.find_bar.close");
    assert_eq!(
        ai_tooltip_of(cx, "ai.find_bar.close").as_deref(),
        Some("Close find")
    );
    click(cx, "ai.find_bar.close");
    assert!(
        !cx.update(|_window, app| view.read(app).ai_in_chat_find_open_for_test()),
        "the find bar is closed"
    );
    assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
}

/// ↑ and ↓ in the transcript bring the message they reach into view in the docked panel
/// and on the expanded full page alike (R4).
#[gpui::test]
fn reply_navigation_scrolls_to_the_message_in_side_panel_and_full_page(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-nav-both");
    let (view, cx) = ai_side_panel_with(cx, &dir, &ai_long_conversation(12));
    ai_walk_replies_into_view(cx, &view);

    click(cx, "ai.side.expand");
    redraw(cx);
    assert_eq!(destination_of(&view, cx), Destination::Ai);
    ai_walk_replies_into_view(cx, &view);
}

/// Walks the 12 messages on screen with ↑/↓ from the last reply and checks each one
/// reached is wholly in the transcript's view.
fn ai_walk_replies_into_view(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|window, app| {
        view.update(app, |view, cx| view.focus_ai_prompt_for_test(window, cx));
    });
    cx.run_until_parked();
    press_key(cx, "shift-tab");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(11)
    );
    for _ in 0..9 {
        press_key(cx, "up");
    }
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(2)
    );
    assert_in_transcript_viewport(cx, "ai.msg.2", "after ↑ to message 2");
    for _ in 0..6 {
        press_key(cx, "down");
    }
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(8)
    );
    assert_in_transcript_viewport(cx, "ai.msg.8", "after ↓ to message 8");
    for _ in 0..3 {
        press_key(cx, "down");
    }
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_keyboard_reply_for_test()),
        Some(11)
    );
}

/// Expanding the docked panel to the full page and docking it back keeps the same
/// conversation, its draft and the reader's place; a conversation chosen on the full
/// page from another scope is the one docked back (R4).
#[gpui::test]
fn expanding_and_docking_keeps_the_conversation_draft_and_place(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-expand-dock");
    let (view, cx) = ai_side_panel_with(cx, &dir, &ai_long_conversation(16));
    let conversation = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("draft that must survive", cx);
            view.ai_scroll_transcript_for_test(900.0);
            cx.notify();
        });
    });
    cx.run_until_parked();
    redraw(cx);
    let (_, _, follow, _) = cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(!follow, "the reader scrolled away from the end");
    let top = ai_first_message_in_view(cx, 16);
    assert!(top > 0 && top < 12, "the reader is mid-conversation: {top}");

    // No extra frame is forced here: the move itself asks for the frame that puts the
    // message exactly at the top, so the first scroll afterwards is never swallowed.
    click(cx, "ai.side.expand");
    assert!(
        !cx.update(|_window, app| view.read(app).ai_place_pending_for_test()),
        "the full page settles its placement without waiting for input"
    );
    assert_eq!(destination_of(&view, cx), Destination::Ai);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        conversation
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("draft that must survive".to_owned())
    );
    assert_eq!(
        ai_first_message_in_view(cx, 16),
        top,
        "the full page opens where the panel was"
    );

    click(cx, "ai.fullscreen.dock");
    assert!(
        !cx.update(|_window, app| view.read(app).ai_place_pending_for_test()),
        "the panel settles its placement without waiting for input"
    );
    assert!(cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        conversation
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("draft that must survive".to_owned())
    );
    assert_eq!(
        ai_first_message_in_view(cx, 16),
        top,
        "the panel opens where the page was"
    );

    // A reader following the end stays at the end across the move.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_scroll_transcript_for_test(1_000_000.0);
            cx.notify();
        });
    });
    redraw(cx);
    click(cx, "ai.side.expand");
    redraw(cx);
    let (offset, max, follow, _) =
        cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(follow, "the reader at the end still follows it");
    assert!(
        (offset + max).abs() < 1.0,
        "the full page opens at the end: {offset} of {max}"
    );

    // A conversation chosen on the page from another scope docks back with it.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "a global question",
                cx,
            );
            view.ai_select_thread("global".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        "global"
    );
    click(cx, "ai.fullscreen.dock");
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        "global",
        "docking continues the conversation on the page"
    );
}

/// R8 & R10: AI composer displays live External MCP status with quick session toggle
/// and crashed-server Reconnect popover, explicit `+ Terminal` / `+ Last error`
/// quick-attach chips (redacted & previewed, zero implicit scrollback), and
/// `Summarize & compact` recovery at the 20-turn cutoff preserving transcript on failure.
#[gpui::test]
async fn t6_ai_composer_external_mcp_status_explicit_quick_attach_and_history_summarize_compact(
    cx: &mut TestAppContext,
) {
    use shellune_mcp::ExternalMcpTool;
    use shellune_storage::{ExternalMcpServerConfig, ExternalMcpTransport};

    let (view, cx) = remote_view(cx);
    let session_id = live_remote(cx, &view);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // Seed an active terminal with output & a failed OSC 133 command block (contains a secret).
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            if let Some(pane) = view.pane_of(session_id).cloned() {
                pane.update(cx, |pane, cx| {
                    pane.feed_for_test(
                        b"\x1b]133;A\x07$ \x1b]133;B\x07curl -H 'Authorization: Bearer sk-secret-12345' https://api.local\r\n\x1b]133;C\x07502 Bad Gateway token=supersecret999\r\n\x1b]133;D;22\x07\x1b]133;A\x07$ \x1b]133;B\x07",
                        cx,
                    );
                });
            }
        });
    });
    cx.run_until_parked();

    // One connected service with one allowed and one blocked tool, and one that crashed.
    let mut srv_ok = ExternalMcpServerConfig::new(
        "Ops MCP",
        ExternalMcpTransport::Stdio {
            command: "ops-mcp".to_owned(),
            args: Vec::new(),
            cwd: None,
            env_keys: Vec::new(),
        },
    );
    srv_ok.enabled = true;
    srv_ok.set_tool_grant(
        "publish_page",
        Some(shellune_core::tool_policy::ExternalMcpGrant::Never),
    );
    let srv_ok_id = srv_ok.id;
    let mut srv_err = ExternalMcpServerConfig::new(
        "Crashed MCP",
        ExternalMcpTransport::Stdio {
            command: "broken-mcp".to_owned(),
            args: Vec::new(),
            cwd: None,
            env_keys: Vec::new(),
        },
    );
    srv_err.enabled = true;
    let srv_err_id = srv_err.id;

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let _ = view.ext_mcp_upsert_server_for_test(srv_ok, None, cx);
            let _ = view.ext_mcp_upsert_server_for_test(srv_err, None, cx);
            view.ext_mcp_set_status_for_test(
                srv_ok_id,
                crate::app::mcp_client::ExternalMcpServerStatus::Connected {
                    server_info: shellune_mcp::ExternalMcpServerInfo {
                        protocol_version: "2025-03-26".to_owned(),
                        server_name: Some("ops-mcp".to_owned()),
                        server_version: Some("1.0.0".to_owned()),
                        session_id: None,
                        supports_tools: true,
                    },
                    tools: vec![
                        ExternalMcpTool {
                            name: "query_metrics".to_owned(),
                            description: "Query metrics".to_owned(),
                            input_schema: serde_json::json!({"type": "object"}),
                            read_only_hint: Some(true),
                            destructive_hint: Some(false),
                        },
                        ExternalMcpTool {
                            name: "publish_page".to_owned(),
                            description: "Publish".to_owned(),
                            input_schema: serde_json::json!({"type":"object"}),
                            read_only_hint: Some(false),
                            destructive_hint: None,
                        },
                    ],
                },
                cx,
            );
            view.ext_mcp_set_status_for_test(
                srv_err_id,
                crate::app::mcp_client::ExternalMcpServerStatus::Error {
                    message: "process exited with code 1".to_owned(),
                    stderr: Some("fatal".to_owned()),
                },
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);

    // R10 zero implicit scrollback: opening AI attaches ZERO chips automatically!
    assert!(
        cx.update(|_window, app| view.read(app).ai_context_for_test().chips().is_empty()),
        "R10: AI must never implicitly scrape terminal scrollback"
    );

    // 1. External MCP problem mark + popover + quick session toggle + crashed-server Reconnect.
    assert!(
        cx.debug_bounds("ai.ext_mcp.pill").is_none(),
        "pure chat uses no server, so none is a problem"
    );
    assert!(cx.update(|_window, app| {
        view.read(app)
            .ai_tool_specs_for_mode(true)
            .iter()
            .any(|t| t.name.contains("query_metrics"))
    }));
    let tool_count = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_available_external_tools_for_test())
    };
    assert_eq!(tool_count(cx), 0, "pure chat has no tools");
    cx.update(|_, app| view.update(app, |view, cx| view.ai_set_assistant_mode(true, cx)));
    redraw(cx);
    assert_eq!(tool_count(cx), 1, "count only tools the model can call");
    click(cx, "ai.ext_mcp.pill");
    redraw(cx);
    assert!(cx.debug_bounds("ai.ext_mcp.popover").is_some());
    click(cx, "ai.ext_mcp.server.toggle.0");
    assert_eq!(tool_count(cx), 0);
    click(cx, "ai.ext_mcp.server.toggle.0");
    assert_eq!(tool_count(cx), 1);
    assert!(
        cx.debug_bounds("ai.ext_mcp.server.reconnect.1").is_some(),
        "crashed server offers 1-click Reconnect inside popover"
    );
    assert!(cx.update(|_window, app| view.read(app).ai_ext_mcp_session_enabled_for_test()));
    click(cx, "ai.ext_mcp.session_toggle");
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).ai_ext_mcp_session_enabled_for_test()));
    assert_eq!(tool_count(cx), 0);
    assert!(cx.debug_bounds("ai.ext_mcp.server.toggle.0").is_none());
    assert!(
        !cx.update(|_window, app| {
            view.read(app)
                .ai_tool_specs_for_mode(true)
                .iter()
                .any(|t| t.name.contains("query_metrics"))
        }),
        "session toggle disables external MCP tools for this chat"
    );
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("ai.ext_mcp.pill").is_none());
    // Without a problem the servers are in the conversation's menu.
    click(cx, "ai.more");
    click(cx, "ai.more.external");
    assert!(cx.debug_bounds("ai.ext_mcp.popover").is_some());
    press_key(cx, "escape");
    redraw(cx);

    // 2. Recent output and the failed command, attached from the menu (redacted & previewable).
    for source in ["ai.attach.recent_output", "ai.block.pick.0"] {
        click(cx, "ai.attach.trigger");
        click(cx, source);
    }
    redraw(cx);
    let chips = cx.update(|_window, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert_eq!(chips.len(), 2, "explicit clicks attached both chips");
    assert!(chips.iter().all(|c| !c.is_unredacted()));

    // 3. Summarize & compact at the 20-turn cutoff:
    // Expand AI to full screen and seed 24 turns so `ai.history_cutoff` and
    // `ai.history_cutoff.compact` sit cleanly inside the visible transcript viewport.
    click(cx, "ai.side.expand");
    redraw(cx);
    let conv_id = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for i in 0..12 {
                view.ai_push_history_for_test(
                    &conv_id,
                    shellune_storage::AiMessageRole::User,
                    &format!("Q{i}"),
                    cx,
                );
                view.ai_push_history_for_test(
                    &conv_id,
                    shellune_storage::AiMessageRole::Assistant,
                    &format!("A{i}"),
                    cx,
                );
            }
            view.ai_scroll_transcript_for_test(0.0);
            cx.notify();
        });
    });
    redraw(cx);
    // Scroll after layout has measured the newly added transcript. The
    // starting position may be either end when the panel was just expanded.
    scroll_wholly_into_view(cx, "ai.transcript.lines", "ai.history_cutoff.compact");
    assert_in_transcript_viewport(cx, "ai.history_cutoff.compact", "summarize");
    assert!(cx.debug_bounds("ai.history_cutoff").is_some());
    assert!(cx.debug_bounds("ai.history_cutoff.compact").is_some());

    // Failure case: original 24-message transcript stays 100% intact and failure toast shows.
    cx.update(|_window, app| {
        view.update(app, |view, _| {
            view.set_ai_compact_mock_result_for_test(Some(Err("provider timeout".to_owned())));
        });
    });
    click(cx, "ai.history_cutoff.compact");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id).len()),
        24,
        "failed summarization must preserve original transcript completely intact"
    );
    assert!(
        cx.update(|_window, app| {
            view.read(app)
                .toast_titles()
                .iter()
                .any(|t| t.contains("provider timeout"))
        }),
        "failure toast should report the summarization error"
    );

    // Success case: older turns compact into a summary + recent tail (<= 20 turns).
    cx.update(|_window, app| {
        view.update(app, |view, _| {
            view.set_ai_compact_mock_result_for_test(Some(Ok(
                "- Investigated 502 error on api.local\n- Restarted upstream".to_owned(),
            )));
        });
    });
    click(cx, "ai.history_cutoff.compact");
    redraw(cx);
    let compacted = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert!(
        compacted.len() < 24 && compacted.len() <= 12,
        "successful compaction replaces older turns with summary + recent tail, got {}",
        compacted.len()
    );
    assert_eq!(
        compacted[0].role,
        shellune_storage::AiMessageRole::User,
        "compacted history must start with a User turn (Anthropic Messages API compatibility)"
    );
    for pair in compacted.windows(2) {
        assert_ne!(
            pair[0].role, pair[1].role,
            "compacted history must strictly alternate User/Assistant roles"
        );
    }
}

/// R8 & R10 (T6-A2 regression):
/// 1. `Summarize & compact` preserves strict User/Assistant alternation starting with User
///    on odd-length transcripts too, blocks sending while `ai_compact_busy` is active, and
///    bails out of `ai_apply_compacted_summary` if streaming started concurrently.
/// 2. `ai_prepare_external_mcp_tool` enforces both `ai_ext_mcp_session_disabled` and
///    `ai_ext_mcp_muted_servers`, returning `policy_denied` even for `AlwaysAllow` servers.
#[gpui::test]
async fn t6_a2_ai_compact_odd_alternation_send_block_and_ext_mcp_mute_enforcement(
    cx: &mut TestAppContext,
) {
    use shellune_core::tool_policy::ExternalMcpGrant;
    use shellune_mcp::ExternalMcpTool;
    use shellune_storage::{AiMessageRole, ExternalMcpServerConfig, ExternalMcpTransport};

    let (view, cx) = remote_view(cx);
    let _session = live_remote(cx, &view);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let mut srv = ExternalMcpServerConfig::new(
        "Ops MCP",
        ExternalMcpTransport::Stdio {
            command: "ops-mcp".to_owned(),
            args: Vec::new(),
            cwd: None,
            env_keys: Vec::new(),
        },
    );
    srv.enabled = true;
    srv.default_grant = ExternalMcpGrant::Always;
    let srv_id = srv.id;

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let _ = view.ext_mcp_upsert_server_for_test(srv, None, cx);
            view.ext_mcp_set_status_for_test(
                srv_id,
                crate::app::mcp_client::ExternalMcpServerStatus::Connected {
                    server_info: shellune_mcp::ExternalMcpServerInfo {
                        protocol_version: "2025-03-26".to_owned(),
                        server_name: Some("ops-mcp".to_owned()),
                        server_version: Some("1.0.0".to_owned()),
                        session_id: None,
                        supports_tools: true,
                    },
                    tools: vec![ExternalMcpTool {
                        name: "query_metrics".to_owned(),
                        description: "Query metrics".to_owned(),
                        input_schema: serde_json::json!({"type": "object"}),
                        read_only_hint: Some(true),
                        destructive_hint: Some(false),
                    }],
                },
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);

    let conv_id = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    let ext_tool_name = cx.update(|_window, app| {
        view.read(app)
            .ai_tool_specs_for_mode(true)
            .into_iter()
            .find(|t| t.name.contains("query_metrics"))
            .expect("connected external MCP tool")
            .name
    });

    // 1. Odd-length (23-message) transcript compaction starts with User and strictly alternates.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for i in 0..11 {
                view.ai_push_history_for_test(&conv_id, AiMessageRole::User, &format!("Q{i}"), cx);
                view.ai_push_history_for_test(
                    &conv_id,
                    AiMessageRole::Assistant,
                    &format!("A{i}"),
                    cx,
                );
            }
            view.ai_push_history_for_test(&conv_id, AiMessageRole::User, "Q11", cx);
            view.set_ai_compact_mock_result_for_test(Some(Ok("- Earlier context".to_owned())));
            view.ai_summarize_and_compact(conv_id.clone(), cx);
        });
    });
    redraw(cx);
    let odd_compacted =
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert!(odd_compacted.len() < 23);
    assert_eq!(
        odd_compacted[0].role,
        AiMessageRole::User,
        "odd-transcript compaction must start with User"
    );
    for pair in odd_compacted.windows(2) {
        assert_ne!(
            pair[0].role, pair[1].role,
            "odd-transcript compaction must strictly alternate User/Assistant"
        );
    }

    // 2. Sending is blocked while `ai_compact_busy` is active.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            if let Some(area) = view.ai_prompt_area_for_test() {
                area.update(cx, |a, cx| a.replace_all("follow-up while compacting", cx));
            }
            view.set_ai_compact_busy_for_test(&conv_id, true, cx);
        });
    });
    assert!(
        cx.update(|_window, app| view.read(app).ai_send_blocked_for_test(app).is_some()),
        "composer Send must be blocked while summarization/compaction is in flight"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_compact_busy_for_test(&conv_id, false, cx);
        });
    });

    // 3. `ai_apply_compacted_summary` bails out untouched if conversation is streaming.
    let len_before_race = odd_compacted.len();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_seed_active_stream_for_test(&conv_id);
            view.ai_apply_compacted_summary_for_test(
                &conv_id,
                2,
                len_before_race,
                "- Should not apply during stream",
                cx,
            );
        });
    });
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id).len()),
        len_before_race,
        "compaction must bail out if a stream started concurrently"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_cancel_stream(cx));
    });
    redraw(cx);

    // 4. Per-session disable blocks external MCP tool execution at dispatch time with `policy_denied`.
    click(cx, "ai.more");
    click(cx, "ai.more.external");
    redraw(cx);
    click(cx, "ai.ext_mcp.session_toggle");
    redraw(cx);
    let denied_session = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_prepare_external_mcp_tool_for_test(
                &conv_id,
                &ext_tool_name,
                serde_json::json!({}),
                cx,
            )
        })
    });
    assert_eq!(
        denied_session.as_deref(),
        Some("policy_denied"),
        "session-disabled External MCP must deny tool execution even on AlwaysAllow servers"
    );

    // 5. Re-enable session and mute only `srv_id` -> still denied at dispatch time.
    click(cx, "ai.ext_mcp.session_toggle");
    redraw(cx);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_set_ext_mcp_server_muted_for_test(&conv_id, srv_id, true, cx);
        });
    });
    let denied_server = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_prepare_external_mcp_tool_for_test(
                &conv_id,
                &ext_tool_name,
                serde_json::json!({}),
                cx,
            )
        })
    });
    assert_eq!(
        denied_server.as_deref(),
        Some("policy_denied"),
        "per-server muted External MCP must deny tool execution even on AlwaysAllow servers"
    );
}

#[gpui::test]
async fn ai_context_budget_opens_read_only_and_compacts_only_on_explicit_request(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole;

    let (view, cx) = remote_view(cx);
    let _session = live_remote(cx, &view);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);
    click(cx, "ai.side.expand");
    redraw(cx);

    let conv_id = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for i in 0..3 {
                view.ai_push_history_for_test(
                    &conv_id,
                    AiMessageRole::User,
                    &format!("Heavy turn {i}: {}", "log-line ".repeat(40)),
                    cx,
                );
                view.ai_push_history_for_test(
                    &conv_id,
                    AiMessageRole::Assistant,
                    &format!("Analysis {i}: {}", "detail ".repeat(40)),
                    cx,
                );
            }
            view.set_ai_compact_mock_result_for_test(Some(Ok(
                "- Compacted earlier heavy turns into a short digest".to_owned(),
            )));
            cx.notify();
        });
    });
    redraw(cx);

    assert!(cx.debug_bounds("ai.context.budget").is_none());
    let open_usage = |cx: &mut VisualTestContext| {
        click(cx, "ai.more");
        click(cx, "ai.more.context");
        redraw(cx);
    };
    open_usage(cx);
    assert!(cx.debug_bounds("ai.context.details").is_some());
    assert!(cx.debug_bounds("ai.context.compact").is_some());
    // Shift+Tab from the group reaches its last action. Tab wraps to
    // Close without giving the composer or the page a keystroke.
    press_key(cx, "shift-tab");
    press_key(cx, "tab");
    activate_focused_button(cx);
    assert!(cx.debug_bounds("ai.inspector").is_none());
    open_usage(cx);
    let inspector = bounds_of(cx, "ai.inspector");
    assert!(inspector.bottom() <= bounds_of(cx, "ai.composer").top() + px(1.0));
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_history_messages_for_test(&conv_id).len()),
        6,
        "inspecting token usage must leave all history in place"
    );
    press_key(cx, "escape");
    assert!(cx.debug_bounds("ai.context.details").is_none());
    assert_eq!(destination_of(&view, cx), Destination::Ai);
    open_usage(cx);
    click(cx, "ai.context.compact");
    redraw(cx);
    assert!(cx.debug_bounds("ai.context.details").is_none());

    let compacted = cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conv_id));
    assert_eq!(
        compacted.len(),
        4,
        "the explicit compact action leaves a summary pair and the last turn"
    );
    assert_eq!(compacted[0].role, AiMessageRole::User);
    assert_eq!(compacted[1].role, AiMessageRole::Assistant);
    assert!(
        compacted[1]
            .content
            .contains("Compacted earlier heavy turns"),
        "{:?}",
        compacted[1].content
    );
}

#[gpui::test]
async fn ai_composer_pastes_clipboard_image_as_chip_and_renders_preview(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let _session = live_remote(cx, &view);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);

    // Build a valid 4x4 PNG image and place it on the test clipboard.
    let rgba = image::RgbaImage::from_pixel(4, 4, image::Rgba([0x33, 0x66, 0x99, 0xff]));
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");
    let gpui_img = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
    cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui_img));

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_attach_pasted_image(gpui_img.clone(), cx);
        });
    });
    redraw(cx);

    let chips = cx.update(|_window, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert_eq!(
        chips.len(),
        1,
        "pasted image must attach one ContextChip::Image"
    );
    match &chips[0] {
        shellune_ai::ContextChip::Image(att) => {
            assert_eq!(att.media_type, "image/png");
            assert_eq!(att.width, Some(4));
            assert_eq!(att.height, Some(4));
            assert!(!att.base64_data.is_empty());
        }
        other => panic!("expected ContextChip::Image, got {other:?}"),
    }
    assert!(
        cx.debug_bounds("ai.chip.0").is_some(),
        "pasted image chip must render in composer"
    );
    click(cx, "ai.chip.0");
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.chip.preview_card").is_some(),
        "clicking image chip must open image preview card"
    );
}

/// A reflow can add several lines without a new token arriving.
#[gpui::test]
fn transcript_tracks_the_last_line_through_reflow_and_growing_drafts(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-transcript-reflow");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(1120.0), px(734.0)));
    let passage = "先记录指标，再检查进程占用。Terminal output remains local. ".repeat(36);
    let answer = format!(
        "{passage}\n\n| 优先级 | 操作 | 预期结果 |\n|---|---|---|\n| P0 | 检查内存 | 找到瓶颈 |\n\n**建议** 记录压力与趋势。\n\n再结合磁盘写入判断。"
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test("global", User, "帮我检查一下", cx);
            view.ai_push_history_for_test("global", Assistant, &answer, cx);
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    let mut previous_extent = 0.0;
    for (width, height, draft) in [
        (1120.0, 734.0, ""),
        (1120.0, 734.0, "line 1\nline 2\nline 3\nline 4\nline 5"),
        (1280.0, 800.0, "line 1\nline 2\nline 3\nline 4\nline 5"),
        (1536.0, 864.0, ""),
        (1120.0, 720.0, ""),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.update(|_, app| view.update(app, |view, cx| view.set_ai_prompt_for_test(draft, cx)));
        cx.run_until_parked();
        redraw(cx);
        let (offset, max, follow, unread) =
            cx.update(|_, app| view.read(app).ai_transcript_for_test());
        assert!(
            follow && !unread,
            "reflow stopped following at {width}x{height}"
        );
        assert!(
            max > 0.0 && (max + offset).abs() <= 1.0,
            "{width}x{height} {offset}/{max}"
        );
        // Compare the growing draft at a fixed viewport, independently of window reflow.
        if (width, height) == (1120.0, 734.0) {
            assert!(
                max > previous_extent + 10.0,
                "draft failed to expand: {previous_extent} -> {max}"
            );
            previous_extent = max;
        }
        assert_in_transcript_viewport(cx, "ai.msg.1.md.3", "last paragraph");
        let last = bounds_of(cx, "ai.msg.1.md.3");
        let actions = bounds_of(cx, "ai.msg.1.actions");
        let composer = bounds_of(cx, "ai.composer");
        assert!(last.bottom() <= actions.top() + px(0.5));
        assert!(actions.bottom() <= composer.top() + px(0.5));
        assert_inside_horizontally(last, composer, "aligned to the composer");
    }

    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test("global", User, "继续", cx);
            view.ai_push_history_for_test("global", Assistant, "已收到。", cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    let previous = bounds_of(cx, "ai.msg.1");
    let question = bounds_of(cx, "ai.msg.2");
    let response = bounds_of(cx, "ai.msg.3");
    assert!(
        previous.bottom() < question.top() && question.bottom() < response.top(),
        "message overlap: {previous:?} {question:?} {response:?}"
    );
    assert_in_transcript_viewport(cx, "ai.msg.3", "short reply after a long answer");
    assert!(
        question.size.height < px(54.0) && question.size.width > px(40.0),
        "a two-character question fits one line with its insets: {question:?}"
    );
    assert!(
        question.size.width < response.size.width * 0.6,
        "a short follow-up should fit its text: {question:?}"
    );
}

#[gpui::test]
fn chat_find_reveals_each_result_inside_a_long_answer_then_leaves_the_reader_alone(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-find-inside-reply");
    let paragraph = "There is more to read about the connection issue. ".repeat(40);
    let answer =
        format!("{paragraph}\n\n**Early** marker\n\n{paragraph}\n\nLate marker\n\n{paragraph}");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[(User, "what happened?".to_owned()), (Assistant, answer)],
    );
    cx.update(|_, app| view.update(app, |view, cx| view.ai_open_in_chat_find(cx)));
    cx.run_until_parked();
    type_here(cx, "marker");
    redraw(cx);
    assert_in_transcript_viewport(cx, "ai.msg.1.md.1", "the first result");
    press_key(cx, "enter");
    redraw(cx);
    assert_in_transcript_viewport(cx, "ai.msg.1.md.3", "the next result");
    let before = cx.update(|_, app| view.read(app).ai_transcript_for_test().0);
    wheel_ai_transcript(cx, 100.0);
    redraw(cx);
    let after = cx.update(|_, app| view.read(app).ai_transcript_for_test());
    assert!(after.0 > before && !after.2);
    press_key(cx, "shift-enter");
    redraw(cx);
    assert_in_transcript_viewport(cx, "ai.msg.1.md.1", "the previous result");
    click(cx, "ai.find_bar.close");
    assert!(cx.debug_bounds("ai.find_bar").is_none());
    click(cx, "ai.transcript.jump");
    let (offset, max, following, _) = cx.update(|_, app| view.read(app).ai_transcript_for_test());
    assert!(following && (offset + max).abs() < 1.0);
}

/// Enter during generation must preserve the next draft. In a second thread,
/// the stop action on the background banner only belongs to that other reply.
#[gpui::test]
fn two_conversations_stop_independently_and_keep_the_next_draft(cx: &mut TestAppContext) {
    let dir = TempDir::new("chat-background-stop");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(1120.0), px(734.0)));
    let current = cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.set_ai_send_on_enter(true, cx);
            v.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "first",
                cx,
            );
            v.ai_seed_active_stream_for_test("global");
            let current = v.ai_new_thread(cx);
            v.ai_push_history_for_test(
                &current,
                shellune_storage::AiMessageRole::User,
                "second",
                cx,
            );
            v.ai_seed_active_stream_for_test(&current);
            v.focus_ai_prompt_for_test(window, cx);
            current
        })
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.streaming_elsewhere.stop").is_some());
    assert!(cx.debug_bounds("ai.cancel").is_some());
    let draft = "先不要改动远端文件";
    cx.simulate_input(draft);
    press_key(cx, "enter");
    assert!(cx.debug_bounds("ai.draft.pending").is_some());
    let check_draft = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.ai_conversation_id_for_test(), current);
            assert_eq!(v.ai_prompt_text_for_test(app).as_deref(), Some(draft));
            assert_eq!(v.ai_history_messages_for_test(&current).len(), 1);
        });
    };
    check_draft(cx);
    click(cx, "ai.streaming_elsewhere.stop");
    redraw(cx);
    check_draft(cx);
    assert!(cx.debug_bounds("ai.streaming_elsewhere").is_none());
    assert!(cx.debug_bounds("ai.cancel").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_stream_for_test().unwrap().0),
        current
    );

    // Reopen a separate background stream. The composer's Stop is scoped
    // to the current thread, including if a newer request started elsewhere.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_seed_active_stream_for_test("global");
            cx.notify();
        })
    });
    redraw(cx);
    click(cx, "ai.cancel");
    redraw(cx);
    check_draft(cx);
    assert!(cx.debug_bounds("ai.send").is_some());
    assert!(cx.debug_bounds("ai.draft.pending").is_none());
    assert!(cx.debug_bounds("ai.streaming_elsewhere").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_stream_for_test().unwrap().0),
        "global"
    );
    click(cx, "ai.streaming_elsewhere.stop");
    assert!(!cx.update(|_, app| view.read(app).ai_is_streaming_for_test()));
    check_draft(cx);
}

#[gpui::test]
fn history_search_reveals_the_matching_reply_and_returns_to_the_original_draft(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("history-search-location");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let now = crate::app::notes::now_unix();
    let paragraph = "Long diagnostic details in the saved assistant response. ".repeat(54);
    let answer = format!("{paragraph}\n\nService MARKER online\n\n{paragraph}");
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            view.ai_push_history_at_for_test("global", User, "Current task", now, cx);
            view.ai_push_history_at_for_test("session:archived", User, "Old task", now - 90, cx);
            view.ai_push_history_at_for_test("session:archived", Assistant, &answer, now - 89, cx);
            view.open_ai_panel(cx);
            view.ai_select_thread("global".into(), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("keep this draft", cx)
        })
    });
    type_into(cx, "ai.sidebar.search", "marker");
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.match_count").is_some());
    assert_inside_bounds(
        bounds_of(cx, "ai.sidebar.item.0.match"),
        bounds_of(cx, "ai.sidebar.item.0"),
        "message location",
    );
    press_key(cx, "down");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        "global"
    );
    // While navigating matches a newer reply can move another thread above the target.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_at_for_test("global", Assistant, "a newer marker", now + 1, cx);
        })
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.item.1.match").is_some());
    press_key(cx, "enter");
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        "session:archived"
    );
    assert!(cx.update(|_, app| view.read(app).ai_in_chat_find_open_for_test()));
    assert_in_transcript_viewport(cx, "ai.msg.1.md.1", "saved search hit");
    click(cx, "ai.find_bar.close");
    click(cx, "ai.sidebar.search");
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.match_count").is_none());
    click(cx, "ai.sidebar.item.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("keep this draft")
    );
    assert!(!cx.update(|_, app| view.read(app).ai_in_chat_find_open_for_test()));
}

#[gpui::test]
fn history_keyboard_navigation_scrolls_and_row_actions_remain_bound_to_the_selected_conversation(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::User;
    let dir = TempDir::new("history-navigation");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let now = crate::app::notes::now_unix();
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            for index in 0..30 {
                view.ai_push_history_at_for_test(
                    &format!("session:{index}"),
                    User,
                    &format!("Session {index} · a long saved title spanning the history sidebar"),
                    now - index,
                    cx,
                );
            }
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    let first = bounds_of(cx, "ai.sidebar.item.0");
    let second = bounds_of(cx, "ai.sidebar.item.1");
    assert!(first.bottom() <= second.top());
    assert_inside_bounds(bounds_of(cx, "ai.sidebar.item.0.more"), first, "menu");
    assert_inside_bounds(
        bounds_of(cx, "ai.sidebar.item.0.more"),
        bounds_of(cx, "ai.sidebar.item.0.meta"),
        "the title keeps the full row width and the menu sits with the metadata",
    );
    let title = "Session 0 · a long saved title spanning the history sidebar";
    let drawn = crate::app::components::drawn::shown(title).expect("history title was shaped");
    assert!(
        drawn.ends_with('…') && title.starts_with(drawn.trim_end_matches('…')),
        "{drawn}"
    );
    assert!(
        bounds_of(cx, "ai.sidebar.item.0.title").bottom()
            <= bounds_of(cx, "ai.sidebar.item.0.meta").top()
    );
    click(cx, "ai.sidebar.search");
    let before = cx.update(|_, app| view.read(app).ai_conversation_id_for_test());
    let composing = cx.update(|window, app| {
        use gpui::EntityInputHandler as _;
        let field = view.update(app, |view, cx| view.history_search_field(cx));
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "zh", None, window, cx)
        });
        field
    });
    press_key(cx, "up");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        before
    );
    cx.update(|window, app| {
        use gpui::EntityInputHandler as _;
        composing.update(app, |field, cx| field.unmark_text(window, cx));
    });
    press_key(cx, "up");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "ai.sidebar.item.29"),
        bounds_of(cx, "ai.sidebar.list"),
        "last conversation",
    );
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        "session:29"
    );
    click(cx, "ai.sidebar.item.28.more");
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.delete").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        "session:29"
    );
    click(cx, "ai.sidebar.delete");
    assert!(cx.debug_bounds("ai.thread.delete_confirm_bar").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        "session:28"
    );
    click(cx, "ai.thread.delete.cancel");
    click(cx, "ai.sidebar.scope.hosts");
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.empty").is_some());
    click(cx, "ai.sidebar.reset");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "ai.sidebar.item.0"),
        bounds_of(cx, "ai.sidebar.list"),
        "scope reset returns to the first row",
    );
}

#[gpui::test]
fn regenerating_an_earlier_answer_requires_a_deliberate_decision(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("chat-replace-confirm");
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(
        cx,
        &view,
        &[
            (User, "one"),
            (Assistant, "first answer"),
            (User, "two"),
            (Assistant, "second answer"),
        ],
    );
    let messages = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_history_messages_for_test("global"))
    };
    let original = messages(cx);
    for key in ["enter", "escape"] {
        hover(cx, "ai.msg.1");
        click(cx, "ai.msg.1.regenerate");
        redraw(cx);
        let bar = bounds_of(cx, "ai.regenerate.confirm_bar");
        let cancel = bounds_of(cx, "ai.regenerate.cancel");
        let accept = bounds_of(cx, "ai.regenerate.confirm");
        assert_inside_bounds(cancel, bar, "default action");
        assert_inside_bounds(accept, bar, "replacement action");
        assert!(cancel.right() < accept.left());
        press_key(cx, key);
        assert!(cx.debug_bounds("ai.regenerate.confirm_bar").is_none());
        assert!(server.recorded_requests().is_empty());
        assert_eq!(messages(cx), original);
        assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    }
    // The same keyboard route also works via the message action menu.
    press_key(cx, "shift-tab");
    press_key(cx, "up");
    press_key(cx, "up");
    press_key(cx, "enter");
    click(cx, "ai.msg.1.menu.regenerate");
    assert!(cx.debug_bounds("ai.regenerate.confirm_bar").is_some());
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["updated"],
    ));
    press_key(cx, "tab");
    press_key(cx, "enter");
    wait_for_ai_stream(cx, &view);
    assert_eq!(server.recorded_requests().len(), 1);
    let updated = messages(cx);
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[0].content, "one");
    assert_eq!(updated[1].content, "updated");

    click(cx, "ai.more");
    click(cx, "ai.clear_chat");
    press_key(cx, "enter");
    assert_eq!(messages(cx), updated);
    click(cx, "ai.more");
    click(cx, "ai.thread.delete");
    press_key(cx, "escape");
    assert_eq!(messages(cx), updated);
}

#[gpui::test]
fn chat_history_retries_the_unsaved_messages_including_a_follow_up(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("chat-retry-write");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(cx, &view, &[(User, "initial question")]);
    let store = shellune_storage::AiHistoryStore::at(dir.path());
    let previous = dir.path().join("old-history.json");
    std::fs::rename(store.path(), &previous).unwrap();
    std::fs::create_dir(store.path()).unwrap();
    let messages = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_history_messages_for_test("global"))
    };
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test("global", Assistant, "unsaved reply", cx);
            view.ai_push_history_for_test("global", User, "my follow-up", cx);
        })
    });
    cx.run_until_parked();
    redraw(cx);
    let expected = messages(cx);
    assert_eq!(expected.len(), 3);
    assert_eq!(expected[1].content, "unsaved reply");
    assert_eq!(expected[2].content, "my follow-up");
    click(cx, "ai.history_write_error.retry");
    assert!(cx.debug_bounds("ai.history_write_error").is_some());
    assert_eq!(expected, messages(cx));

    std::fs::remove_dir(store.path()).unwrap();
    std::fs::rename(&previous, store.path()).unwrap();
    assert_eq!(
        store.load().unwrap().get("global").unwrap().messages.len(),
        1
    );
    click(cx, "ai.history_write_error.retry");
    redraw(cx);
    assert!(cx.debug_bounds("ai.history_write_error").is_none());
    assert_eq!(
        store.load().unwrap().get("global").unwrap().messages,
        expected
    );
    assert_eq!(expected, messages(cx));
}

#[gpui::test]
fn a_running_reply_needs_confirmation_to_stop_and_clear_and_cannot_be_deleted(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::User;
    let dir = TempDir::new("chat-busy-actions");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(cx, &view, &[(User, "working")]);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_seed_active_stream_for_test("global");
            cx.notify();
        })
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.debug_bounds("ai.sidebar.item.0.streaming").is_some());
    click(cx, "ai.more");
    click(cx, "ai.clear_chat");
    assert!(cx.debug_bounds("ai.clear_confirm_bar").is_some());
    press_key(cx, "enter");
    assert!(cx.debug_bounds("ai.clear_confirm_bar").is_none());
    assert!(cx.update(|_, app| view.read(app).ai_is_streaming_for_test()));
    for (trigger, action) in [
        ("ai.more", "ai.thread.delete"),
        ("ai.sidebar.item.0.more", "ai.sidebar.delete"),
    ] {
        click(cx, trigger);
        click(cx, action);
        assert!(cx.debug_bounds("ai.clear_confirm_bar").is_none());
        assert!(cx.debug_bounds("ai.thread.delete_confirm_bar").is_none());
        assert!(cx.update(|_, app| view.read(app).ai_is_streaming_for_test()));
        press_key(cx, "escape");
    }
    cx.update(|_, app| view.update(app, |view, cx| view.ai_cancel_stream(cx)));
    cx.run_until_parked();
    redraw(cx);
    click(cx, "ai.more");
    click(cx, "ai.thread.delete");
    assert!(cx.debug_bounds("ai.thread.delete_confirm_bar").is_some());
    press_key(cx, "enter");
    assert!(cx.debug_bounds("ai.thread.delete_confirm_bar").is_none());
    assert!(
        !cx.update(|_, app| view.read(app).ai_history_messages_for_test("global"))
            .is_empty()
    );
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
fn attaching_from_the_menu_only_attaches_and_the_suggestion_hides_credentials(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("chat-attach-only");
    let server = shellune_ai::testing::MockAiServer::start();
    let command = "curl -H 'Authorization: Bearer sk-example-demo123456789' example.invalid";
    let (view, cx) = ai_beside_blocks(
        cx,
        &dir,
        &server.base_url("/v1"),
        &[(command, "request failed", "133;D;7")],
    );
    let redacted = shellune_core::redact::redact_sensitive_text(command, &[]);
    assert!(redacted.redacted);
    let tip = ai_tooltip_of(cx, "ai.empty.diagnose_failed").unwrap_or_default();
    assert!(tip.starts_with(&redacted.text), "{tip}");
    assert!(!tip.contains("sk-example"), "{tip}");
    for source in ["ai.attach.recent_output", "ai.block.pick.0"] {
        click(cx, "ai.attach.trigger");
        click(cx, source);
        assert_eq!(
            cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app)),
            Some(String::new())
        );
    }
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        2
    );
    assert!(server.recorded_requests().is_empty());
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
        assert!(!cx.update(|_, app| view.read(app).picker_open_for_test()));
        assert_eq!(text(cx), expected);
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
fn transcript_keeps_the_footer_of_a_mixed_markdown_reply_above_the_composer(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-long-mixed-markdown");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(1120.), px(720.)));
    let section = format!(
        "## 先检查网关\n\n1. Compare upstream timing with the gateway timeout.\n2. Check whether the upstream restarts during deploys.\n\n{AI_CODE_REPLY}\n\n- 记录请求 ID 和重启时间。\n- 与变更前的错误率对比。\n\n"
    );
    let answer = format!(
        "{}回到服务端确认处理结果，并把这次变更写入笔记。",
        section.repeat(4)
    );
    let blocks = shellune_core::parse_markdown(&answer);
    let last_selector = &format!("ai.msg.3.md.{}", blocks.len() - 1);
    ai_with_replies(
        cx,
        &view,
        &[
            (User, "502"),
            (Assistant, "网关可能连接不到上游。"),
            (User, "给我排查步骤"),
            (Assistant, &answer),
        ],
    );
    for (width, height, draft) in [
        (1120., 720., ""),
        (1440., 900., "下一步"),
        (
            1280.,
            800.,
            "日志如下\nupstream timeout\n\n还有哪些信息需要补充？",
        ),
        (1536., 864., ""),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.update(|_, app| view.update(app, |view, cx| view.set_ai_prompt_for_test(draft, cx)));
        cx.run_until_parked();
        redraw(cx);
        let footer = bounds_of(cx, last_selector);
        let actions = bounds_of(cx, "ai.msg.3.actions");
        let copy = bounds_of(cx, "ai.msg.3.copy");
        let composer = bounds_of(cx, "ai.composer");
        for selector in [last_selector, "ai.msg.3.actions", "ai.msg.3.copy"] {
            assert_in_transcript_viewport(cx, selector, "mixed Markdown");
        }
        assert_inside_bounds(copy, actions, "copy belongs to this response");
        assert_inside_horizontally(footer, composer, "footer and prompt share an edge");
        assert!(footer.bottom() <= actions.top() + px(0.5));
        assert!(actions.bottom() < composer.top());
        let (offset, max, follow, unread) =
            cx.update(|_, app| view.read(app).ai_transcript_for_test());
        assert!(follow && !unread && max > 0. && (max + offset).abs() < 1.5);
        assert!(
            max < 6. * height,
            "inflated layout at {width}x{height}: {offset}/{max}"
        );
    }
}

#[gpui::test]
fn attachment_preview_scrolling_does_not_move_the_draft_or_hide_send(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-many-attachments");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    ai_with_replies(
        cx,
        &view,
        &[(User, "Error logs"), (Assistant, "Which service?")],
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            for i in 0..24 {
                view.ai_attach_file_bytes_for_test(
                    format!("/var/log/api/service-{i:02}-worker.log"),
                    shellune_ai::FileContextSource::Sftp,
                    Some("api-02".to_owned()),
                    b"ready",
                    cx,
                );
            }
            let logs = format!(
                "{}\nend of service logs\n",
                "GET /health HTTP/2 503\n".repeat(180)
            );
            view.ai_attach_file_bytes_for_test(
                "/var/log/api/latest.log".to_owned(),
                shellune_ai::FileContextSource::Sftp,
                Some("api-02".to_owned()),
                logs.as_bytes(),
                cx,
            );
            view.ai_prompt_area_for_test()
                .unwrap()
                .update(cx, |prompt, cx| {
                    prompt.replace_all("review service logs", cx)
                });
        })
    });
    redraw(cx);
    let input = bounds_of(cx, "ai.composer.input");
    let send = bounds_of(cx, "ai.send");
    assert_fits_inside(send, design_window(), "send action");
    assert_inside_bounds(
        bounds_of(cx, "ai.chip.24"),
        bounds_of(cx, "ai.context.chips"),
        "last attachment",
    );
    assert!(bounds_of(cx, "ai.chip.0").bottom() < bounds_of(cx, "ai.context.chips").top());
    click(cx, "ai.chip.24");
    let overlay = bounds_of(cx, "ai.chip.preview_card");
    assert_fits_inside(overlay, design_window(), "preview");
    assert!(overlay.bottom() <= bounds_of(cx, "ai.composer").top());
    assert_eq!(input, bounds_of(cx, "ai.composer.input"));
    assert_eq!(send, bounds_of(cx, "ai.send"));
    let scroll = cx.update(|_, app| view.read(app).ai_preview_scroll_for_test());
    assert!(
        scroll.max_offset().height > scroll.bounds().size.height * 3.,
        "all 180 lines are scrollable"
    );
    click(cx, "ai.chip.preview.body");
    tap(cx, "end");
    redraw(cx);
    assert!(
        (scroll.offset().y + scroll.max_offset().height).abs() <= px(1.),
        "reached the final line"
    );
    click(cx, "ai.chip.preview.prompt");
    assert_eq!(scroll.offset().y, px(0.));
    assert_eq!(send, bounds_of(cx, "ai.send"));
    click(cx, "ai.chip.preview.content");
    click(cx, "ai.chip.24");
    assert!(cx.debug_bounds("ai.chip.preview_card").is_none());
    click(cx, "ai.chip.24");
    click(cx, "ai.chip.remove.24");
    redraw(cx);
    assert!(cx.debug_bounds("ai.chip.preview_card").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        24
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("review service logs")
    );
}

#[gpui::test]
fn attaching_from_the_file_dialog_keeps_the_prompt_and_respects_the_destination(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-choose-files");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let first = dir.path().join("request.log");
    let next = dir.path().join("response.log");
    std::fs::write(&first, b"GET /health\n").unwrap();
    std::fs::write(&next, b"HTTP/2 200\n").unwrap();
    ai_with_replies(cx, &view, &[]);
    cx.update(|_, app| view.update(app, |v, cx| v.set_ai_prompt_for_test("compare logs", cx)));
    redraw(cx);
    let browse = |cx: &mut VisualTestContext| {
        click(cx, "ai.attach.trigger");
        let popup = bounds_of(cx, "picker.card");
        let button = bounds_of(cx, "ai.attach.trigger");
        assert!(
            popup.bottom() <= button.top(),
            "popup {popup:?} touches its trigger {button:?}"
        );
        click(cx, "ai.attach.local");
    };
    browse(cx);
    let options = cx.simulate_paths_selection(None);
    cx.run_until_parked();
    assert!(options.files && options.multiple && !options.directories);
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        0
    );
    browse(cx);
    cx.simulate_paths_selection(Some(vec![first.clone(), next.clone()]));
    cx.run_until_parked();
    redraw(cx);
    cx.update(|_,app| {
        let view = view.read(app);
        assert_eq!(view.ai_prompt_text_for_test(app).as_deref(),Some("compare logs"));
        let chips = view.ai_context_for_test().chips();
        assert_eq!(chips.len(),2);
        for text in ["GET /health\n","HTTP/2 200\n"] {
            assert!(chips.iter().any(|c| matches!(c, shellune_ai::ContextChip::File(f)
                if f.content == text && !f.unredacted && f.source == shellune_ai::FileContextSource::Local)));
        }
        assert!(!view.ai_is_streaming_for_test());
    });
    assert!(first.exists() && next.exists());
    browse(cx);
    let id = cx.update(|_, app| view.update(app, |v, cx| v.ai_new_thread(cx)));
    cx.simulate_paths_selection(Some(vec![first]));
    cx.run_until_parked();
    redraw(cx);
    cx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.ai_conversation_id_for_test(), id);
        assert_eq!(v.ai_context_len_for_test(), 0);
    });
}

#[gpui::test]
fn the_attach_menu_filters_every_saved_command_and_keeps_large_groups_scrollable(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-pick-many-commands");
    let mut snippets = shellune_core::SnippetBook::new();
    for i in 0..512 {
        snippets
            .create(
                format!("Worker {i:03}"),
                format!("journalctl -u queue-{i:03}"),
            )
            .unwrap();
    }
    shellune_storage::SnippetStore::at(dir.path())
        .save(&snippets)
        .unwrap();
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(cx, &view, &[]);
    click(cx, "ai.attach.trigger");
    assert!(
        cx.debug_bounds("ai.attach.snippet.511").is_none(),
        "offscreen commands must be virtualized"
    );
    tap(cx, "end");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "ai.attach.snippet.511"),
        bounds_of(cx, "picker.options"),
        "last command",
    );
    assert!(cx.debug_bounds("ai.attach.snippet.0").is_none());
    tap(cx, "home");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "ai.attach.local"),
        bounds_of(cx, "picker.options"),
        "first choice",
    );
    type_here(cx, "queue-421");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "ai.attach.snippet.421"),
        bounds_of(cx, "picker.options"),
        "filtered command",
    );
    tap(cx, "enter");
    cx.update(|_,app| {
        let v = view.read(app);
        assert!(matches!(v.ai_context_for_test().chips(), [shellune_ai::ContextChip::Snippet(s)] if s.name == "Worker 421"));
        assert!(!v.picker_open_for_test());
        assert!(!v.ai_is_streaming_for_test());
    });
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

#[gpui::test]
fn ai_provider_probe_result_tracks_edits_and_the_form_keeps_its_actions_visible(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("provider-input-revisions");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Gateway"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.run_until_parked();
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    let footer = bounds_of(cx, "settings.ai.editor.footer");
    for index in 0..4 {
        let field = bounds_of(cx, &format!("settings.ai.editor.row.{index}"));
        assert_inside_bounds(field, bounds_of(cx, "settings.scroll"), "main field");
    }
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.advanced");
    click(cx, "settings.ai.advanced");
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.editor.row.4");
    assert_eq!(bounds_of(cx, "settings.ai.editor.footer"), footer);
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Gateway-model",
        &["ok"],
    ));
    click(cx, "settings.ai.editor.test");
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while cx.debug_bounds("settings.ai.editor.test.ok").is_none()
        && std::time::Instant::now() < deadline
    {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(cx.debug_bounds("settings.ai.editor.test.ok").is_some());
    assert_provider_action_visible(cx, "settings.scroll", "settings.ai.editor.save");
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.editor.row.1");
    let row = bounds_of(cx, "settings.ai.editor.row.1");
    cx.simulate_click(
        point(row.center().x, row.bottom() - px(12.)),
        Modifiers::default(),
    );
    cx.run_until_parked();
    press_key(cx, "secondary-a");
    assert!(
        cx.debug_bounds("settings.ai.editor.test.ok").is_some(),
        "selection alone leaves the result valid"
    );
    type_here(cx, &server.base_url("/changed"));
    assert!(
        cx.update(|_, app| view.read(app).ai_provider_test_state_for_test())
            .is_none()
    );
    assert!(cx.debug_bounds("settings.ai.editor.test.ok").is_none());
    assert_eq!(server.recorded_requests().len(), 1);
    assert_provider_action_visible(cx, "settings.scroll", "settings.ai.editor.save");
}

#[gpui::test]
fn model_discovery_keyboard_selection_survives_query_changes_and_input_composition(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("provider-model-keyboard");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let id = seed_plain_ai_providers(&dir, &["Gateway"], &server.base_url("/v1"))[0];
    let data: Vec<_> = (0..5000)
        .map(|i| serde_json::json!({"id":format!("model-{i:04}")}))
        .collect();
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: serde_json::json!({"data":data}).to_string(),
    });
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.run_until_parked();
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    click(cx, "settings.ai.editor.fetch_models");
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while cx.debug_bounds("settings.ai.models.filter").is_none()
        && std::time::Instant::now() < deadline
    {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The first layout measures the newly opened list. Its requested frame
    // then reveals it in the enclosing settings scroll view.
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "settings.ai.models.list"),
        bounds_of(cx, "settings.scroll"),
        "open model list",
    );
    let snapshot = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .ai_provider_editor_for_test()
                .model_choices(app)
        })
    };
    let field = cx.update(|window, app| {
        let field = view
            .read(app)
            .ai_provider_editor_for_test()
            .model_filter
            .clone();
        assert!(field.read(app).focus_handle().is_focused(window));
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "model", None, window, cx)
        });
        field
    });
    cx.run_until_parked();
    for key in ["down", "tab", "enter", "escape"] {
        tap(cx, key);
        assert!(cx.update(|window, app| field.read(app).focus_handle().is_focused(window)));
        assert_eq!(snapshot(cx).primary, "Gateway-model");
    }
    cx.update(|window, app| {
        field.update(app, |field, cx| {
            field.unmark_text(window, cx);
            field.set_text("", cx);
        });
    });
    cx.run_until_parked();
    let initial = snapshot(cx);
    assert_eq!(initial.total, 5001);
    for _ in 0..3 {
        press_key(cx, "pagedown");
    }
    assert!(std::rc::Rc::ptr_eq(&initial, &snapshot(cx)));
    assert_inside_bounds(
        bounds_of(cx, "settings.ai.model.pick.18"),
        bounds_of(cx, "settings.ai.models.scroll"),
        "active model",
    );
    press_key(cx, "shift-enter");
    assert!(snapshot(cx).selected.contains("model-0018"));
    type_here(cx, "MoDeL-49");
    assert_eq!(snapshot(cx).visible.len(), 100);
    assert_inside_bounds(
        bounds_of(cx, "settings.ai.model.pick.0"),
        bounds_of(cx, "settings.ai.models.scroll"),
        "filtered first model",
    );
    press_key(cx, "down");
    press_key(cx, "enter");
    assert_eq!(snapshot(cx).primary, "model-4901");
    press_key(cx, "shift-enter");
    assert!(snapshot(cx).selected.contains("model-4901"));
    let search_bounds = bounds_of(cx, "settings.ai.models.filter");
    click(cx, "settings.ai.models.enabled");
    assert_eq!(snapshot(cx).visible, ["model-4901"]);
    type_here(cx, "-not-found");
    assert!(cx.debug_bounds("settings.ai.models.empty").is_some());
    press_key(cx, "enter");
    click(cx, "settings.ai.models.reset");
    assert_eq!(snapshot(cx).visible.len(), 5001);
    redraw(cx);
    assert_eq!(bounds_of(cx, "settings.ai.models.filter"), search_bounds);
    click(cx, "settings.ai.models.enabled");
    assert_eq!(snapshot(cx).visible.len(), 3);
    press_key(cx, "escape");
    assert!(cx.debug_bounds("settings.ai.models.filter").is_none());
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .ai_provider_focused_field_for_test(window, app)),
        Some("model")
    );
    click(cx, "settings.ai.editor.save");
    let book = shellune_storage::AiProviderStore::at(dir.path())
        .load()
        .unwrap();
    let provider = book.get(id).unwrap();
    assert_eq!(provider.model(), "model-4901");
    assert_eq!(provider.models().len(), 2);
    assert!(provider.has_model("model-0018"));
    assert!(provider.has_model("Gateway-model"));
}

#[gpui::test]
fn manual_model_entry_keeps_invalid_batches_editable_then_saves_distinct_ids(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("manual-model-entry");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let id = seed_plain_ai_providers(&dir, &["Gateway"], "https://api.example.invalid/v1")[0];
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    let field = cx.update(|_, app| {
        view.read(app)
            .ai_provider_editor_for_test()
            .custom_model_input
            .clone()
    });
    for _ in 0..5 {
        tap(cx, "tab");
    }
    redraw(cx);
    assert!(cx.update(|window, app| field.read(app).focus_handle().is_focused(window)));
    let bad = format!(
        "valid, {}",
        "x".repeat(shellune_core::MAX_AI_MODEL_CHARS + 1)
    );
    cx.update(|_, app| field.update(app, |f, cx| f.set_text(&bad, cx)));
    tap(cx, "enter");
    redraw(cx);
    let problem = "settings.ai.editor.extra_input.problem";
    assert_inside_bounds(
        bounds_of(cx, problem),
        bounds_of(cx, "settings.scroll"),
        problem,
    );
    let store = shellune_storage::AiProviderStore::at(dir.path());
    click(cx, "settings.ai.editor.save");
    cx.update(|window, app| {
        let editor = view.read(app).ai_provider_editor_for_test();
        assert!(editor.models.is_empty());
        assert_eq!(field.read(app).text(), bad);
        assert!(field.read(app).focus_handle().is_focused(window));
    });
    assert!(store.load().unwrap().get(id).unwrap().models().is_empty());
    cx.update(|_, app| {
        field.update(app, |f, cx| {
            f.set_text("alpha， beta; alpha；Gateway-model", cx)
        })
    });
    tap(cx, "enter");
    redraw(cx);
    assert!(cx.debug_bounds(problem).is_none());
    assert!(cx.update(|_, app| field.read(app).text().is_empty()));
    assert!(
        cx.debug_bounds("settings.ai.editor.model.remove.1")
            .is_some()
    );
    assert!(
        cx.debug_bounds("settings.ai.editor.model.remove.2")
            .is_none()
    );
    click(cx, "settings.ai.editor.save");
    let saved = store.load().unwrap();
    let config = saved.get(id).unwrap();
    assert_eq!(config.models(), &["alpha", "beta"]);
    assert_eq!(config.model(), "Gateway-model");
}

#[gpui::test]
fn completing_model_discovery_respects_focus_moved_to_another_field(cx: &mut TestAppContext) {
    let dir = TempDir::new("model-discovery-no-focus-theft");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Gateway"], &server.base_url("/v1"));
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: r#"{"data":[{"id":"demo-a"},{"id":"demo-b"}]}"#.to_owned(),
    });
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    // Make the focus change in the same UI turn, before the worker can deliver
    // even a fast loopback response.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            window.focus(&v.ai_provider_editor_for_test().fetch_focus);
            v.fetch_ai_provider_models(cx);
            window.focus(v.ai_provider_editor_for_test().name.read(cx).focus_handle());
        });
    });
    let deadline = std::time::Instant::now() + AI_STREAM_WAIT;
    while cx.debug_bounds("settings.ai.models.toggle").is_none()
        && std::time::Instant::now() < deadline
    {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    redraw(cx);
    assert!(cx.debug_bounds("settings.ai.models.toggle").is_some());
    assert!(cx.debug_bounds("settings.ai.models.filter").is_none());
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .ai_provider_focused_field_for_test(window, app)),
        Some("name")
    );
    press_key(cx, "secondary-a");
    type_here(cx, "Renamed");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_provider_editor_name_for_test(app))
            .as_deref(),
        Some("Renamed")
    );
    for _ in 0..5 {
        tap(cx, "tab");
    }
    tap(cx, "enter");
    redraw(cx);
    assert!(cx.update(|window, app| {
        let editor = view.read(app).ai_provider_editor_for_test();
        editor
            .model_filter
            .read(app)
            .focus_handle()
            .is_focused(window)
    }));
}
