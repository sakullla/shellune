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
    // The keyboard reaches the suggestions from the composer, and Enter takes one.
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("", cx);
            view.focus_ai_prompt_for_test(window, cx);
        });
    });
    redraw(cx);
    let last = crate::app::copy::ai_for(Locale::English).example_three;
    for key in ["shift-tab", "shift-tab", "tab"] {
        press_key(cx, key);
        redraw(cx);
    }
    activate_focused_button(cx);
    assert_eq!(text(cx), last);
    cx.update(|_, app| view.update(app, |view, cx| view.set_ai_prompt_for_test(&expected, cx)));
    cx.run_until_parked();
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

/// The chat and the notes show their text first: both have their title where every page has
/// it and stop at a readable width, the chat in one centred column, a reply carries no name of the assistant and no table
/// size, a model names its provider only where another has the same one, and what a note is
/// and the rarer formats wait in a menu (R7, R8).
#[gpui::test]
fn chat_and_notes_start_at_the_page_title_and_put_the_rest_in_menus(cx: &mut TestAppContext) {
    let dir = TempDir::new("chat-notes-quiet");
    let mut book = shellune_core::AiProviderBook::new();
    for (name, model) in [("First", "Shared"), ("Second", "shared"), ("Third", "own")] {
        book.create(
            name,
            shellune_core::AiProtocol::OpenAiCompatible,
            "http://127.0.0.1:9/v1",
            model,
            false,
            false,
        )
        .expect("a provider");
    }
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_ai_providers_and_vault(&dir, secrets.as_ref(), &book, &[]);
    let group = "production-eu-west";
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", Some(group))],
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            use shellune_storage::{AiHistoryMessage, AiMessageRole::Assistant};
            let words = "A long answer that has to wrap in a small window. ".repeat(12);
            let table = "| a | b |\n| --- | --- |\n| 1 | 2 |";
            for (question, answer) in [("One?", table), ("Two?", words.as_str())] {
                view.ai_push_message_for_test("global", AiHistoryMessage::user(question, 1), cx);
                let mut reply = AiHistoryMessage::new(Assistant, answer, 2);
                reply.model = Some("Shared".to_owned());
                view.ai_push_message_for_test("global", reply, cx);
            }
            view.notes_create_for_test(
                "Release",
                vec!["ops".to_owned()],
                shellune_core::NoteScope::Global,
                "- [x] done\n- [ ] open",
                cx,
            )
            .expect("a note");
        });
    });
    for (window, zoom) in [
        (size(px(1120.), px(720.)), Zoom::Regular),
        (size(px(720.), px(480.)), Zoom::Regular),
        (size(px(720.), px(480.)), Zoom::Comfortable),
        (size(px(2560.), px(1440.)), Zoom::Regular),
    ] {
        cx.simulate_resize(window);
        cx.update(|_, app| view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx)));
        let tag = format!("{window:?} {zoom:?}");
        let wide = window.width > px(1000.);
        click(cx, "nav.hosts");
        redraw(cx);
        let sheet = bounds_of(cx, "page.header").origin;
        let place = bounds_of(cx, "header.title").origin - sheet;
        let hosts_top = bounds_of(cx, "header.title").top();

        // Every other full page but the monitor, which needs a session: `monitor_ux`.
        for page in ["vault", "settings", "batch", "logs"] {
            cx.update(|_, app| {
                view.update(app, |view, cx| match page {
                    "vault" => view.show_home_section(crate::app::hosts::HomeSection::Vault, cx),
                    "settings" => view.workspace_mut_for_test().select(Destination::Settings),
                    "batch" => view.capture_batch_library(cx),
                    _ => view.open_session_logs(None, cx),
                })
            });
            cx.run_until_parked();
            let title = title_in_page(cx);
            let sheet = bounds_of(cx, "page.header").origin;
            assert!(
                (title.x - place.x).abs() <= px(1.)
                    && (title.y - sheet.y - place.y).abs() <= px(1.),
                "{tag}: {page}: {title:?} in {sheet:?}, not {place:?}"
            );
            let top = bounds_of(cx, "header.title").top();
            assert!(
                (top - hosts_top).abs() <= px(1.),
                "{tag}: {page} at {top:?}"
            );
        }
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.show_home_section(crate::app::hosts::HomeSection::All, cx)
            })
        });

        click(cx, "nav.ai");
        redraw(cx);
        redraw(cx);
        let page = bounds_of(cx, "ai.fullscreen.sheet");
        let sheet = page.origin;
        let title = bounds_of(
            cx,
            if wide {
                "header.title"
            } else {
                "ai.thread.trigger.label"
            },
        );
        assert!(
            (title.left() - sheet.x - place.x).abs() <= px(1.),
            "{tag}: the chat's title: {title:?}"
        );
        // The answer and the composer are one column in the middle of the page, as wide as
        // is comfortable to read or as the page's margins leave.
        let reply = bounds_of(cx, "ai.msg.3");
        let composer = bounds_of(cx, "ai.composer");
        let width = (px(760.) * zoom.factor()).min(page.size.width - place.x * 2.);
        for (text, bounds) in [("reply", reply), ("composer", composer)] {
            assert!(
                (bounds.center().x - page.center().x).abs() <= px(1.),
                "{tag}: the chat's {text} is centred: {bounds:?} in {page:?}"
            );
            assert!(
                (bounds.size.width - width).abs() <= px(2.),
                "{tag}: the chat's {text} is {width:?} wide: {bounds:?}"
            );
        }
        assert!(
            (title.top() - sheet.y - place.y).abs() <= px(1.),
            "{tag}: {title:?} {sheet:?} {place:?}"
        );
        // The end of the last answer, with its actions, can be reached.
        let actions = bounds_of(cx, "ai.msg.3.actions");
        assert_inside_bounds(actions, bounds_of(cx, "ai.transcript.lines"), &tag);
        for idx in [1, 3] {
            assert!(cx.debug_bounds(&format!("ai.msg.{idx}.role")).is_none());
        }
        for time in ["ai.msg.2.time", "ai.msg.3.time"] {
            assert!(cx.debug_bounds(time).is_some(), "{tag}: {time}");
        }

        click(cx, "nav.notes");
        redraw(cx);
        let canvas = bounds_of(cx, "notes.fullscreen.canvas");
        let sheet = canvas.origin;
        let title = bounds_of(cx, "header.title");
        let body = bounds_of(cx, "notes.detail.body");
        let notes_width = (px(780.) * zoom.factor()).min(canvas.size.width - place.x * 2.);
        let expected_left = canvas.center().x - notes_width / 2.;
        assert!(
            (title.left() - expected_left).abs() <= px(2.),
            "{tag}: notes title centred at {expected_left:?}, got {title:?} in {canvas:?}"
        );
        assert!(
            (title.top() - sheet.y - place.y).abs() <= px(1.),
            "{tag}: {title:?} {sheet:?} {place:?}"
        );
        assert!((body.left() - title.left()).abs() <= px(1.), "{tag}");
        assert!(body.size.width <= px(781.) * zoom.factor(), "{tag}");
        let list = bounds_of(cx, "notes.workspace.list_toolbar").top();
        assert!((list - title.top()).abs() <= px(1.), "{tag}: the list");
    }

    // What the note is stands in its menu, not over its text.
    cx.simulate_resize(size(px(1120.), px(720.)));
    redraw(cx);
    let facts = ["notes.detail.updated", "notes.detail.tasks"];
    for fact in facts {
        assert!(cx.debug_bounds(fact).is_none(), "{fact}");
    }
    click(cx, "notes.detail.more");
    redraw(cx);
    for fact in facts {
        assert!(cx.debug_bounds(fact).is_some(), "{fact}");
    }
    press_key(cx, "escape");

    // The editor has three rows of controls: its tools, what the note is, and Save. Where
    // there is less room the common formats join the menu and nothing leaves the page (R7).
    click(cx, "notes.detail.edit");
    redraw(cx);
    for (window, zoom) in [
        (size(px(720.), px(480.)), Zoom::Comfortable),
        (size(px(1120.), px(720.)), Zoom::Regular),
    ] {
        cx.simulate_resize(window);
        cx.update(|_, app| view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx)));
        redraw(cx);
        redraw(cx);
        let sheet = bounds_of(cx, "notes.fullscreen.canvas");
        for part in [
            "notes.editor.mode",
            "notes.editor.toolbar",
            "notes.editor.find",
            "notes.editor.title",
            "notes.editor.tags_input",
            "notes.editor.unsaved",
            "notes.editor.saved",
            "notes.editor.save",
        ] {
            if let Some(bounds) = cx.debug_bounds(part) {
                assert_inside_bounds(bounds, sheet, &format!("{window:?}: {part}"));
            }
        }
        let modes = bounds_of(cx, "notes.editor.mode").center().y;
        for part in ["notes.editor.toolbar", "notes.editor.find"] {
            assert!(
                (bounds_of(cx, part).center().y - modes).abs() <= px(1.),
                "{part}"
            );
        }
    }
    let title = bounds_of(cx, "notes.editor.title");
    let meta = bounds_of(cx, "notes.editor.meta");
    assert!(
        (title.center().y - meta.center().y).abs() <= px(1.),
        "{title:?} {meta:?}"
    );
    // Four format buttons; the others work from the menu, by the keyboard as well.
    let hidden = [
        "notes.editor.fmt.h2",
        "notes.editor.fmt.code",
        "notes.editor.fmt.mono",
        "notes.editor.templates.trigger",
        "notes.editor.insert_snippet",
    ];
    for name in ["bold", "code_block", "checklist", "more"] {
        let name = format!("notes.editor.fmt.{name}");
        assert!(cx.debug_bounds(&name).is_some(), "{name}");
    }
    for name in hidden {
        assert!(cx.debug_bounds(name).is_none(), "{name}");
    }
    click(cx, "notes.editor.fmt.more");
    redraw(cx);
    for name in hidden {
        let rows = cx.update(|_, app| view.read(app).picker_drawn_for_test());
        assert!(rows.expect("a menu").1.iter().any(|row| row == name));
    }
    press_key(cx, "enter");
    redraw(cx);
    assert!(
        cx.debug_bounds("notes.editor.tpl_menu.builtin.0").is_some(),
        "the templates open in the menu's place"
    );
    press_key(cx, "escape");
    click(cx, "notes.editor.cancel");
    redraw(cx);

    // Two providers offer the same name, one of them in other letters; the third is alone.
    click(cx, "nav.ai");
    redraw(cx);
    assert!(cx.debug_bounds("ai.provider.trigger.detail").is_some());
    click(cx, "ai.provider.trigger");
    redraw(cx);
    for (row, named) in [(0, true), (1, true), (2, false)] {
        let detail = format!("ai.provider.pick.{row}.detail");
        assert_eq!(cx.debug_bounds(&detail).is_some(), named, "{detail}");
    }
    click(cx, "ai.provider.pick.2");
    redraw(cx);
    assert!(cx.debug_bounds("ai.provider.trigger.detail").is_none());

    narrow_note_editors_hold_the_scope_the_tags_and_the_input(cx, &view, group);
}

/// A note on a host or on a group with a long name, with tags: in a small window the row
/// that holds them stays in the editor, on the full page and in the side panel, and leaves
/// the text and Save their room (R7, R13).
fn narrow_note_editors_hold_the_scope_the_tags_and_the_input(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    group: &str,
) {
    use crate::app::theme::UiDensity;
    use shellune_core::{GroupPath, NoteScope};

    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::English);
            let host_id = view.book_for_test().hosts()[0].id();
            let group_path = GroupPath::parse(group).expect("a group");
            for (title, tags, scope) in [
                ("On web", vec!["nginx"], NoteScope::Host { host_id }),
                (
                    "On the group",
                    vec!["deploy", "rollback"],
                    NoteScope::Group { group_path },
                ),
            ] {
                let tags = tags.into_iter().map(str::to_owned).collect();
                view.notes_create_for_test(title, tags, scope, "Run `uptime`.", cx)
                    .expect("a note");
            }
        })
    });
    cx.run_until_parked();
    let notes: Vec<_> = cx.update(|_, app| {
        let book = view.read(app).notes_book_for_test();
        let notes = book.notes().iter();
        notes
            .map(|note| (note.id(), note.title().to_owned()))
            .collect()
    });
    assert_eq!(notes.len(), 3, "{notes:?}");
    let small = size(px(720.), px(480.));
    for (surface, window) in [
        ("notes.fullscreen.canvas", small),
        ("notes.side_panel", small),
        // Beside a terminal, in each text size, with the panel dragged to its least width.
        ("notes.side_panel", size(px(764.), px(480.))),
        ("notes.side_panel", size(px(880.), px(480.))),
        ("tool.notes", small),
    ] {
        cx.simulate_resize(window);
        if surface == "notes.side_panel" {
            let session = cx.update(|window, app| {
                view.update(app, |view, cx| {
                    view.attach_local_session_for_test(b"$ ", Some(window), cx)
                })
            });
            show_remote_terminal(cx, view, session);
            redraw(cx);
            if cx.debug_bounds(surface).is_none() {
                cx.dispatch_action(crate::app::keymap::NotesTogglePanel);
                redraw(cx);
            }
            if let Some(divider) = cx.debug_bounds("side_panel.divider") {
                let from = divider.center();
                let to = point(from.x + px(600.), from.y);
                cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
                cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
                cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            }
        } else if surface == "tool.notes" {
            click(cx, "nav.hosts");
            cx.update(|_, app| {
                view.update(app, |view, cx| view.open_notes_dialog_for_test(cx));
            });
        } else {
            click(cx, "nav.notes");
        }
        redraw(cx);
        for (id, title) in &notes {
            cx.update(|_, app| view.update(app, |view, cx| view.notes_edit_for_test(*id, cx)));
            for density in [UiDensity::Regular, UiDensity::Comfortable] {
                for zoom in [Zoom::Regular, Zoom::Comfortable] {
                    cx.update(|_, app| {
                        view.update(app, |view, cx| {
                            view.set_ui_density_for_test(density, cx);
                            view.set_zoom_for_test(zoom, cx);
                        })
                    });
                    redraw(cx);
                    redraw(cx);
                    let tag = format!("{surface} {window:?} {title} {density:?} {zoom:?}");
                    let sheet = bounds_of(cx, surface);
                    let editor = bounds_of(cx, "notes.editor");
                    assert_inside_bounds(editor, sheet, &tag);
                    let fields = bounds_of(cx, "notes.editor.fields");
                    for part in [
                        "notes.editor.title",
                        "notes.editor.scope.trigger",
                        "notes.editor.tag_chips",
                        "notes.editor.tags_input",
                    ] {
                        let bounds = bounds_of(cx, part);
                        assert_inside_bounds(bounds, fields, &format!("{tag}: {part}"));
                    }
                    let input = bounds_of(cx, "notes.editor.tags_input").size.width;
                    assert!(
                        input >= px(95.5) * zoom.factor(),
                        "{tag}: the input is {input:?}"
                    );
                    let body = bounds_of(cx, "notes.editor.body");
                    assert_inside_bounds(body, editor, &format!("{tag}: the text"));
                    assert!(
                        body.size.height >= px(95.5) * zoom.factor(),
                        "{tag}: the text has {body:?}"
                    );
                    assert!(body.top() >= fields.bottom(), "{tag}: {body:?} {fields:?}");
                    for part in ["notes.editor.saved", "notes.editor.save"] {
                        let bounds = bounds_of(cx, part);
                        // The dialog keeps them in its own footer.
                        let holder = if surface == "tool.notes" {
                            sheet
                        } else {
                            editor
                        };
                        assert_inside_bounds(bounds, holder, &format!("{tag}: {part}"));
                        assert!(bounds.top() >= body.bottom(), "{tag}: {part} {bounds:?}");
                    }
                }
            }
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_ui_density_for_test(UiDensity::Auto, cx);
                    view.set_zoom_for_test(Zoom::Regular, cx);
                })
            });
            redraw(cx);
            click(cx, "notes.editor.cancel");
            redraw(cx);
        }
        if surface == "notes.side_panel" {
            cx.dispatch_action(crate::app::keymap::NotesTogglePanel);
            redraw(cx);
        }
    }
}
