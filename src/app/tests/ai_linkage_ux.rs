//! AI x terminal linkage wired into the app (T8): the failed-command hint and the
//! block details' explain/fix (R2), and pre-send redaction of terminal context with
//! its preview and per-chip lift (R5).

use super::*;
use crate::app::copy::terminal_linkage_ux::terminal_linkage_for;

const SECRET: &str = "sk-proj-AbCdEf0123456789XyZaBcDeF";

/// A window with one live SSH terminal in integrated mode, the assistant pointed at
/// `server` unless `server` is `None` (no provider configured).
fn linkage_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    server: Option<&shellune_ai::testing::MockAiServer>,
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    Entity<TerminalPane>,
) {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    if let Some(server) = server {
        seed_plain_ai_providers(dir, &["Local"], &server.base_url("/v1"));
    }
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_for_test(session).cloned())
        .expect("the live terminal");
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_presentation(TerminalMode::Integrated, cx);
        });
    });
    cx.run_until_parked();
    (view, cx, pane)
}

fn feed(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, bytes: &[u8]) {
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.feed_for_test(bytes, cx)));
    redraw(cx);
}

fn hint_code(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> Option<i32> {
    cx.update(|_window, app| pane.read(app).failure_hint_for_test())
        .map(|hint| hint.code)
}

fn last_body(server: &shellune_ai::testing::MockAiServer) -> String {
    server
        .recorded_requests()
        .last()
        .map(|request| request.body.clone())
        .expect("a request was sent")
}

fn reply(server: &shellune_ai::testing::MockAiServer) {
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Checked."],
    ));
}

#[gpui::test]
fn failure_hint_explain_lifecycle_gates_and_row_reservation(cx: &mut TestAppContext) {
    let dir = TempDir::new("failure-hint-lifecycle");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = linkage_window(cx, &dir, Some(&server));
    let full_rows = cx.update(|_window, app| pane.read(app).grid().rows);

    // 1) Switching failure hint or assistant off suppresses hints (tested before any hint is drawn).
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.ai_failure_hint = Some(false);
            view.use_saved_preferences_for_test(&prefs, cx);
        });
    });
    cx.run_until_parked();
    feed(cx, &pane, &block_bytes("false", "", "133;D;1"));
    assert_eq!(hint_code(cx, &pane), None, "the hint switch is off");
    assert!(cx.debug_bounds("terminal.failure_hint").is_none());

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.ai_failure_hint = None;
            view.use_saved_preferences_for_test(&prefs, cx);
            view.set_ai_enabled(false, cx);
        });
    });
    cx.run_until_parked();
    feed(cx, &pane, &block_bytes("false", "", "133;D;1"));
    assert_eq!(hint_code(cx, &pane), None, "the assistant is off");
    assert!(cx.debug_bounds("terminal.failure_hint").is_none());

    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(true, cx)));
    cx.run_until_parked();

    // Success, interrupt (130), and unknown exit raise nothing.
    for end in ["133;D;0", "133;D;130", "133;D"] {
        feed(cx, &pane, &block_bytes("sleep 1", "", end));
        assert_eq!(hint_code(cx, &pane), None, "{end}");
    }

    // 2) A real failure reserves rows below the grid so the prompt & last output stay visible,
    //    and sends nothing until Explain is clicked.
    let mut filler = Vec::new();
    for line in 0..full_rows * 2 {
        filler.extend(format!("filler line {line}\r\n").as_bytes());
    }
    feed(cx, &pane, &filler);
    feed(
        cx,
        &pane,
        &block_bytes(
            "cat /etc/missing.conf",
            "No such file or directory",
            "133;D;1",
        ),
    );
    feed(cx, &pane, b"$ ");
    redraw(cx);
    assert_eq!(hint_code(cx, &pane), Some(1));
    assert!(cx.debug_bounds("terminal.failure_hint").is_some());
    assert!(
        server.recorded_requests().is_empty(),
        "the hint alone sends nothing"
    );
    assert!(!cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));

    let rows = cx.update(|_window, app| pane.read(app).grid().rows);
    assert!(rows < full_rows, "{rows} rows of {full_rows}");
    let cell = cx.update(|_window, app| pane.read(app).cell_size());
    let viewport = bounds_of(cx, "terminal.viewport");
    let bar = bounds_of(cx, "terminal.failure_hint");
    assert!(
        bar.top() >= viewport.bottom() - px(0.5),
        "the hint {bar:?} stands under the grid {viewport:?}"
    );
    let cursor = cx
        .update(|_window, app| pane.read(app).cursor_row_for_test())
        .expect("the prompt has a cursor");
    assert!(cursor < rows, "the cursor row {cursor} is on the grid");
    let cursor_bottom = viewport.top() + px((cursor + 1) as f32 * cell.height);
    assert!(
        cursor_bottom <= bar.top() + px(0.5),
        "the prompt row ends at {cursor_bottom:?}, above the hint {bar:?}"
    );
    let shown = cx.update(|_window, app| pane.read(app).visible_text());
    let output_row = shown
        .iter()
        .rposition(|line| line.contains("No such file or directory"))
        .expect("the last output line is on screen");
    assert!(output_row < cursor);
    assert!(shown[cursor].starts_with('$'), "{shown:?}");

    // Clicking Explain sends the failed command context to AI and restores grid rows.
    reply(&server);
    click(cx, "terminal.failure_hint.explain");
    wait_for_ai_stream(cx, &view);
    assert_eq!(server.recorded_requests().len(), 1);
    let body = last_body(&server);
    assert!(body.contains("cat /etc/missing.conf"), "{body}");
    assert!(body.contains("No such file or directory"), "{body}");
    assert!(body.contains("Exit code: 1"), "{body}");
    assert!(
        body.contains("Explain why the attached command failed"),
        "{body}"
    );
    assert!(cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert_eq!(hint_code(cx, &pane), None, "the hint goes once it was used");
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "nothing reached the shell"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        0
    );
    cx.update(|_window, app| view.update(app, |view, cx| view.close_side_panel(cx)));
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| pane.read(app).grid().rows),
        full_rows
    );

    // 3) Next running command, Escape (once for hint, second for shell), and close button clear hint.
    feed(cx, &pane, &block_bytes("make", "error: no rule", "133;D;2"));
    assert_eq!(hint_code(cx, &pane), Some(2));
    feed(cx, &pane, &block_bytes("ls", "", ""));
    assert_eq!(
        hint_code(cx, &pane),
        None,
        "a running command ends the hint"
    );
    feed(cx, &pane, &osc_bytes("133;D;0"));
    assert_eq!(hint_code(cx, &pane), None);

    feed(cx, &pane, &block_bytes("make", "error: no rule", "133;D;2"));
    assert_eq!(hint_code(cx, &pane), Some(2));
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(hint_code(cx, &pane), None);
    assert!(cx.update(|_window, app| pane.read(app).sent().is_empty()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        b"\x1b".to_vec(),
        "with the hint gone, Escape is the shell's"
    );

    feed(cx, &pane, &block_bytes("false", "", "133;D;1"));
    assert_eq!(hint_code(cx, &pane), Some(1));
    click(cx, "terminal.failure_hint.close");
    assert_eq!(hint_code(cx, &pane), None);

    // 4) Disabling the assistant clears a noted failure and never resurrects it on re-enable.
    feed(cx, &pane, &block_bytes("false", "", "133;D;1"));
    assert_eq!(hint_code(cx, &pane), Some(1));
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(false, cx)));
    redraw(cx);
    assert_eq!(hint_code(cx, &pane), None);
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(true, cx)));
    redraw(cx);
    assert_eq!(
        hint_code(cx, &pane),
        None,
        "no output came, nothing new failed"
    );
    feed(cx, &pane, &block_bytes("false", "", "133;D;1"));
    assert_eq!(hint_code(cx, &pane), Some(1));
    assert_eq!(server.recorded_requests().len(), 1);
}

#[gpui::test]
fn failed_block_details_switch_and_no_provider_fix_guidance(cx: &mut TestAppContext) {
    // Part A: without a provider, Fix opens setup guidance and keeps the block & prompt in composer.
    {
        let dir = TempDir::new("failure-hint-no-provider");
        let (view, vcx, pane) = linkage_window(cx, &dir, None);
        feed(
            vcx,
            &pane,
            &block_bytes("make", "error: no rule", "133;D;2"),
        );
        click(vcx, "terminal.failure_hint.fix");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_window, app| view.read(app).ai_start_error_for_test()),
            Some(
                crate::app::copy::ai_for(Locale::English)
                    .no_providers
                    .to_owned()
            ),
            "the panel says no provider is set up"
        );
        assert_eq!(
            vcx.update(|_window, app| view.read(app).ai_context_len_for_test()),
            1
        );
        assert_eq!(
            vcx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
            Some(
                terminal_linkage_for(Locale::English)
                    .failure_fix_prompt
                    .to_owned()
            )
        );
    }
    close_test_windows(cx);

    // Part B: block details offer explain/fix only for failed blocks and respect ai_failure_hint switch.
    let dir = TempDir::new("failure-details");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, vcx, pane) = linkage_window(cx, &dir, Some(&server));
    feed(vcx, &pane, &block_bytes("nginx -t", "syntax ok", "133;D;0"));
    feed(
        vcx,
        &pane,
        &block_bytes("nginx -s reload", "nginx: [error] open() failed", "133;D;1"),
    );
    let blocks = vcx.update(|_window, app| pane.read(app).command_blocks());
    let (ok, failed) = (blocks[0].id, blocks[1].id);

    vcx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.open_block_details_for_test(ok, cx))
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("terminal.block.detail.ask_ai").is_some());
    assert!(
        vcx.debug_bounds("terminal.block.detail.explain").is_none()
            && vcx.debug_bounds("terminal.block.detail.fix").is_none(),
        "a block that succeeded has nothing to fix"
    );

    // Disable failure hint: failed block details keep ask_ai but hide explain/fix.
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.ai_failure_hint = Some(false);
            view.use_saved_preferences_for_test(&prefs, cx);
        });
        pane.update(app, |pane, cx| pane.open_block_details_for_test(failed, cx));
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("terminal.block.detail.ask_ai").is_some());
    assert!(
        vcx.debug_bounds("terminal.block.detail.explain").is_none()
            && vcx.debug_bounds("terminal.block.detail.fix").is_none(),
        "the failure entry is off, in the details too"
    );

    // Re-enable failure hint: open details offer explain/fix again and Fix sends to AI.
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut prefs = view.current_preferences_for_test();
            prefs.ai_failure_hint = None;
            view.use_saved_preferences_for_test(&prefs, cx);
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("terminal.block.detail.explain").is_some());
    assert!(vcx.debug_bounds("terminal.block.detail.fix").is_some());
    assert!(server.recorded_requests().is_empty());
    reply(&server);
    click(vcx, "terminal.block.detail.fix");
    wait_for_ai_stream(vcx, &view);
    let body = last_body(&server);
    assert!(body.contains("nginx -s reload"), "{body}");
    assert!(body.contains("Give the safest fix"), "{body}");
}

fn attach_and_send(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    server: &shellune_ai::testing::MockAiServer,
    lift: bool,
) -> String {
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_attach_recent_terminal_output(cx));
    });
    cx.run_until_parked();
    click(cx, "ai.chip.0");
    if lift {
        assert!(cx.debug_bounds("ai.chip.preview.redacted").is_some());
        click(cx, "ai.chip.preview.unredact");
    }
    reply(server);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("what is this?", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream(cx, view);
    last_body(server)
}

#[gpui::test]
fn attached_terminal_text_is_redacted_unless_lifted_or_switched_off(cx: &mut TestAppContext) {
    let dir = TempDir::new("redact-context");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = linkage_window(cx, &dir, Some(&server));
    feed(
        cx,
        &pane,
        format!("\r\nexport OPENAI_API_KEY={SECRET}\r\n$ ").as_bytes(),
    );
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();

    // On (the default): the preview counts and shows the placeholder, and the
    // request carries no secret.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_attach_recent_terminal_output(cx));
    });
    cx.run_until_parked();
    click(cx, "ai.chip.0");
    assert!(cx.debug_bounds("ai.chip.preview.redacted").is_some());
    let chip = cx.update(|_window, app| view.read(app).ai_context_for_test().chips()[0].clone());
    assert_eq!(chip.redaction_count(), 1);
    assert!(
        !chip.render_block_with(true).contains(SECRET),
        "the preview shows what is sent"
    );
    reply(&server);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test("what is this?", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);
    let redacted = last_body(&server);
    assert!(!redacted.contains(SECRET), "{redacted}");
    assert!(redacted.contains("OPENAI_API_KEY"), "{redacted}");
    assert!(redacted.contains("redacted"), "{redacted}");

    // Lifted for one chip: that chip goes as it is.
    let lifted = attach_and_send(cx, &view, &server, true);
    let newest = lifted.rsplit("Attached context").next().unwrap_or_default();
    assert!(newest.contains(SECRET), "{lifted}");

    // Switched off in the settings: nothing is redacted, and nothing to lift shows.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_ai_redact_context(false, cx));
    });
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_attach_recent_terminal_output(cx));
    });
    cx.run_until_parked();
    click(cx, "ai.chip.0");
    assert!(!cx.update(|_window, app| view.read(app).ai_redact_context()));
    reply(&server);
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_ai_prompt_for_test("and now?", cx));
    });
    cx.run_until_parked();
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);
    let off = last_body(&server);
    let newest = off.rsplit("Attached context").next().unwrap_or_default();
    assert!(newest.contains(SECRET), "{off}");
    assert_eq!(server.recorded_requests().len(), 3);

    // The terminal itself and a copy from it never went through redaction.
    let shown = cx.update(|_window, app| pane.read(app).visible_text());
    assert!(shown.iter().any(|line| line.contains(SECRET)), "{shown:?}");
    let row = shown
        .iter()
        .position(|line| line.contains(SECRET))
        .expect("the secret line is on screen");
    let width = shown[row].trim_end().chars().count();
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.select_for_test((row, 0), (row, width - 1), cx)
        });
    });
    let selected = cx.update(|_window, app| pane.read(app).selected_text());
    assert!(
        selected
            .as_deref()
            .is_some_and(|text| text.contains(SECRET)),
        "{selected:?}"
    );
}

#[gpui::test]
async fn the_ai_settings_switch_hide_with_assistant_and_fit_narrow_window(cx: &mut TestAppContext) {
    let dir = TempDir::new("linkage-ai-settings");
    let (view, cx) = settings_view(cx, &dir);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
        });
    });
    cx.run_until_parked();

    // Disabling AI hides linkage settings.
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(false, cx)));
    click(cx, "settings.category.workspace");
    redraw(cx);
    assert!(cx.debug_bounds("settings.page.terminal-linkage").is_none());
    assert!(cx.debug_bounds("settings.ai.failure_hint").is_none());
    assert!(cx.debug_bounds("settings.ai.redact").is_none());

    // Re-enabling AI exposes toggles and persists both switches.
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(true, cx)));
    redraw(cx);
    click(cx, "settings.ai.nav.terminal-linkage");
    redraw(cx);
    scroll_fully_into_view(cx, "settings.scroll", "settings.ai.failure_hint");
    assert!(cx.update(|_window, app| view.read(app).ai_failure_hint_enabled()));
    click(cx, "settings.ai.failure_hint");
    assert!(!cx.update(|_window, app| view.read(app).ai_failure_hint_enabled()));
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(on_disk.ai_failure_hint, Some(false));
    assert_eq!(on_disk.ai_redact_context, None);

    scroll_fully_into_view(cx, "settings.scroll", "settings.ai.redact");
    assert!(cx.update(|_window, app| view.read(app).ai_redact_context()));
    click(cx, "settings.ai.redact");
    assert!(!cx.update(|_window, app| view.read(app).ai_redact_context()));
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(on_disk.ai_redact_context, Some(false));
    assert_eq!(on_disk.ai_failure_hint, Some(false));

    // Narrow 720x480 layout fits in both English and Chinese.
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    let window = cx.update(|window, _app| window.viewport_size());
    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                cx.notify();
            });
        });
        redraw(cx);
        for row in ["settings.row.ai-failure-hint", "settings.row.ai-redact"] {
            scroll_fully_into_view(cx, "settings.scroll", row);
            let bounds = bounds_of(cx, row);
            assert!(
                bounds.origin.x >= px(0.0) && bounds.right() <= window.width + px(0.5),
                "{row} overflows the window in {locale:?}: {bounds:?}"
            );
        }
    }
}

#[gpui::test]
fn the_hint_and_the_preview_fit_the_minimum_window_in_both_languages_and_themes(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("linkage-fit");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = linkage_window(cx, &dir, Some(&server));
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    feed(
        cx,
        &pane,
        format!("\r\nexport OPENAI_API_KEY={SECRET}\r\n$ ").as_bytes(),
    );
    feed(
        cx,
        &pane,
        &block_bytes(
            "kubectl rollout status deployment/web --namespace production",
            "error: deployment \"web\" exceeded its progress deadline",
            "133;D;1",
        ),
    );
    let looks = [
        (theme::ThemeChoice::Light, Locale::English),
        (theme::ThemeChoice::Light, Locale::Chinese),
        (theme::ThemeChoice::Dark, Locale::English),
        (theme::ThemeChoice::Dark, Locale::Chinese),
    ];
    let set_look = |cx: &mut VisualTestContext, choice: theme::ThemeChoice, locale: Locale| {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                while view.theme_choice() != choice {
                    view.cycle_theme(cx);
                }
                cx.notify();
            });
            pane.update(app, |pane, cx| pane.set_locale(locale, cx));
        });
        redraw(cx);
    };

    // The hint over the terminal.
    for (choice, locale) in looks {
        set_look(cx, choice, locale);
        assert_eq!(hint_code(cx, &pane), Some(1));
        let window = cx.update(|window, _app| window.viewport_size());
        let viewport = bounds_of(cx, "terminal.viewport");
        let bar = bounds_of(cx, "terminal.failure_hint");
        assert!(
            bar.top() >= viewport.top() - px(0.5)
                && bar.left() >= px(0.0)
                && bar.right() <= window.width + px(0.5)
                && bar.bottom() <= window.height + px(0.5),
            "the hint stays in the window in {locale:?}/{choice:?}: {bar:?}"
        );
        for part in [
            "terminal.failure_hint.text",
            "terminal.failure_hint.explain",
            "terminal.failure_hint.fix",
            "terminal.failure_hint.close",
        ] {
            assert_inside_box(bounds_of(cx, part), bar, part);
        }
    }

    // The preview of a redacted chip in the assistant.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_attach_recent_terminal_output(cx);
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    click(cx, "ai.chip.0");
    for (choice, locale) in looks {
        set_look(cx, choice, locale);
        let window = cx.update(|window, _app| window.viewport_size());
        let card = bounds_of(cx, "ai.chip.preview_card");
        assert!(
            card.left() >= px(0.0) && card.right() <= window.width + px(0.5),
            "the preview stays in the window in {locale:?}/{choice:?}: {card:?}"
        );
        for part in ["ai.chip.preview.redacted", "ai.chip.preview.unredact"] {
            assert_inside_box(bounds_of(cx, part), card, part);
        }
    }
}
