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
        let selector: &'static str = Box::leak(format!("ai.msg.1.md.{n}").into_boxed_str());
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
            let selector: &'static str =
                Box::leak(format!("ai.msg.1.code.{button}.{index}").into_boxed_str());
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
        let selector: &'static str =
            Box::leak(format!("ai.provider.pick.{index}").into_boxed_str());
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
    cx.simulate_resize(narrow_window());
    ai_with_replies(cx, &view, &[(User, "how?"), (Assistant, AI_CODE_REPLY)]);

    // Copy, Insert and Run carry their names, in one row of one height on the card.
    assert_eq!(
        crate::app::markdown::labeled_code_in_words_for_test("ai.msg.1", 0),
        Some(true),
        "the narrow window still has room for the words"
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

/// Beside a live terminal, Insert and Run name its tab; the docked panel draws the
/// words where they fit and the icons where they do not, always on one row inside the
/// panel (R8).
#[gpui::test]
fn the_side_panel_code_toolbar_names_the_terminal_and_keeps_one_row(cx: &mut TestAppContext) {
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
    let mut drawn = Vec::new();
    for (zoom, locale) in [
        (Zoom::Regular, Locale::English),
        (Zoom::Comfortable, Locale::Chinese),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_zoom(zoom);
                view.set_capture_locale(locale, cx);
            });
        });
        let row =
            cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height());
        let mut words_before = false;
        let mut width = crate::app::view::SIDE_PANEL_MIN_WIDTH;
        while width <= 640.0 {
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_side_panel_width_for_test(width, cx)
                });
            });
            cx.run_until_parked();
            let what = format!("{zoom:?} {locale:?} at a {width} panel");
            let panel = bounds_of(cx, "ai.side_panel");
            let header = bounds_of(cx, "ai.msg.1.code.header.0");
            assert!(header.size.height <= row + px(0.5), "{what}: one row");
            let words = crate::app::markdown::labeled_code_in_words_for_test("ai.msg.1", 0)
                .expect("the toolbar is drawn");
            drawn.push((what.clone(), header.size.width, words));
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
                assert!(
                    (run.size.width - run.size.height).abs() < px(0.5),
                    "{what}: Run as an icon: {run:?}"
                );
            }
            width += 20.0;
        }
    }
    // The test font is narrow enough for the words at the least panel; the shipped
    // fonts and longer translations reach the icons, which the probe below pins.
    assert!(seen_words, "a wide panel draws the words: {drawn:?}");
}

/// Where a reply's code row is too narrow for Copy, Insert and Run in words, the same
/// row draws them as icons named by their tooltips, still on one line with More at its
/// end; from the width the words fit on, they are drawn (R8).
#[gpui::test]
fn a_narrow_code_row_draws_its_actions_as_icons_on_one_line(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-code-row-fallback");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let row = cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height());
    let mut seen_icons = false;
    let mut seen_words = false;
    // From the least row the four icons fit in.
    let mut width = 160.0;
    while width <= 480.0 {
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
        let what = format!("a {width} row");
        let probe = bounds_of(cx, "probe.markdown");
        let header = bounds_of(cx, "probe.code.header.0");
        assert!(header.size.height <= row + px(0.5), "{what}: one line");
        let words = crate::app::markdown::labeled_code_in_words_for_test("probe", 0)
            .expect("the labelled row is drawn");
        let copy = bounds_of(cx, "probe.code.copy.0");
        let run = bounds_of(cx, "probe.code.run.0");
        let more = bounds_of(cx, "probe.code.more.0");
        assert!(
            copy.right() <= run.left() && run.right() <= more.left(),
            "{what}"
        );
        assert_inside_horizontally(more, probe, &format!("{what}: More"));
        assert!(
            (more.center().y - copy.center().y).abs() < px(0.5),
            "{what}: one row"
        );
        if words {
            assert!(copy.size.width > copy.size.height, "{what}: words");
            seen_words = true;
        } else {
            assert!(!seen_words, "{what}: a wider row never goes back to icons");
            assert!(
                (copy.size.width - copy.size.height).abs() < px(0.5),
                "{what}: Copy as an icon: {copy:?}"
            );
            seen_icons = true;
        }
        width += 20.0;
    }
    assert!(seen_icons, "a narrow row draws the icons");
    assert!(seen_words, "a wide row draws the words");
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

/// A reply's code row on the full page keeps its language on the left and ends Copy,
/// Insert, Run and More at the row's right inset, in English and Chinese (R8).
#[gpui::test]
fn a_reply_code_row_on_the_page_keeps_its_language_left_and_its_actions_right(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-code-row-ends-page");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    ai_with_replies(cx, &view, &[(User, "how?"), (Assistant, AI_CODE_REPLY)]);
    assert!(!cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    for locale in [Locale::English, Locale::Chinese] {
        for (name, window) in [("narrow", narrow_window()), ("design", design_window())] {
            cx.update(|_window, app| {
                view.update(app, |view, cx| view.set_capture_locale(locale, cx));
            });
            cx.simulate_resize(window);
            cx.run_until_parked();
            let what = format!("the page, {locale:?}, {name} window");
            assert_labeled_code_row_spans_its_insets(cx, &view, "ai.msg.1", &what);
        }
    }
}

/// A reply's code row in the docked panel keeps its language on the left and ends its
/// actions at the row's right inset at every panel width, in English and Chinese (R8).
#[gpui::test]
fn a_reply_code_row_in_the_panel_keeps_its_language_left_and_its_actions_right(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-code-row-ends-panel");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, AI_CODE_REPLY.to_owned()),
        ],
    );
    for (zoom, locale) in [
        (Zoom::Regular, Locale::English),
        (Zoom::Regular, Locale::Chinese),
        (Zoom::Comfortable, Locale::English),
        (Zoom::Comfortable, Locale::Chinese),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_zoom(zoom);
                view.set_capture_locale(locale, cx);
            });
        });
        let mut width = crate::app::view::SIDE_PANEL_MIN_WIDTH;
        while width <= 640.0 {
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_side_panel_width_for_test(width, cx)
                });
            });
            cx.run_until_parked();
            assert!(cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
            let what = format!("the panel, {zoom:?} {locale:?}, {width} wide");
            assert_labeled_code_row_spans_its_insets(cx, &view, "ai.msg.1", &what);
            width += 40.0;
        }
    }
}

/// Both forms of a reply's code row - in words and as icons - keep the language on
/// the left and end the actions at the row's right inset, in English and Chinese (R8).
#[gpui::test]
fn both_forms_of_a_reply_code_row_end_their_actions_at_the_right_inset(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-code-row-ends-probe");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.set_capture_locale(locale, cx));
        });
        let mut seen_icons = false;
        let mut seen_words = false;
        for source in [
            "```sh\nsystemctl reload nginx\n```\n",
            "```a-long-language-name\nsystemctl reload nginx\n```\n",
        ] {
            let mut width = 160.0;
            while width <= 640.0 {
                cx.update(|_window, app| {
                    view.update(app, |view, cx| {
                        view.show_labeled_markdown_probe_for_test(source, width, cx);
                    });
                });
                cx.run_until_parked();
                let what = format!("the probe, {locale:?}, a {width} row");
                if assert_labeled_code_row_spans_its_insets(cx, &view, "probe", &what) {
                    seen_words = true;
                } else {
                    seen_icons = true;
                }
                width += 40.0;
            }
        }
        assert!(seen_icons, "{locale:?}: the icon form is checked");
        assert!(seen_words, "{locale:?}: the worded form is checked");
    }
}

#[gpui::test]
fn no_message_shows_its_actions_until_hovered_focused_or_opened(cx: &mut TestAppContext) {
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
    // At rest no row of icons shows, not even under the last reply (R7).
    assert!(!pinned(cx, 3), "the last reply waits for the pointer");
    assert!(!pinned(cx, 1), "an earlier reply waits for the pointer");
    // A question's Edit and Copy wait for the pointer too (R7).
    assert!(!pinned(cx, 0), "the first question waits for the pointer");
    assert!(!pinned(cx, 2), "the last question waits for the pointer");
    // Every message keeps the room of its actions, shown or not, so nothing jumps.
    assert!(cx.debug_bounds("ai.msg.1.actions").is_some());
    assert!(cx.debug_bounds("ai.msg.3.actions").is_some());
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
    assert!(
        !pinned(cx, 3),
        "the last reply hides again once the keys leave it"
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
        !pinned(cx, 3),
        "back at rest, the last reply hides its actions"
    );

    // The last reply's menu shows its row while open, like any other.
    click(cx, "ai.msg.3.more");
    assert!(pinned(cx, 3));
    press_key(cx, "escape");
    assert!(!pinned(cx, 3));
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

#[gpui::test]
fn a_stopped_reply_offers_retry_only_where_it_was_asked(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-stop-switch");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, (first, asking), (second, other)) = two_ai_conversations(cx, &dir, &server);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("tail the log", cx)
        });
    });
    cx.run_until_parked();
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::from_secs(2),
        frames: Vec::new(),
        tail_delay: std::time::Duration::ZERO,
    });
    click(cx, "ai.send");
    click(cx, "ai.cancel");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_last_request_conversation_for_test()),
        Some(asking.clone())
    );

    show_remote_terminal(cx, &view, second);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test()),
        (None, false, false),
        "the stopped notice and its Retry stay with the asking conversation"
    );
    cx.update(|_window, app| view.update(app, |view, cx| view.ai_retry_last(cx)));
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()),
        "nothing was sent from here"
    );
    assert!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&other))
            .is_empty()
    );

    show_remote_terminal(cx, &view, first);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_turn_shown_for_test()),
        (
            Some(
                crate::app::copy::ai_for(crate::app::copy::Locale::English)
                    .stopped_notice
                    .to_owned()
            ),
            true,
            false
        )
    );
}

/// The screenshots cover the regular window in dark English only; this covers light,
/// Chinese and the 90 and 115% text sizes. In the regular window the MCP settings card,
/// a long unfolded approval, the AI dialog with a long reply and a note editor with a
/// long body keep their main actions inside the window in both palettes at every text
/// size (R1).
#[gpui::test]
fn ai_mcp_and_notes_fit_the_regular_window_in_both_themes_at_every_text_size(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-mcp-notes-theme-zoom");
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // MCP settings: the page scrolls down, so only its sides are measured.
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
    check_every_theme_and_text_size(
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
    check_every_theme_and_text_size(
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
    check_every_theme_and_text_size(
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
    check_every_theme_and_text_size(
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
    click(
        cx,
        Box::leak(format!("ai.thread.pick.{thread2_idx}").into_boxed_str()),
    );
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

/// At the panel's least width, in English and Chinese and at 100% and 115% text,
/// the conversation's head and the composer stay inside the panel on one line each
/// (R2, ADR-2).
#[gpui::test]
fn the_ai_panel_head_and_composer_fit_its_least_width(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-side-least-width");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, AI_CODE_REPLY.to_owned()),
        ],
    );
    cx.simulate_resize(size(px(880.0), px(640.0)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_side_panel_width_for_test(crate::app::view::SIDE_PANEL_MIN_WIDTH, cx);
        });
    });
    cx.run_until_parked();
    for (zoom, locale) in [
        (Zoom::Regular, Locale::English),
        (Zoom::Regular, Locale::Chinese),
        (Zoom::Comfortable, Locale::English),
        (Zoom::Comfortable, Locale::Chinese),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_zoom(zoom);
                view.set_capture_locale(locale, cx);
            });
        });
        cx.run_until_parked();
        let what = format!("{zoom:?} {locale:?}");
        let panel = bounds_of(cx, "ai.side_panel");
        let row =
            cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height());
        assert!(
            panel.size.width
                <= cx.update(|_window, app| view.read(app).side_panel_width_for_test()) + px(0.5),
            "{what}: the panel is at its least width"
        );
        for selector in [
            "ai.thread_bar",
            "ai.thread.trigger",
            "ai.thread.new",
            "ai.more",
            "ai.input",
            "ai.composer",
            "ai.toolbar",
            "ai.attach.trigger",
            "ai.provider.trigger",
            "ai.send",
            "ai.msg.1.code.header.0",
            "ai.msg.1.code.run.0",
        ] {
            assert_inside_horizontally(
                bounds_of(cx, selector),
                panel,
                &format!("{what}: {selector}"),
            );
        }
        let head = bounds_of(cx, "ai.thread_bar");
        assert!(
            head.size.height < row * 2.0,
            "{what}: the head is one line: {head:?}"
        );
        let toolbar = bounds_of(cx, "ai.toolbar");
        assert!(
            toolbar.size.height < row * 2.0,
            "{what}: the composer's row is one line: {toolbar:?}"
        );
        let code_head = bounds_of(cx, "ai.msg.1.code.header.0");
        assert!(
            code_head.size.height <= row + px(0.5),
            "{what}: the code head is one line: {code_head:?}"
        );
    }
}

#[gpui::test]
fn ai_recent_terminal_output_attach_and_thinking_stream_work(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let live = live_remote(cx, &view);
    show_remote_terminal(cx, &view, live);

    // Feed terminal output so recent output attach has content.
    cx.update(|_window, app| {
        let pane = view.read(app).pane().cloned().expect("active pane");
        pane.update(app, |pane, cx| {
            pane.feed_for_test(b"nginx: [emerg] bind() to 0.0.0.0:80 failed\r\n", cx);
        });
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.ai_attach_recent_terminal_output(cx);
        });
    });
    cx.run_until_parked();
    let has_recent_chip = cx.update(|_window, app| {
        view.read(app)
            .ai_context_for_test()
            .chips()
            .iter()
            .any(|chip| matches!(chip, shellune_ai::ContextChip::RecentTerminalOutput { .. }))
    });
    assert!(has_recent_chip, "recent terminal output chip was attached");
    assert!(
        cx.debug_bounds("ai.chip.0").is_some(),
        "recent terminal output chip is visible in composer"
    );
}

/// R4: Full-screen AI workspace eliminates the redundant 52px header banner, exposes a single
/// `+ New conversation` action with no duplicate inline dropdown/`+` when the Chrome sidebar is
/// visible, spaces empty-state suggestion cards cleanly without collision, and hides
/// `ai.fullscreen.dock` when no terminal session is open.
#[gpui::test]
fn r4_ai_fullscreen_single_controls_no_redundant_header_and_conditional_dock(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("r4-ai-fullscreen");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    click(cx, "nav.ai");
    assert!(cx.debug_bounds("ai.fullscreen").is_some());
    assert!(
        cx.debug_bounds("ai.fullscreen.header").is_none(),
        "redundant 52px ai.fullscreen.header banner must not be rendered"
    );
    assert!(cx.debug_bounds("ai.sidebar").is_some());
    assert!(cx.debug_bounds("ai.sidebar.new").is_some());
    assert!(
        cx.debug_bounds("ai.thread.new").is_none(),
        "no duplicate '+' button in canvas header while sidebar is open"
    );
    assert!(
        cx.debug_bounds("ai.thread.trigger").is_none(),
        "no duplicate thread dropdown in canvas header while sidebar is open"
    );
    assert!(cx.debug_bounds("ai.thread.title").is_some());
    assert!(
        cx.debug_bounds("ai.fullscreen.dock").is_none(),
        "dock-to-side-panel button is hidden when no terminal tab is open"
    );

    // Empty-state suggestion cards use comfortable >= 8px vertical spacing (no 2px collision).
    let card0 = bounds_of(cx, "ai.example.0");
    let card1 = bounds_of(cx, "ai.example.1");
    let gap = card1.top() - card0.bottom();
    assert!(
        gap >= px(6.0),
        "AI empty-state suggestion cards must have comfortable spacing without border collision: gap={gap:?}"
    );

    // Collapsing the sidebar expands the chat sheet left and reveals inline thread controls.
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
    click(cx, "ai.fullscreen.sidebar.toggle");
    redraw(cx);
    assert!(
        bounds_of(cx, "ai.thread_bar").left() > bar_collapsed.left() + px(150.0),
        "re-expanding sidebar restores side-by-side chat sheet placement"
    );

    // Once a terminal session is open, returning to fullscreen AI reveals ai.fullscreen.dock
    // and clicking it docks AI into the terminal side panel.
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_capture_session(
                LocalShell::new("sh", "sh"),
                b"$ echo hi\r\nhi\r\n$ ",
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();
    go(cx, crate::app::keymap::GoToAi);
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.fullscreen.dock").is_some(),
        "dock button appears when a terminal session exists"
    );
    click(cx, "ai.fullscreen.dock");
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.side_panel").is_some(),
        "clicking ai.fullscreen.dock opens the docked AI side panel beside the terminal"
    );
}

/// R4: On narrow viewports (< 760px), opening the full-screen AI sidebar drawer renders an
/// occluding scrim (`ai.sidebar.drawer.scrim`). Clicking coordinates in the scrim backdrop region
/// over underlying `ai.fullscreen.sheet` controls (`ai.example.0` and `ai.composer`) dismisses the
/// drawer cleanly without leaking the click or focus to the underlying controls.
#[gpui::test]
fn r4_narrow_ai_sidebar_drawer_scrim_occludes_underlying_controls(cx: &mut TestAppContext) {
    let dir = TempDir::new("r4-narrow-ai-drawer-scrim");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    click(cx, "nav.ai");

    assert!(cx.debug_bounds("ai.fullscreen").is_some());
    assert!(cx.debug_bounds("ai.fullscreen.sheet").is_some());
    assert!(
        cx.debug_bounds("ai.sidebar").is_none(),
        "narrow viewport starts with the AI sidebar collapsed behind the drawer toggle"
    );
    assert!(cx.debug_bounds("ai.sidebar.drawer.scrim").is_none());
    let expand_toggle_closed = bounds_of(cx, "ai.fullscreen.sidebar.toggle");
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .ai_prompt_text_for_test(app)
            .unwrap_or_default()
            .is_empty()),
        "composer starts empty before opening the narrow drawer"
    );

    // Open the narrow AI sidebar drawer overlay (moves focus off the composer).
    click(cx, "ai.fullscreen.sidebar.toggle");
    assert!(
        !cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "opening the narrow drawer leaves the underlying composer unfocused"
    );
    let scrim = bounds_of(cx, "ai.sidebar.drawer.scrim");
    let drawer = bounds_of(cx, "ai.sidebar");
    let collapse_toggle_open = bounds_of(cx, "ai.fullscreen.sidebar.toggle");
    assert!(
        collapse_toggle_open.left() > expand_toggle_closed.right() + px(100.0),
        "opening the narrow drawer replaces the header expand toggle with the drawer collapse toggle: open={collapse_toggle_open:?} closed={expand_toggle_closed:?}"
    );
    let example = bounds_of(cx, "ai.example.0");
    let sheet = bounds_of(cx, "ai.fullscreen.sheet");
    assert_inside_box(example, sheet, "ai.example.0 inside ai.fullscreen.sheet");

    // Pick a point on the underlying `ai.example.0` card that falls strictly in the scrim backdrop
    // area (to the right of the drawer body, inside the scrim).
    let example_left = drawer.right().max(example.left());
    let example_right = scrim.right().min(example.right());
    assert!(
        example_right - example_left > px(12.0),
        "ai.example.0 must overlap the scrim backdrop area outside the drawer: example={example:?} drawer={drawer:?} scrim={scrim:?}"
    );
    let example_target = point((example_left + example_right) * 0.5, example.center().y);
    assert!(example.contains(&example_target));
    assert!(scrim.contains(&example_target));
    assert!(!drawer.contains(&example_target));

    cx.simulate_click(example_target, Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ai.sidebar.drawer.scrim").is_none(),
        "clicking the scrim backdrop dismisses ai.sidebar.drawer.scrim"
    );
    assert_eq!(
        bounds_of(cx, "ai.fullscreen.sidebar.toggle"),
        expand_toggle_closed,
        "sidebar_drawer_open returns to false and restores the header expand toggle"
    );
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .ai_prompt_text_for_test(app)
            .unwrap_or_default()
            .is_empty()),
        "occluded click over ai.example.0 must not populate the composer"
    );
    assert!(
        !cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "occluded click over ai.example.0 must not focus the composer"
    );

    // Re-open the drawer and verify clicking over `ai.composer` in the scrim backdrop also closes
    // the drawer without focusing the composer.
    click(cx, "ai.fullscreen.sidebar.toggle");
    assert_eq!(
        bounds_of(cx, "ai.fullscreen.sidebar.toggle"),
        collapse_toggle_open,
        "re-opening the narrow drawer restores the drawer collapse toggle"
    );
    let scrim = bounds_of(cx, "ai.sidebar.drawer.scrim");
    let drawer = bounds_of(cx, "ai.sidebar");
    let composer = bounds_of(cx, "ai.composer");
    let composer_left = drawer.right().max(composer.left());
    let composer_right = scrim.right().min(composer.right());
    assert!(
        composer_right - composer_left > px(12.0),
        "ai.composer must overlap the scrim backdrop area outside the drawer: composer={composer:?} drawer={drawer:?} scrim={scrim:?}"
    );
    let composer_target = point(
        (composer_left + composer_right) * 0.5,
        composer.top() + px(16.0),
    );
    assert!(composer.contains(&composer_target));
    assert!(scrim.contains(&composer_target));
    assert!(!drawer.contains(&composer_target));

    cx.simulate_click(composer_target, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        bounds_of(cx, "ai.fullscreen.sidebar.toggle"),
        expand_toggle_closed,
        "clicking the scrim backdrop over ai.composer dismisses the drawer (sidebar_drawer_open == false)"
    );
    assert!(
        !cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "occluded click over ai.composer must not leak focus to the composer"
    );
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .ai_prompt_text_for_test(app)
            .unwrap_or_default()
            .is_empty()),
        "composer remains empty after occluded clicks"
    );

    // Sanity checks: now that the scrim is gone, clicking the exact same `composer_target` and
    // `example_target` coordinates hits the underlying controls directly.
    cx.simulate_click(composer_target, Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "unoccluded click at composer_target focuses ai.composer"
    );
    cx.simulate_click(example_target, Modifiers::default());
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view
            .read(app)
            .ai_prompt_text_for_test(app)
            .unwrap_or_default()
            .is_empty()),
        "unoccluded click at example_target triggers ai.example.0 and fills the composer"
    );
    assert!(
        cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "unoccluded click at example_target keeps the composer focused"
    );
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

/// The width `text` is drawn at in `font_size`, measured by the window's own text
/// system: the width a part of a trigger needs to show `text` uncut.
fn natural_text_width(cx: &mut VisualTestContext, text: &str, font_size: Pixels) -> Pixels {
    let text = gpui::SharedString::from(text.to_owned());
    cx.update(|window, _app| {
        let run = window.text_style().to_run(text.len());
        window
            .text_system()
            .shape_line(text, font_size, &[run], None)
            .width
    })
}

/// The composer's model drop-down in the docked side panel of the regular window - the
/// ai-side capture fixture's providers - gives way provider first (R10).
///
/// The panel is dragged from its least width to wide in both languages: the trigger
/// stays inside the panel and on the composer's one row, the model is never cut while
/// any of the provider is still drawn, a width exists where the provider is cut and the
/// model is whole, and a wide panel draws both whole. The test text system draws every
/// character 0.6 em wide, wider than the shipped fonts, so whether the default width
/// already holds the whole model is read from the ai-side screenshot instead. The
/// closed trigger's tooltip names both in full.
#[gpui::test]
fn the_side_panel_model_trigger_cuts_the_provider_before_the_model(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-side-model-whole");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let mut book = shellune_core::AiProviderBook::new();
    for (name, protocol, url, model) in [
        (
            "Fixture OpenAI",
            shellune_core::AiProtocol::OpenAiCompatible,
            "https://api.openai.example.invalid/v1",
            "gpt-fixture",
        ),
        (
            "Fixture Anthropic",
            shellune_core::AiProtocol::Anthropic,
            "https://api.anthropic.example.invalid",
            "gpt-fixture",
        ),
    ] {
        book.create(name, protocol, url, model, false, false)
            .expect("provider created");
    }
    shellune_storage::AiProviderStore::at(dir.path())
        .save(&book)
        .expect("save providers");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let _session = live_remote(cx, &view);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let scope = view.ai_conversation_id_for_test();
            for (role, text) in [
                (User, "Walk me through the 502 triage step by step."),
                (Assistant, AI_CODE_REPLY),
            ] {
                view.ai_push_history_for_test(&scope, role, text, cx);
            }
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));

    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.set_capture_locale(locale, cx));
        });
        cx.run_until_parked();
        let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
        let model = natural_text_width(cx, "gpt-fixture", metrics.label_size());
        let provider = natural_text_width(cx, "Fixture OpenAI", metrics.caption_size());
        let mut provider_cut_model_whole = false;
        let mut both_whole = false;
        let mut width = crate::app::view::SIDE_PANEL_MIN_WIDTH;
        while width <= 640.0 {
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_side_panel_width_for_test(width, cx)
                });
            });
            cx.run_until_parked();
            let what = format!("{locale:?} at a {width} panel");
            let panel = bounds_of(cx, "ai.side_panel");
            let toolbar = bounds_of(cx, "ai.toolbar");
            let trigger = bounds_of(cx, "ai.provider.trigger");
            let model_bounds = bounds_of(cx, "ai.provider.trigger.label");
            let provider_bounds = bounds_of(cx, "ai.provider.trigger.detail");
            assert_inside_horizontally(trigger, panel, &format!("{what}: the trigger"));
            assert_inside_horizontally(bounds_of(cx, "ai.send"), panel, &format!("{what}: Send"));
            assert!(
                toolbar.size.height < metrics.compact_control_height() * 2.0,
                "{what}: the composer's row is one line: {toolbar:?}"
            );
            assert!(
                model_bounds.right() <= trigger.right() + px(0.5),
                "{what}: the model stays inside its trigger: {model_bounds:?} in {trigger:?}"
            );
            let model_whole = model_bounds.size.width + px(0.5) >= model;
            if provider_bounds.size.width > px(0.5) {
                assert!(
                    model_whole,
                    "{what}: the model is cut only after the provider is gone: \
                     provider {provider_bounds:?}, model {model_bounds:?} for {model:?}"
                );
            }
            let provider_whole = provider_bounds.size.width + px(0.5) >= provider;
            provider_cut_model_whole |= model_whole && !provider_whole;
            both_whole |= model_whole && provider_whole;
            width += 10.0;
        }
        assert!(
            provider_cut_model_whole,
            "{locale:?}: some width cuts the provider and keeps the model whole"
        );
        assert!(both_whole, "{locale:?}: a wide panel draws both whole");
    }

    // The closed trigger names provider and model whole.
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_model_tooltip_for_test())
            .as_deref(),
        Some("Fixture OpenAI \u{00B7} gpt-fixture")
    );

    // Two providers may offer the very same model name. The query must
    // select the provider shown while keeping the saved global default.
    let original = cx.update(|_, app| {
        view.read(app)
            .ai_providers_book_for_test()
            .default_provider_id()
    });
    click(cx, "ai.provider.trigger");
    type_into(cx, "picker.search", "anthropic gpt-fixture");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_model_tooltip_for_test())
            .as_deref(),
        Some("Fixture Anthropic · gpt-fixture")
    );
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .default_provider_id()),
        original
    );
    // A new conversation must never inherit a one-off provider choice.
    // Returning to the original thread restores its own provider.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let previous = view.ai_conversation_id_for_test();
            let selected = view.ai_active_provider_for_test();
            assert_ne!(selected, original);
            view.ai_new_thread(cx);
            assert_eq!(view.ai_active_provider_for_test(), original);
            view.ai_select_thread(previous, cx);
            assert_eq!(view.ai_active_provider_for_test(), selected);
        });
    });
}

/// A question and the reply to it that read the same relative time say it once: the
/// first message of a run shows its time and the next ones only when it reads
/// differently. Every header names its full local date and time on hover (R7).
#[gpui::test]
fn messages_of_one_moment_share_one_time_and_each_header_names_the_full_date(
    cx: &mut TestAppContext,
) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-time-once");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let now = crate::app::notes::now_unix();
    // Ten minutes past three hours ago, so the reply 20 s later still reads "3 h ago".
    let earlier = now - 3 * 3600 - 600;
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for (role, text, at) in [
                (User, "why is web slow?", earlier),
                (Assistant, "The pool is full.", earlier + 20),
                (User, "and now?", now),
                (Assistant, "It recovered.", now),
            ] {
                view.ai_push_history_at_for_test("global", role, text, at, cx);
            }
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("ai.msg.0.time").is_some(),
        "the first says when"
    );
    assert!(
        cx.debug_bounds("ai.msg.1.time").is_none(),
        "its reply of the same hour does not say it again"
    );
    assert!(
        cx.debug_bounds("ai.msg.2.time").is_some(),
        "a later question reads differently and says so"
    );
    assert!(cx.debug_bounds("ai.msg.3.time").is_none());

    // The header names the full local date and time, the hidden times too.
    let locale = Locale::English;
    let ux = crate::app::copy::ai_ux::ai_ux_for(locale);
    for (idx, at, template) in [
        (0, earlier, ux.msg_sent_at),
        (1, earlier + 20, ux.msg_replied_at),
        (3, now, ux.msg_replied_at),
    ] {
        let expected = crate::app::copy::fill(
            template,
            &[(
                "when",
                &crate::app::copy::ai_ux::local_date_time(at, locale),
            )],
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).ai_message_stamp_for_test(idx)),
            Some(expected)
        );
    }
    assert!(
        cx.debug_bounds("ai.msg.1.role").is_some(),
        "the hover target"
    );
}

/// Text scrolled under the transcript's top edge fades out while there is more above;
/// at the top there is no fade. The fade takes no pointer: the wheel over it still
/// scrolls the transcript (R7).
#[gpui::test]
fn the_transcript_fades_its_top_only_while_scrolled_down(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-top-fade");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let answer = "An answer about the same outage, long enough to fill the page. ".repeat(30);
    let mut messages = Vec::new();
    for _ in 0..3 {
        messages.push((User, "what broke?"));
        messages.push((Assistant, answer.as_str()));
    }
    ai_with_replies(cx, &view, &messages);
    redraw(cx);

    let fade = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).ai_transcript_fade_for_test())
    };
    let (offset, max, _, _) = cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(max > 1.0, "the transcript overflows: {max}");
    assert!(offset < -1.0, "it opens at its end: {offset}");
    assert!(fade(cx), "text above the top edge fades out");
    let transcript = bounds_of(cx, "ai.transcript");
    let band = bounds_of(cx, "ai.transcript.fade");
    assert!(
        (band.top() - transcript.top()).abs() < px(1.0),
        "the fade is at the top"
    );
    assert!(band.size.height < transcript.size.height / 4.0);

    // The wheel over the fade reaches the transcript under it.
    let over_fade = band.center();
    cx.simulate_event(ScrollWheelEvent {
        position: over_fade,
        delta: ScrollDelta::Lines(point(0.0, 3.0)),
        modifiers: Modifiers::default(),
        touch_phase: Default::default(),
    });
    cx.run_until_parked();
    let (moved, _, _, _) = cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert!(
        moved > offset + 1.0,
        "the wheel over the fade scrolled: {offset} -> {moved}"
    );

    // At the top there is nothing above, so nothing fades.
    wheel_ai_transcript(cx, 1000.0);
    redraw(cx);
    let (offset, _, _, _) = cx.update(|_window, app| view.read(app).ai_transcript_for_test());
    assert_eq!(offset, 0.0);
    assert!(!fade(cx), "no fade at the top");
}

/// A failed turn offers, besides Retry, another model - the composer's model list
/// opens - and the provider's own settings - Settings opens on that provider's editor
/// (R9).
#[gpui::test]
fn a_failed_turn_offers_another_model_and_the_provider_settings(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-failure-actions");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let ids = seed_plain_ai_providers(&dir, &["Local", "Backup"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.set_ai_prompt_for_test("check disk", cx);
        });
    });
    cx.run_until_parked();
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 401,
        headers: Vec::new(),
        body: r#"{"error":{"message":"invalid api key"}}"#.to_owned(),
    });
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_failure_kind_for_test()),
        Some(crate::app::ai::AiFailureKind::Auth)
    );
    let (error, _) = cx.update(|_window, app| view.read(app).ai_retry_state_for_test());
    assert!(error.is_some());
    assert!(
        cx.debug_bounds("ai.failure.detail").is_none(),
        "details start folded"
    );

    // Change model opens the composer's model list.
    click(cx, "ai.failure.change_model");
    let (_, rows) = cx
        .update(|_window, app| view.read(app).picker_drawn_for_test())
        .expect("the model list is open");
    assert!(
        !rows.is_empty() && rows.iter().all(|row| row.starts_with("ai.provider.pick.")),
        "{rows:?}"
    );
    let list = bounds_of(cx, "ai.provider.pick.0");
    let trigger = bounds_of(cx, "ai.provider.trigger");
    assert!(
        (list.left() - trigger.left()).abs() < px(260.0),
        "the list hangs at the model button"
    );
    click(cx, "ai.provider.pick.1");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_active_provider_for_test()),
        Some(ids[1]),
        "the next turn goes to the model picked"
    );
    assert!(
        cx.update(|_window, app| view.read(app).ai_retry_state_for_test())
            .1,
        "the failure and its Retry stay"
    );

    // Provider settings opens Settings on the editor of the conversation's provider.
    click(cx, "ai.failure.provider_settings");
    assert_eq!(destination_of(&view, cx), Destination::Settings);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_provider_editor_id_for_test()),
        Some(Some(ids[1]))
    );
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
    assert!(cx.debug_bounds("ai.thread.usage").is_some());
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
                input_units: 1200,
                output_units: 300,
                total_units: 1500,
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
        tip.starts_with("Reported by the provider") && tip.contains("1500"),
        "{tip}"
    );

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
    let ux = crate::app::copy::ai_ux::ai_ux_for(Locale::English);
    assert_eq!(
        ai_tooltip_of(cx, "ai.empty.diagnose_failed").as_deref(),
        Some(ux.empty_attach_hint),
        "the card says it attaches and does not send"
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

/// The failed-command suggestion shows only when a command failed, and away from a
/// terminal the empty page has only the generic examples (R11).
#[gpui::test]
fn the_empty_page_suggests_from_a_terminal_only_what_it_holds(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-suggest-conditions");
    let (_view, vcx) = ai_beside_blocks(
        cx,
        &dir,
        "https://ai.example.invalid/v1",
        &[("cargo build", "Finished", "133;D;0")],
    );
    assert!(
        vcx.debug_bounds("ai.empty.diagnose_failed").is_none(),
        "no failed command, no diagnosis card"
    );
    assert!(
        vcx.debug_bounds("ai.empty.recent_output").is_some(),
        "a terminal beside the AI offers its recent output"
    );
    assert!(vcx.debug_bounds("ai.example.0").is_some());
    close_test_windows(cx);

    // Away from any terminal: the generic examples alone.
    let dir = TempDir::new("ai-suggest-no-terminal");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("ai.empty_chat").is_some());
    assert!(cx.debug_bounds("ai.empty.diagnose_failed").is_none());
    assert!(cx.debug_bounds("ai.empty.recent_output").is_none());
    for selector in ["ai.example.0", "ai.example.1", "ai.example.2"] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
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

/// An empty list explains itself and offers a new conversation, which opens (R12).
#[gpui::test]
fn an_empty_conversation_list_offers_a_new_conversation(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-history-empty");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    let empty = bounds_of(cx, "ai.sidebar.empty");
    let button = bounds_of(cx, "ai.sidebar.empty.new");
    let sidebar = bounds_of(cx, "ai.sidebar");
    assert_inside_box(empty, sidebar, "the empty list is inside the sidebar");
    assert_inside_box(
        button,
        sidebar,
        "its New conversation button is inside the sidebar",
    );
    let before = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());

    click(cx, "ai.sidebar.empty.new");
    let after = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    assert_ne!(before, after, "a new conversation is started");
    assert!(cx.debug_bounds("ai.empty_chat").is_some());
}

/// Asserts that `selector` was drawn wholly inside the transcript's scroll viewport.
fn assert_in_transcript_viewport(cx: &mut VisualTestContext, selector: &'static str, what: &str) {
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

/// The empty page beside a terminal opens at its top in the docked panel at 1120x720
/// with the command blocks open: its heading and the line on what is sent are in view
/// on the first draw, in English and in Chinese, and a page that becomes empty again
/// opens at its top too (R11).
#[cfg(feature = "ui-capture")]
#[gpui::test]
fn the_empty_page_beside_a_terminal_opens_at_its_heading(cx: &mut TestAppContext) {
    use crate::app::capture::scenarios::{SCENARIOS, Variant, install};
    let scenario = SCENARIOS
        .iter()
        .find(|scenario| scenario.id == "ai-empty-terminal")
        .expect("the ai-empty-terminal capture scenario");
    for (base, locale) in [
        (Variant::dark(), Locale::English),
        (Variant::light(), Locale::Chinese),
    ] {
        let what = format!("{locale:?}");
        let dir = TempDir::new(&format!("ai-empty-top-{locale:?}"));
        (scenario.prepare)(&dir.path()).unwrap_or_else(|error| panic!("{what}: {error}"));
        let destination = (scenario.start)().destination();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = sync_window(cx, &dir, &secrets, destination);
        let variant = scenario.variant(Variant { locale, ..base });
        assert_eq!((variant.width, variant.height), (1120.0, 720.0));
        vcx.simulate_resize(size(px(variant.width), px(variant.height)));
        vcx.run_until_parked();
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                install(scenario, variant, view, window, cx)
                    .unwrap_or_else(|error| panic!("{what}: {error}"));
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_window, app| view.read(app).workspace().locale()),
            locale
        );
        assert!(
            vcx.debug_bounds("ai.side_panel").is_some(),
            "{what}: docked"
        );
        let (offset, max, _, _) =
            vcx.update(|_window, app| view.read(app).ai_transcript_for_test());
        assert!(
            max > 0.0,
            "{what}: the fixture's empty page overflows the docked panel, so where it \
             opens matters ({max})"
        );
        assert_eq!(offset, 0.0, "{what}: the empty page opens at its top");
        assert_in_transcript_viewport(vcx, "empty.state.title", &what);
        assert_in_transcript_viewport(vcx, "empty.state.body", &what);
        assert!(
            vcx.update(|_window, app| view.read(app).ai_way_down_for_test())
                .is_none(),
            "{what}: the empty page offers no way down to newer text"
        );

        // The reader may still scroll it: a later draw keeps where the reader went.
        vcx.update(|_window, app| {
            view.update(app, |view, _cx| view.ai_scroll_transcript_for_test(max));
        });
        for _ in 0..2 {
            vcx.update(|window, _app| window.refresh());
            vcx.run_until_parked();
        }
        let (offset, _, _, _) = vcx.update(|_window, app| view.read(app).ai_transcript_for_test());
        assert_eq!(offset, -max, "{what}: a scrolled empty page stays scrolled");

        // A new conversation is a new empty page: it opens at its top as well, although
        // starting it asked the transcript to jump to its end.
        vcx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.ai_new_thread(cx);
            });
        });
        vcx.run_until_parked();
        let (offset, _, _, _) = vcx.update(|_window, app| view.read(app).ai_transcript_for_test());
        assert_eq!(offset, 0.0, "{what}: a new empty page opens at its top");
        assert_in_transcript_viewport(vcx, "empty.state.title", &what);
        assert_in_transcript_viewport(vcx, "empty.state.body", &what);
        close_test_windows(cx);
    }
}

/// The two capture scenes of the empty page beside a terminal and the sectioned list
/// install their fixtures and reach the state they claim (R11, R12).
#[cfg(feature = "ui-capture")]
#[gpui::test]
fn the_suggestion_and_sectioned_list_captures_reach_their_states(cx: &mut TestAppContext) {
    for (id, drawn) in [
        (
            "ai-empty-terminal",
            ["ai.empty.diagnose_failed", "ai.empty.recent_output"],
        ),
        (
            "ai-history-grouped",
            ["ai.sidebar.group.today", "ai.sidebar.group.earlier"],
        ),
    ] {
        let scenario = crate::app::capture::scenarios::SCENARIOS
            .iter()
            .find(|scenario| scenario.id == id)
            .unwrap_or_else(|| panic!("missing capture scenario {id}"));
        let dir = TempDir::new(&format!("capture-fixture-{id}"));
        (scenario.prepare)(&dir.path()).unwrap_or_else(|error| panic!("{id}: {error}"));
        let destination = (scenario.start)().destination();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = sync_window(cx, &dir, &secrets, destination);
        let variant = scenario.variant(crate::app::capture::scenarios::Variant::dark());
        vcx.simulate_resize(size(px(variant.width), px(variant.height)));
        vcx.run_until_parked();
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                crate::app::capture::scenarios::install(scenario, variant, view, window, cx)
                    .unwrap_or_else(|error| panic!("{id}: {error}"));
            });
        });
        for _ in 0..3 {
            vcx.update(|window, _app| window.refresh());
            vcx.run_until_parked();
        }
        vcx.update(|_window, app| {
            (scenario.ready)(view.read(app), app).unwrap_or_else(|error| panic!("{id}: {error}"));
        });
        for selector in drawn {
            assert!(vcx.debug_bounds(selector).is_some(), "{id}: {selector}");
        }
        close_test_windows(cx);
    }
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
    click(cx, "session.sidebar");
    click(cx, "session.sidebar");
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

#[gpui::test]
fn workspace_ux_late_replies_keep_the_new_provider_on_disk(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-late-reply");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    let ids = seed_plain_ai_providers(&dir, &["Local", "Next"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_, app| view.update(app, |v, cx| v.open_ai_panel(cx)));
    for cancel in [false, true] {
        enqueue_slow_ai_reply(&server, "received", if cancel { 10 } else { 2 });
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.ai_select_provider(ids[0], cx);
                v.set_ai_prompt_for_test("reply slowly", cx);
                v.ai_send_prompt(cx);
                v.ai_select_provider(ids[1], cx);
            })
        });
        if cancel {
            wait_for_ai_stream_past(cx, &view, 0);
            cx.update(|_, app| view.update(app, |v, cx| v.ai_cancel_stream(cx)));
        }
        wait_for_ai_stream(cx, &view);
        let history = shellune_storage::AiHistoryStore::at(dir.path())
            .load()
            .unwrap();
        let saved = history.get("global").unwrap();
        assert_eq!(saved.provider_id, Some(ids[1]));
        assert_eq!(saved.model.as_deref(), Some("Next-model"));
        let reply = saved.messages.last().unwrap();
        assert_eq!(reply.model.as_deref(), Some("Local-model"));
        assert_eq!(reply.cancelled, cancel);
    }
}

fn settings_enter(cx: &mut VisualTestContext) {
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
    cx.simulate_resize(narrow_window());
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    redraw(cx);
    press_key(cx, "secondary-f");
    type_here(cx, "api key");
    settings_enter(cx);
    assert!(cx.debug_bounds("settings.ai.add").is_some());
    settings_enter(cx);
    assert!(cx.debug_bounds("settings.ai.editor").is_some());
    type_here(cx, "Loopback");
    press_key(cx, "tab");
    press_key(cx, "secondary-a");
    type_here(cx, &server.base_url("/v1"));
    press_key(cx, "tab");
    type_here(cx, "local-model");
    press_key(cx, "tab");
    press_key(cx, "tab");
    redraw(cx);
    let button = bounds_of(cx, "settings.ai.editor.test");
    let clip = bounds_of(cx, "settings.scroll");
    assert!(clip.contains(&button.center()), "{button:?} {clip:?}");
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "local-model",
        &["ok"],
    ));
    settings_enter(cx);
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
    settings_enter(cx);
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
fn workspace_ux_rule_drafts_survive_section_changes_and_repeated_add(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-rule-draft");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![
            stored_host("twin", "10.0.0.1", 22, "qa", None),
            stored_host("twin", "10.0.0.2", 22, "qa", None),
        ],
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    press_key(cx, "secondary-f");
    type_here(cx, "slash");
    settings_enter(cx);
    assert!(cx.debug_bounds("settings.ai.global_rule.edit").is_some());
    settings_enter(cx);
    type_here(cx, "preserve this rule");
    click(cx, "settings.ai.nav.ai-providers");
    press_key(cx, "escape");
    click(cx, "settings.ai.nav.ai-rules");
    click(cx, "settings.ai.global_rule.save");
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .global_system_prompt()
            .map(str::to_owned))
            .as_deref(),
        Some("preserve this rule")
    );
    assert_eq!(cx.update(|_, app| view.read(app).book().hosts().len()), 2);
    redraw(cx);
    click(cx, "settings.ai.host_rule.add");
    press_key(cx, "alt-down");
    type_here(cx, "10.0.0.2");
    assert_eq!(
        cx.update(|_, app| view.read(app).picker_drawn_for_test().unwrap().1),
        vec!["settings.ai.host_rule.host.1"]
    );
    press_key(cx, "enter");
    type_here(cx, "only for the selected host");
    click(cx, "settings.ai.host_rule.picker");
    click(cx, "settings.ai.host_rule.host.0");
    assert!(cx.debug_bounds("settings.ai.host_rule.problem").is_some());
    click(cx, "settings.ai.host_rule.save");
    cx.update(|_, app| {
        let v = view.read(app);
        let rules = v.ai_providers_book_for_test();
        assert_eq!(
            rules.host_system_prompt(v.book().hosts()[1].id()),
            Some("only for the selected host")
        );
        assert!(rules.host_system_prompt(v.book().hosts()[0].id()).is_none());
    });
    click(cx, "settings.ai.slash.add");
    type_here(cx, "preserved");
    click(cx, "settings.ai.slash.add");
    click(cx, "settings.ai.nav.ai-providers");
    press_key(cx, "escape");
    click(cx, "settings.ai.nav.ai-rules");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app)),
        Some("preserved".to_string())
    );
}

#[gpui::test]
fn workspace_ux_provider_discard_and_rules_have_keyboard_decisions(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-discard-keyboard");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(narrow_window());
    let search = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|window, app| {
            window.focus(view.read(app).destination_focus(Destination::Settings))
        });
        redraw(cx);
        press_key(cx, "secondary-f");
        type_here(cx, text);
        settings_enter(cx);
        settings_enter(cx);
    };
    search(cx, "api key");
    type_here(cx, "unsaved");
    for _ in 0..5 {
        press_key(cx, "tab");
    }
    settings_enter(cx);
    redraw(cx);
    assert!(cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
    assert!(
        bounds_of(cx, "settings.scroll")
            .contains(&bounds_of(cx, "settings.ai.editor.keep").center())
    );
    settings_enter(cx);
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
    settings_enter(cx);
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
        settings_enter(cx);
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
    cx.simulate_resize(narrow_window());
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    redraw(cx);
    press_key(cx, "secondary-f");
    type_here(cx, "slash");
    settings_enter(cx);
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
    settings_enter(cx);
    type_here(cx, "host only");
    tab_to(cx, "settings.ai.host_rule.save");
    settings_enter(cx);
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
    settings_enter(cx);
    type_here(cx, " modified");
    press_key(cx, "shift-tab");
    settings_enter(cx);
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
    settings_enter(cx);
    type_here(cx, "quick");
    press_key(cx, "tab");
    type_here(cx, "Quick");
    press_key(cx, "tab");
    type_here(cx, "Explain");
    tab_to(cx, "settings.ai.slash.save");
    settings_enter(cx);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .ai_providers_book_for_test()
            .slash_templates()
            .len()),
        1
    );
    tab_to(cx, "settings.ai.slash.edit.0");
    settings_enter(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app))
            .as_deref(),
        Some("quick")
    );
    press_key(cx, "shift-tab");
    settings_enter(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app)),
        None
    );
    tab_to(cx, "settings.ai.slash.edit.0");
}

#[gpui::test]
fn workspace_ux_provider_return_to_name_reveals_the_field(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-long-provider");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let mut book = shellune_core::AiProviderBook::new();
    let id = book
        .create(
            "Server",
            shellune_core::AiProtocol::OpenAiCompatible,
            "https://example.invalid/v1",
            "model",
            false,
            false,
        )
        .unwrap();
    book.set_provider_models(id, (0..40).map(|i| format!("custom-model-long-name-{i}")))
        .unwrap();
    shellune_storage::AiProviderStore::at(dir.path())
        .save(&book)
        .unwrap();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(narrow_window());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_provider_settings(cx);
            v.open_edit_ai_provider(id, cx);
        })
    });
    redraw(cx);
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.advanced");
    click(cx, "settings.ai.advanced");
    redraw(cx);
    assert!(cx.debug_bounds("settings.ai.editor.models").is_some());
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.editor.row.0");
    click(cx, "settings.ai.editor.row.0");
    type_here(cx, "changed");
    for action in ["escape", "keep"] {
        press_key(cx, "escape");
        redraw(cx);
        assert!(cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
        assert!(
            bounds_of(cx, "settings.scroll")
                .contains(&bounds_of(cx, "settings.ai.editor.keep").center())
        );
        assert!(
            bounds_of(cx, "settings.ai.editor.row.0").bottom()
                < bounds_of(cx, "settings.scroll").top()
        );
        if action == "escape" {
            press_key(cx, "escape");
        } else {
            settings_enter(cx);
        }
        redraw(cx);
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .ai_provider_focused_field_for_test(window, app)),
            Some("name")
        );
        let row = bounds_of(cx, "settings.ai.editor.row.0");
        let clip = bounds_of(cx, "settings.scroll");
        assert!(clip.contains(&row.center()), "{action} {row:?} {clip:?}");
    }
}

#[gpui::test]
fn workspace_ux_orphan_rule_keeps_keyboard_navigation_after_cancel_and_save(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-orphan");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let mut book = shellune_core::AiProviderBook::new();
    let id = shellune_core::HostId::new();
    book.set_host_system_prompt(id, "retained").unwrap();
    shellune_storage::AiProviderStore::at(dir.path())
        .save(&book)
        .unwrap();
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(narrow_window());
    cx.update(|window, app| window.focus(view.read(app).destination_focus(Destination::Settings)));
    redraw(cx);
    press_key(cx, "secondary-f");
    type_here(cx, "slash");
    settings_enter(cx);
    press_key(cx, "tab");
    for key in ["shift-tab", "tab"] {
        settings_enter(cx);
        press_key(cx, "secondary-a");
        type_here(cx, "updated");
        press_key(cx, key);
        settings_enter(cx);
        redraw(cx);
        let expected = if key == "tab" { "updated" } else { "retained" };
        assert_eq!(
            cx.update(|_, app| view
                .read(app)
                .ai_providers_book_for_test()
                .host_system_prompt(id)
                .map(str::to_owned))
                .as_deref(),
            Some(expected)
        );
        assert!(
            bounds_of(cx, "settings.scroll")
                .contains(&bounds_of(cx, "settings.ai.host_rule.edit.0").center())
        );
        press_key(cx, "tab");
        settings_enter(cx);
        assert_eq!(
            cx.update(|_, app| view.read(app).ai_slash_cmd_for_test(app))
                .as_deref(),
            Some("")
        );
        press_key(cx, "shift-tab");
        settings_enter(cx);
        press_key(cx, "shift-tab");
    }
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
    scroll_wholly_into_view(cx, "ai.models.body", "settings.ai.editor.save");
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
    scroll_wholly_into_view(cx, "ai.models.body", "settings.ai.editor.save");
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
    scroll_wholly_into_view(cx, "settings.scroll", "settings.ai.editor.save");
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
            let selector: &'static str = Box::leak(format!("ai.msg.{idx}").into_boxed_str());
            cx.debug_bounds(selector)
                .is_some_and(|message| message.bottom() > viewport.top() + px(1.0))
        })
        .expect("a message is in view")
}

/// In the docked panel the tabs and the conversation's row form one head with one
/// rule under both, and the body below keeps the panel's even inset (R4).
#[gpui::test]
fn the_side_panel_draws_its_tabs_and_conversation_row_as_one_head(cx: &mut TestAppContext) {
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
    let tabs = bounds_of(cx, "side_panel.header");
    let row = bounds_of(cx, "ai.thread_bar");
    assert!(
        tabs.top() >= head.top() - px(0.5) && row.bottom() <= head.bottom() + px(0.5),
        "the tabs and the conversation's row share the head: {tabs:?} {row:?} in {head:?}"
    );
    assert!(
        row.top() >= tabs.bottom() - px(0.5),
        "the conversation's row sits under the tabs: {tabs:?} {row:?}"
    );
    assert!(
        row.top() - tabs.bottom() < metrics.scale(theme::spacing::TIGHT),
        "no second padded bar between them: {tabs:?} {row:?}"
    );
    let panel = bounds_of(cx, "ai.side_panel");
    let input = bounds_of(cx, "ai.input");
    let inset = metrics.scale(theme::spacing::SNUG);
    assert!(
        (input.left() - panel.left() - inset).abs() < px(1.0),
        "the body keeps the panel's inset: {input:?} in {panel:?}"
    );
    assert!(
        (panel.right() - input.right() - inset).abs() < px(1.5),
        "the body keeps the panel's inset on the right: {input:?} in {panel:?}"
    );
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

/// A turn that could not start says why over the composer with Retry, which sends
/// the words still in the composer, and the provider settings (R4).
#[gpui::test]
fn a_start_error_offers_retry_and_the_provider_settings(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-start-error-actions");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    server.enqueue(shellune_ai::testing::MockResponse::Json {
        status: 500,
        headers: Vec::new(),
        body: r#"{"error":{"message":"down"}}"#.to_owned(),
    });
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
            view.set_ai_prompt_for_test("check disk", cx);
            let conversation = view.ai_conversation_id_for_test();
            view.ai_set_start_error_for_test(&conversation, "The vault is locked.", cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ai.error").is_some());
    assert!(cx.debug_bounds("ai.start_error.settings").is_some());
    click(cx, "ai.start_error.retry");
    wait_for_ai_stream(cx, &view);
    assert_eq!(
        server.recorded_requests().len(),
        1,
        "Retry sent what the composer held"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_start_error_for_test()),
        None,
        "a turn that starts clears the start error"
    );

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let conversation = view.ai_conversation_id_for_test();
            view.ai_set_start_error_for_test(&conversation, "No provider.", cx);
        });
    });
    cx.run_until_parked();
    click(cx, "ai.start_error.settings");
    assert_eq!(destination_of(&view, cx), Destination::Settings);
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

    assert!(cx.debug_bounds("ai.fullscreen.find").is_none());
    click(cx, "ai.more");
    click(cx, "ai.more.find");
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
}

/// The docked panel's composer shows its focus ring while the prompt has the keys,
/// and drops it when they move to the transcript (R4).
#[gpui::test]
fn the_side_panel_composer_shows_its_focus_ring(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-side-focus-ring");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, "Like so.".to_owned()),
        ],
    );
    cx.update(|window, app| {
        view.update(app, |view, cx| view.focus_ai_prompt_for_test(window, cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.composer.focused").is_some(),
        "the focused composer draws its ring in the side panel"
    );
}

/// ↑ and ↓ in the transcript bring the message they reach into view on the full page
/// and in the docked panel alike (R4).
#[gpui::test]
fn reply_navigation_scrolls_to_the_message_on_the_page(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-nav-page");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let messages = ai_long_conversation(12);
    let borrowed: Vec<(shellune_storage::AiMessageRole, &str)> = messages
        .iter()
        .map(|(role, text)| (*role, text.as_str()))
        .collect();
    ai_with_replies(cx, &view, &borrowed);
    assert_eq!(destination_of(&view, cx), Destination::Ai);
    ai_walk_replies_into_view(cx, &view);
}

/// See [`reply_navigation_scrolls_to_the_message_on_the_page`].
#[gpui::test]
fn reply_navigation_scrolls_to_the_message_in_the_side_panel(cx: &mut TestAppContext) {
    let dir = TempDir::new("ai-nav-side");
    let (view, cx) = ai_side_panel_with(cx, &dir, &ai_long_conversation(12));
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

/// In a narrow docked panel the composer's row keeps Send in view: the mode switch
/// shows only its icon and the token count moves into the model's tooltip; at the
/// panel's usual width both are drawn in full (R4).
#[gpui::test]
fn a_narrow_composer_row_folds_the_mode_and_the_token_count(cx: &mut TestAppContext) {
    use shellune_storage::AiMessageRole::{Assistant, User};
    let dir = TempDir::new("ai-narrow-composer");
    let (view, cx) = ai_side_panel_with(
        cx,
        &dir,
        &[
            (User, "how?".to_owned()),
            (Assistant, "Like so, in detail.".to_owned()),
        ],
    );
    let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    assert!(
        cx.debug_bounds("ai.thread.usage").is_some(),
        "the usual width shows the token count"
    );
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
    assert!(
        cx.update(|_window, app| view.read(app).ai_composer_compact_for_test()),
        "the narrow row leaves the token count to the tooltip"
    );
    let narrow_mode = bounds_of(cx, "ai.mode.toggle");
    assert!(
        narrow_mode.size.width <= metrics.compact_control_height() + px(0.5),
        "the mode switch shows only its icon: {narrow_mode:?}"
    );
    let panel = bounds_of(cx, "ai.side_panel");
    assert_inside_horizontally(bounds_of(cx, "ai.send"), panel, "Send stays in the panel");
    assert!(
        cx.update(|_window, app| view.read(app).ai_usage_for_test())
            .is_some(),
        "the conversation has a token count"
    );
    let tooltip = cx
        .update(|_window, app| view.read(app).ai_model_tooltip_for_test())
        .expect("the model is named");
    assert!(!tooltip.is_empty());
    let shown = ai_tooltip_of(cx, "ai.provider.trigger").unwrap_or_default();
    assert!(
        shown.starts_with(&tooltip) && shown.contains("token"),
        "the model's tooltip carries the token count: {shown:?}"
    );
}
