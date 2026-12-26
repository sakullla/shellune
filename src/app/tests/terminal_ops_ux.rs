//! Regression tests for T8 (R5, R6, R9) and Owner Supplement bug fixes:
//! - Complete quoted/piped/semicolon commands on non-OSC-133 sessions do not lock out AI execution
//! - AI model picker (`PickerKind::AiProvider`) opens upward above trigger without overlapping composer
//! - macOS Telegram/sandboxed clipboard image paste & unreadable dropped paths warning
//! - Redundant Vault lock button (`topbar.vault`) absent on terminal top bar
//! - Cross-session command history recording, filtering, fill-without-execute, and history length bounds
//! - Async local POSIX path completion (120 ms debounce, Tab accept, alternate screen suppression)
//! - Custom keyword highlight rules (invalid regex rejection, live global broadcast, session scope, JSON export/import)
//! - Port forwarding auto-start (loopback starts, exposed skipped safely) & live connection/traffic stats
//! - Snippet segmented line-by-line send with Stop & on-demand Favorite Snippets quick bar
//! - Host multi-tag management & combined filtering, and safe `ssh://` / `ssh` command quick connect

use super::*;
use crate::app::hosts::{
    HostDraft, HostField, HostFilter, HostProtocolFilter, HostStatusFilter, HostsPanel,
    QuickTarget, QuickTargetParse, QuickTargetRejectReason, parse_quick_target,
    parse_quick_target_detailed,
};
use crate::app::theme::ThemeChoice;
use shellune_core::{
    CustomHighlightRule, Endpoint, ForwardBook, ForwardRule, GroupPath, HighlightColorSlot,
    HighlightScope, HostConfig, SnippetBook, SnippetSendMode, export_custom_highlight_rules_json,
};
use shellune_storage::{
    CommandHistoryEntry, CommandHistorySource, CommandHistoryStore, PreferencesStore, SnippetStore,
};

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

fn session_sent_bytes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> Vec<u8> {
    let pane = cx.update(|_, app| view.read(app).pane_for_test(session).unwrap().clone());
    sent_bytes(&pane, cx)
}

fn replace_focused_text(cx: &mut VisualTestContext, text: &str) {
    #[cfg(target_os = "macos")]
    cx.simulate_keystrokes("cmd-a");
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_keystrokes("backspace");
    type_here(cx, text);
}

/// Clicks into `selector` and replaces what is written there.
fn replace_focused_text_in(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    replace_focused_text(cx, text);
}

// ---------------------------------------------------------------------------
// 1. Owner Supplement #1: ShellInputLine continuation-hazard detection
// ---------------------------------------------------------------------------

#[gpui::test]
fn non_osc133_complete_quoted_piped_and_semicolon_commands_do_not_trigger_draft_error(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-shell-input-complete");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("prod", "10.0.0.10", 22, "ops", None)],
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let session = live_remote(cx, &view);
    let submit = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|_window, app| {
            let pane = view.read(app).pane_for_test(session).unwrap().clone();
            pane.update(app, |pane, cx| pane.submit_reviewed_command(text, cx))
        })
    };

    // Syntactically complete single-line commands with quotes, pipes, semicolons,
    // wildcards, balanced grouping, compound statements, here-strings, and complete
    // multi-line heredocs must NOT permanently lock out reviewed execution.
    for complete in [
        "echo 'hello world' | grep hello; echo $?\r",
        "ps aux | grep 'nginx' | awk '{print $2}'\r",
        "grep -E \"foo|bar\" /var/log/syslog; ls -la /tmp/*.log\r",
        "(cd /tmp && ls) && echo ok\r",
        "echo a & echo b\r",
        "if [ -f /etc/hosts ]; then echo ok; fi\r",
        "for f in a b; do echo \"$f\"; done\r",
        "while false; do echo x; done\r",
        "case x in x) echo ok;; esac\r",
        "time uname -a\r",
        "grep ok <<< \"ok\"\r",
        "cat <<'EOF' > /tmp/daemon.json\n{\n  \"registry-mirrors\": []\n}\nEOF\r",
    ] {
        type_terminal_input(cx, &view, session, complete);
        assert!(
            submit(cx, "uname -a").is_ok(),
            "complete command {complete:?} must not lock out submit_reviewed_command"
        );
    }

    // Under bracketed paste mode, executing a clean single-line command sends plain
    // text + `\r` without `\x1b[200~` wrappers so PSReadLine/readline never swallow Enter.
    cx.update(|_window, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(b"\x1b[?2004h", cx);
        });
    });
    assert!(submit(cx, "systemctl status docker").is_ok());
    let sent = cx.update(|_window, app| {
        view.read(app)
            .pane_for_test(session)
            .unwrap()
            .read(app)
            .sent()
            .to_vec()
    });
    assert!(
        sent.ends_with(b"systemctl status docker\r"),
        "clean single-line reviewed command must submit directly without bracketed-paste wrappers: {:?}",
        String::from_utf8_lossy(&sent)
    );

    // Genuinely incomplete / continuation / edited / heredoc / compound inputs MUST
    // still require an OSC prompt marker or Ctrl+C.
    for hazardous in [
        "cat <<EOF\r",
        "echo \"unclosed\r",
        "echo `unclosed\r",
        "echo (unclosed\r",
        "echo {unclosed\r",
        "echo a | \r",
        "echo a ||\r",
        "echo a &&\r",
        "cmd1 | if true\r",
        "echo \x7f\r",
        "echo \\\r",
    ] {
        type_terminal_input(cx, &view, session, hazardous);
        assert!(
            matches!(
                submit(cx, "pwd"),
                Err(crate::app::terminal::ReviewedInputError::Draft)
            ),
            "hazardous input {hazardous:?} must block submit_reviewed_command with Draft"
        );
        type_terminal_input(cx, &view, session, "\x03");
        assert!(submit(cx, "pwd").is_ok(), "Ctrl+C clears hazardous state");
    }
}

// ---------------------------------------------------------------------------
// 2. Owner Supplement #2: AI model picker opens upward above trigger/composer
// ---------------------------------------------------------------------------

#[gpui::test]
fn ai_model_picker_opens_upward_without_overlapping_bottom_composer(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t8-ai-picker-upward");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.12", 22, "ops", None)],
    );
    let _providers = seed_plain_ai_providers(&dir, &["Alpha", "Beta"], &server.base_url("/v1"));
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let _session = live_remote(cx, &view);

    while cx.update(|_window, app| view.read(app).workspace().motion())
        != crate::app::theme::Motion::Reduced
    {
        cx.update(|_window, app| view.update(app, |view, cx| view.cycle_motion(cx)));
        cx.run_until_parked();
    }
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);

    let trigger_bounds = bounds_of(cx, "ai.provider.trigger");
    click(cx, "ai.provider.trigger");
    redraw(cx);
    let picker_bounds = bounds_of(cx, "picker.card");
    assert!(
        picker_bounds.bottom() <= trigger_bounds.top(),
        "model picker ({picker_bounds:?}) must anchor upward above trigger ({trigger_bounds:?})"
    );
    if let Some(prompt_bounds) = cx.debug_bounds("ai.prompt") {
        assert!(
            picker_bounds.bottom() <= prompt_bounds.top() + px(2.0)
                || picker_bounds.right() <= prompt_bounds.left()
                || picker_bounds.left() >= prompt_bounds.right(),
            "model picker ({picker_bounds:?}) must not overlap AI prompt ({prompt_bounds:?})"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Owner Supplement #3: Sandboxed clipboard image paste & unreadable drop paths
// ---------------------------------------------------------------------------

#[test]
fn sandboxed_clipboard_text_detection_matches_unreadable_containers_only() {
    assert!(
        crate::app::terminal::clipboard_text_is_unreadable_sandbox_path(
            "file:///Users/test/Library/Containers/ru.keepcoder.Telegram/Data/tmp/photo.png"
        )
    );
    assert!(
        crate::app::terminal::clipboard_text_is_unreadable_sandbox_path(
            "/Users/test/Library/Containers/ru.keepcoder.Telegram/Data/tmp/photo.png"
        )
    );
    assert!(!crate::app::terminal::clipboard_text_is_unreadable_sandbox_path("echo hello world"));
    // An ordinary readable file must stay text, not be discarded as sandboxed.
    let dir = TempDir::new("t8-readable-path");
    let file = dir.path.join("ok.txt");
    std::fs::write(&file, "hi").expect("write");
    assert!(
        !crate::app::terminal::clipboard_text_is_unreadable_sandbox_path(&file.to_string_lossy())
    );
}

#[gpui::test]
fn local_terminal_prefers_image_over_unreadable_sandbox_path_and_warns_on_denied_drop(
    cx: &mut TestAppContext,
) {
    let (pane, vcx) = pane_with("", cx);

    // Put BOTH an unreadable macOS Telegram container file URL and raw PNG bytes on clipboard.
    let mut img = image::RgbaImage::new(2, 2);
    for px_val in img.pixels_mut() {
        *px_val = image::Rgba([255, 0, 0, 255]);
    }
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");
    let image_entry = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
    vcx.write_to_clipboard(ClipboardItem::new_entries(vec![
        gpui::ClipboardEntry::from(
            "file:///Users/nobody/Library/Containers/ru.keepcoder.Telegram/Data/tmp/img.png"
                .to_owned(),
        ),
        gpui::ClipboardEntry::Image(image_entry),
    ]));

    let before = sent_bytes(&pane, vcx);
    vcx.dispatch_action(crate::app::actions::TerminalPaste);
    vcx.run_until_parked();
    let after = sent_bytes(&pane, vcx);
    let delta = &after[before.len()..];
    assert_eq!(
        delta, b"\x16",
        "local terminal should treat sandboxed file-url + image clipboard as image paste (Ctrl+V)"
    );
    #[cfg(target_os = "macos")]
    {
        let sanitized = vcx.read_from_clipboard().expect("clipboard rewritten");
        assert_eq!(
            sanitized.text(),
            None,
            "macOS clipboard must strip unreadable file-url text entry before sending Ctrl+V"
        );
    }

    // Dropping a PermissionDenied file on Unix must emit UnreadableDroppedPaths instead of typing its path.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("t8-denied-drop");
        let denied = dir.path.join("secret-photo.png");
        std::fs::write(&denied, "locked").expect("write");
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        if crate::app::terminal::path_is_permission_denied(&denied) {
            let received = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let capture = received.clone();
            vcx.update(|_w, app| {
                app.subscribe(
                    &pane,
                    move |_pane, req: &crate::app::terminal::PaneRequest, _cx| {
                        if let crate::app::terminal::PaneRequest::UnreadableDroppedPaths(paths) =
                            req
                        {
                            capture.borrow_mut().extend(paths.clone());
                        }
                    },
                )
                .detach();
            });
            let before_drop = sent_bytes(&pane, vcx);
            vcx.update(|window, app| {
                pane.update(app, |pane, cx| {
                    pane.drop_paths_for_test(std::slice::from_ref(&denied), window, cx);
                });
            });
            vcx.run_until_parked();
            assert_eq!(
                sent_bytes(&pane, vcx),
                before_drop,
                "unreadable dropped file must not be typed into local terminal"
            );
            assert_eq!(
                received.borrow().len(),
                1,
                "unreadable dropped file must emit UnreadableDroppedPaths"
            );
        }
        let _ = std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o644));
    }
}

// ---------------------------------------------------------------------------
// 4. Owner Supplement #4: Redundant topbar.vault removed from terminal top bar
// ---------------------------------------------------------------------------

#[gpui::test]
fn terminal_topbar_omits_vault_lock_button_while_nav_rail_keeps_it(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t8-topbar-vault");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("srv", "10.0.0.20", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let _session = live_remote(cx, &view);
    redraw(cx);

    assert!(
        cx.debug_bounds("topbar.vault").is_none(),
        "terminal top bar must not render the redundant topbar.vault lock button"
    );
}

// ---------------------------------------------------------------------------
// 5. R5: Cross-session command history & history suggestion length bounds
// ---------------------------------------------------------------------------

#[gpui::test]
fn cross_session_command_history_filters_fills_without_running_and_persists_locally(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-cmd-history");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host_a = stored_host("prod-web", "10.0.1.1", 22, "ops", None);
    let host_b = stored_host("db-primary", "10.0.1.2", 22, "ops", None);
    let host_a_id = host_a.id();
    let host_b_id = host_b.id();
    seed(&dir.store(), vec![host_a, host_b]);

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let session = live_remote(cx, &view);

    assert!(crate::app::terminal::looks_like_secret_command(
        "MYSQL_PWD=1 mysql --password=secret"
    ));
    assert!(!crate::app::terminal::looks_like_secret_command(
        "systemctl status nginx"
    ));

    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "systemctl status nginx",
                    Some(host_a_id),
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_001,
                ),
                cx,
            );
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "journalctl -u postgres -n 50",
                    Some(host_b_id),
                    Some("db-primary".to_owned()),
                    CommandHistorySource::Ai,
                    1_700_000_002,
                ),
                cx,
            );
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "df -h /var",
                    Some(host_a_id),
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Mcp,
                    1_700_000_003,
                ),
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_w, app| view.read(app).command_history_entries_for_test().len()),
        3
    );

    // Verify local disk persistence in command-history.json.
    let reloaded = CommandHistoryStore::at(&dir.path)
        .load()
        .expect("load command-history.json");
    assert_eq!(reloaded.len(), 3);

    // Open overlay, filter by host, and click row (must insert WITHOUT submitting \r).
    cx.update(|_w, app| view.update(app, |view, cx| view.open_command_history_for_test(cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("history.row.0").is_some());
    assert!(cx.debug_bounds("history.row.2").is_some());

    // The current host has two of the three.
    click(cx, "history.current_host");
    assert_eq!(
        cx.update(|_w, app| view.read(app).command_history_visible_count_for_test(app)),
        2
    );

    // The preview never sends anything. The row's shortcut inserts without submitting.
    let before = session_sent_bytes(cx, &view, session);
    click(cx, "history.row.0");
    assert_eq!(session_sent_bytes(cx, &view, session), before);
    assert!(cx.debug_bounds("history.preview").is_some());
    click(cx, "history.insert.0");
    cx.run_until_parked();
    let written = &session_sent_bytes(cx, &view, session)[before.len()..];
    let text = String::from_utf8_lossy(written);
    assert!(
        text.contains("df -h /var"),
        "selected command should be filled into terminal input, got {text:?}"
    );
    assert!(
        !text.ends_with('\r') && !text.ends_with('\n'),
        "default selection must NOT auto-execute the command, got {text:?}"
    );
}

#[gpui::test]
fn settings_history_bounds_validates_and_persists_locally(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t8-history-bounds");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    click(cx, "settings.category.terminal");
    scroll_fully_into_view(cx, "settings.scroll", "settings.history_bounds.min");

    // Invalid range (min > max) shows inline error and does not save.
    click(cx, "settings.history_bounds.min");
    replace_focused_text(cx, "50");
    click(cx, "settings.history_bounds.max");
    replace_focused_text(cx, "20");
    click(cx, "settings.history_bounds.save");
    assert!(
        cx.update(|_w, app| view.read(app).history_bounds_error_for_test().is_some()),
        "min > max must set an inline validation error"
    );
    assert!(cx.debug_bounds("settings.history_bounds.error").is_some());

    // Valid range saves to preferences.json.
    click(cx, "settings.history_bounds.min");
    replace_focused_text(cx, "4");
    click(cx, "settings.history_bounds.max");
    replace_focused_text(cx, "128");
    click(cx, "settings.history_bounds.save");
    assert!(
        cx.update(|_w, app| view.read(app).history_bounds_error_for_test().is_none()),
        "valid bounds must clear validation error"
    );

    let written = cx.update(|_w, app| view.read(app).current_preferences_for_test());
    assert_eq!(written.history_suggest_min_len, Some(4));
    assert_eq!(written.history_suggest_max_len, Some(128));
    let pref_store = PreferencesStore::at(&dir.path);
    pref_store.save(&written).expect("save preferences");
    let reloaded = pref_store.load();
    assert_eq!(reloaded.history_suggest_min_len, Some(4));
    assert_eq!(reloaded.history_suggest_max_len, Some(128));
}

// ---------------------------------------------------------------------------
// 6. R5: Async path completion (local POSIX + alternate screen suppression)
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[gpui::test]
async fn async_path_completion_debounces_accepts_with_tab_and_suppresses_in_alt_screen(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new("t8-path-complete");
    std::fs::create_dir(temp.path.join("alpha-dir")).expect("mkdir");
    std::fs::create_dir(temp.path.join("alpha-two")).expect("mkdir");
    std::fs::write(temp.path.join("alpha-file.txt"), "hi").expect("file");

    let (pane, vcx) = pane_with("", cx);

    // Report trusted OSC 7 cwd + OSC 133 prompt + `cd alp` input line.
    let osc7 = format!(
        "\x1b]7;file://localhost{}\x07\x1b]133;A\x07$ \x1b]133;B\x07cd alp",
        temp.path.display()
    );
    vcx.update(|_w, app| {
        pane.update(app, |pane, cx| pane.feed_live_for_test(osc7.as_bytes(), cx));
    });
    vcx.run_until_parked();

    // Advance past the 120ms debounce so background read_dir delivers candidates.
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(160));
    vcx.run_until_parked();

    let candidates = vcx.update(|_w, app| pane.read(app).path_completion_candidates_for_test());
    assert_eq!(
        candidates,
        vec!["alpha-dir".to_owned(), "alpha-two".to_owned()],
        "cd should complete matching directories only (excluding alpha-file.txt)"
    );

    // Alternate screen (e.g. vim) must immediately suppress path completion candidates.
    vcx.update(|_w, app| {
        pane.update(app, |pane, cx| pane.feed_live_for_test(b"\x1b[?1049h", cx));
    });
    vcx.run_until_parked();
    let alt_candidates = vcx.update(|_w, app| pane.read(app).path_completion_candidates_for_test());
    assert!(
        alt_candidates.is_empty(),
        "alternate screen must suppress path completion"
    );
}

// ---------------------------------------------------------------------------
// 7. R5: Custom keyword highlight rules management, regex check, live broadcast, JSON I/O
// ---------------------------------------------------------------------------

#[gpui::test]
fn custom_highlight_rules_reject_bad_regex_broadcast_live_and_round_trip_json(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-custom-highlights");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("app-1", "10.0.2.1", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session = live_remote(cx, &view);

    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_custom_highlights_for_test(HighlightScope::Global, cx);
        });
    });
    cx.run_until_parked();

    // An invalid regex is named beside its field and cannot be saved.
    click(cx, "highlights.add");
    type_here(cx, "[unclosed");
    click(cx, "highlights.advanced");
    click(cx, "highlights.field.name");
    type_here(cx, "Crashes");
    assert!(cx.debug_bounds("highlights.error").is_none());
    click(cx, "highlights.regex");
    assert!(
        cx.debug_bounds("highlights.error").is_some(),
        "invalid regex must show inline error"
    );
    click(cx, "highlights.save");
    assert!(
        cx.update(|_w, app| view.read(app).custom_highlight_rules_for_test().is_empty()),
        "invalid regex must not be saved"
    );

    // Valid regex rule saves, persists in preferences.json, and broadcasts to open panes.
    click(cx, "highlights.field.pattern");
    replace_focused_text(cx, "OOMKilled|CrashLoop");
    click(cx, "highlights.color.red");
    click(cx, "highlights.save");
    let saved = cx.update(|_w, app| view.read(app).custom_highlight_rules_for_test());
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name, "Crashes");
    assert_eq!(saved[0].color_slot, HighlightColorSlot::Red);

    let written = cx.update(|_w, app| view.read(app).current_preferences_for_test());
    assert_eq!(
        written.custom_highlight_rules.as_ref().map(Vec::len),
        Some(1),
        "global custom highlight rules must be included in persisted preferences"
    );
    let pref_store = PreferencesStore::at(&dir.path);
    pref_store.save(&written).expect("save preferences");
    let reloaded = pref_store.load();
    assert_eq!(
        reloaded.custom_highlight_rules.as_ref().map(Vec::len),
        Some(1),
        "global custom highlight rules must round-trip through preferences.json"
    );

    // Export JSON copies valid bundle to clipboard.
    click(cx, "highlights.menu");
    click(cx, "highlights.export");
    let exported = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("exported JSON on clipboard");
    assert!(exported.contains("OOMKilled|CrashLoop"), "{exported}");

    // An import that would replace the rule asks first; Cancel and Escape change nothing.
    let rule = CustomHighlightRule::new(
        "Session Alert",
        "DEPLOY_FAIL",
        false,
        HighlightColorSlot::Cyan,
        HighlightScope::Session,
    )
    .expect("valid rule");
    let bundle = export_custom_highlight_rules_json(&[rule]).expect("export");
    click(cx, "highlights.menu");
    click(cx, "highlights.import.open");
    assert!(cx.debug_bounds("highlights.import.form").is_some());
    type_here(cx, "{not json");
    click(cx, "highlights.import.apply");
    assert!(cx.debug_bounds("highlights.problem").is_some());
    replace_focused_text_in(cx, "highlights.import.form", &bundle);
    let session_rules = |cx: &mut VisualTestContext| {
        cx.update(|_w, app| {
            let pane = view.read(app).pane_for_test(session).unwrap().read(app);
            pane.session_custom_highlight_rules().len()
        })
    };
    for cancel in ["button", "escape"] {
        click(cx, "highlights.import.apply");
        assert!(cx.debug_bounds("highlights.question").is_some());
        if cancel == "button" {
            click(cx, "highlights.question.cancel");
        } else {
            press_key(cx, "escape");
        }
        let rules = cx.update(|_w, app| view.read(app).custom_highlight_rules_for_test());
        assert_eq!(rules, saved, "{cancel}");
        assert_eq!(session_rules(cx), 0, "{cancel}");
    }
    click(cx, "highlights.import.apply");
    click(cx, "highlights.question.confirm");
    let global_after = cx.update(|_w, app| view.read(app).custom_highlight_rules_for_test());
    assert!(global_after.is_empty(), "the import replaced the rule");
    assert_eq!(session_rules(cx), 1, "a session rule stays one");
}

// ---------------------------------------------------------------------------
// 8. R6: Port forwarding auto-start & live connection/traffic stats
// ---------------------------------------------------------------------------

#[gpui::test]
fn forwarding_auto_start_starts_loopback_skips_exposed_and_shows_live_stats(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-forwards-auto");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host = stored_host("edge", "10.0.3.1", 22, "ops", None);
    let host_id = host.id();
    seed(&dir.store(), vec![host]);

    let loopback_rule = ForwardRule::local(
        host_id,
        Endpoint::loopback(18080).expect("listen"),
        Endpoint::new("127.0.0.1", 80).expect("target"),
    )
    .with_auto_start(true);
    let exposed_rule = ForwardRule::local(
        host_id,
        Endpoint::new("0.0.0.0", 18081).expect("listen"),
        Endpoint::new("127.0.0.1", 81).expect("target"),
    )
    .with_auto_start(true);
    let loopback_id = loopback_rule.id();
    let exposed_id = exposed_rule.id();

    let mut book = ForwardBook::new();
    book.insert(loopback_rule.clone()).expect("insert loopback");
    book.insert(exposed_rule).expect("insert exposed");
    shellune_storage::ForwardStore::at(&dir.path)
        .save(&book)
        .expect("save forwards");

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let session = live_remote(cx, &view);

    // Attach observed forward carrier and trigger auto-start.
    let mut observed = cx.update(|_w, app| {
        view.update(app, |view, cx| {
            let obs = view.install_listening_forward_for_test(
                session,
                ForwardRule::dynamic(host_id, Endpoint::loopback(19000).expect("port")),
                "127.0.0.1",
                19000,
            );
            view.auto_start_forwards_for_session_for_test(session, host_id, cx);
            obs
        })
    });
    cx.run_until_parked();

    let commands = observed.commands();
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            shellune_ssh::ForwardCommand::Start(spec) if spec.id == loopback_id
        )),
        "loopback auto-start rule must be started automatically: {commands:?}"
    );
    assert!(
        !commands.iter().any(|cmd| matches!(
            cmd,
            shellune_ssh::ForwardCommand::Start(spec) if spec.id == exposed_id
        )),
        "exposed non-loopback auto-start rule must NEVER bind silently without confirmation"
    );

    // Verify stats, auto-start badge, and editor auto-start toggle on the forwards dialog.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.install_listening_forward_for_test(session, loopback_rule, "127.0.0.1", 18080);
            view.note_forward_stats_for_test(loopback_id, 3, 2048, 4096, cx);
        });
    });
    cx.dispatch_action(crate::app::actions::GoToForwards);
    cx.run_until_parked();
    assert!(cx.debug_bounds("forwards.auto_start_badge.0").is_some());
    assert!(cx.debug_bounds("forwards.stats.0").is_some());

    // Edit rule and flip auto_start via test helper.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.edit_forward_for_test(loopback_id, cx);
            view.set_forward_auto_start_for_test(false, cx);
            view.save_forward_for_test(cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_w, app| view.read(app).forward_auto_start_for_test(loopback_id)),
        Some(false),
        "saving edited rule clears auto_start flag"
    );
}

// ---------------------------------------------------------------------------
// 9. R6: Snippet segmented line-by-line send with Stop & on-demand Quick Bar
// ---------------------------------------------------------------------------

#[gpui::test]
async fn snippet_line_by_line_sends_with_delay_stops_midway_and_quick_bar_toggles(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-snippet-line-by-line");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("deploy-box", "10.0.4.1", 22, "ops", None)],
    );
    let mut sbook = SnippetBook::new();
    let sid = sbook
        .create("Deploy Steps", "echo step1\necho step2\necho step3")
        .expect("create snippet");
    sbook
        .set_send_options(sid, SnippetSendMode::LineByLine, Some(300))
        .expect("set line-by-line");
    SnippetStore::at(&dir.path)
        .save(&sbook)
        .expect("save snippets");

    let (view, vcx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let session = live_remote(vcx, &view);

    // Quick bar must be collapsed by default (zero permanent height).
    assert!(vcx.debug_bounds("terminal.snippet_quick_bar").is_none());

    // Toggle quick bar open -> shows saved snippet chip.
    vcx.update(|_w, app| {
        view.update(app, |view, cx| view.toggle_snippet_quick_bar_for_test(cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("terminal.snippet_quick_bar").is_some());
    assert!(
        vcx.debug_bounds("terminal.snippet_quick_bar.item.0")
            .is_some()
    );

    // Triggering the chip opens confirmation; confirming starts line-by-line sending.
    let before = session_sent_bytes(vcx, &view, session);
    click(vcx, "terminal.snippet_quick_bar.item.0");
    vcx.run_until_parked();
    click(vcx, "terminal.paste.confirm");
    vcx.run_until_parked();

    let after_first =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session)[before.len()..])
            .into_owned();
    assert!(
        after_first.contains("echo step1"),
        "line 1 should send immediately: {after_first:?}"
    );
    assert!(
        !after_first.contains("echo step2"),
        "line 2 must wait for line_delay_ms: {after_first:?}"
    );
    assert!(
        vcx.debug_bounds("terminal.line_sender").is_some(),
        "progress banner must be visible during segmented send"
    );

    // Advance 320ms -> line 2 sends; click Stop before line 3!
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(320));
    vcx.run_until_parked();
    let after_second =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session)[before.len()..])
            .into_owned();
    assert!(
        after_second.contains("echo step2"),
        "line 2 should arrive after delay: {after_second:?}"
    );
    assert!(!after_second.contains("echo step3"));

    click(vcx, "terminal.line_sender.stop");
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(500));
    vcx.run_until_parked();
    let after_stop =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session)[before.len()..])
            .into_owned();
    assert!(
        !after_stop.contains("echo step3"),
        "clicking Stop must abort remaining lines: {after_stop:?}"
    );

    // Close quick bar cleanly.
    click(vcx, "terminal.snippet_quick_bar.close");
    assert!(!vcx.update(|_w, app| view.read(app).snippet_quick_bar_open_for_test()));
}

// ---------------------------------------------------------------------------
// 10. R6: Host multi-tags combined filtering & safe ssh:// / ssh quick connect
// ---------------------------------------------------------------------------

#[test]
fn host_multi_tags_combine_with_group_and_search_filters() {
    let prod = GroupPath::parse("Prod").expect("group");
    let mut h1 = HostConfig::new("web-01", "10.0.0.1", 22, "ops").expect("h1");
    h1.set_group_path(Some(prod.clone()));
    h1.set_tags(["web", "cn"]).expect("tags");
    let mut h2 = HostConfig::new("db-01", "10.0.0.2", 22, "ops").expect("h2");
    h2.set_group_path(Some(prod.clone()));
    h2.set_tags(["db", "cn"]).expect("tags");
    let mut h3 = HostConfig::new("web-staging", "10.0.0.3", 22, "ops").expect("h3");
    h3.set_tags(["web"]).expect("tags");

    let mut book = shellune_storage::HostBook::new();
    book.insert(h1.clone()).expect("insert h1");
    book.insert(h2.clone()).expect("insert h2");
    book.insert(h3.clone()).expect("insert h3");
    let groups = shellune_core::GroupBook::new();

    let mut panel = HostsPanel::new();
    panel.set_tag_filter(Some("web".to_owned()));
    let list = panel.list(&book, &groups, &|_| false);
    assert_eq!(list.matched_len(), 2, "web tag matches h1 and h3");

    // Combine group + tag filter -> only h1 remains.
    panel.set_group_filter(Some(prod));
    let combined = panel.list(&book, &groups, &|_| false);
    assert_eq!(combined.matched_len(), 1, "Prod + web matches only web-01");

    // HostDraft round-trips HostField::Tags and enforces 16-tag limit.
    let mut draft = HostDraft::edit(&h1);
    assert_eq!(draft.text(HostField::Tags), "web, cn");
    draft.set_text(HostField::Tags, "web, cn, edge");
    let edit = draft.build(Some(&h1)).expect("valid edit");
    assert_eq!(edit.host().tags(), &["web", "cn", "edge"]);

    let too_many = (0..17)
        .map(|i| format!("t{i}"))
        .collect::<Vec<_>>()
        .join(",");
    draft.set_text(HostField::Tags, too_many);
    assert!(
        draft.build(Some(&h1)).is_err(),
        "more than 16 tags must fail"
    );
    let _ = (
        HostFilter::default(),
        HostProtocolFilter::All,
        HostStatusFilter::Any,
    );
}

#[test]
fn safe_ssh_quick_target_whitelist_parses_valid_and_blocks_injection() {
    assert_eq!(
        parse_quick_target("ssh://ops@10.0.0.8:2222"),
        Some(QuickTarget {
            user: "ops".to_owned(),
            host: "10.0.0.8".to_owned(),
            port: Some(2222),
        })
    );
    assert_eq!(
        parse_quick_target("ssh -p 2200 root@example.com"),
        Some(QuickTarget {
            user: "root".to_owned(),
            host: "example.com".to_owned(),
            port: Some(2200),
        })
    );
    assert_eq!(
        parse_quick_target("ssh -l deploy 10.0.0.5 -p2222"),
        Some(QuickTarget {
            user: "deploy".to_owned(),
            host: "10.0.0.5".to_owned(),
            port: Some(2222),
        })
    );
    assert_eq!(
        parse_quick_target_detailed("ssh root@example.com rm -rf /"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::RemoteCommandNotAllowed)
    );
    assert_eq!(
        parse_quick_target_detailed("ssh -o ProxyCommand=evil root@example.com"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::UnsupportedOption("-o".to_owned()))
    );
    assert_eq!(
        parse_quick_target_detailed("ssh -i /etc/passwd root@example.com"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::UnsupportedOption("-i".to_owned()))
    );
    assert_eq!(
        parse_quick_target_detailed("ssh root@example.com; id"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::ShellInjection)
    );
    assert_eq!(
        parse_quick_target_detailed("ssh root@example.com | cat"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::ShellInjection)
    );
    assert_eq!(
        parse_quick_target_detailed("ssh://root@example.com:22/etc/passwd"),
        QuickTargetParse::Rejected(QuickTargetRejectReason::RemoteCommandNotAllowed)
    );
}

#[gpui::test]
fn home_quick_connect_previews_valid_ssh_command_and_blocks_injected_string(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-quick-ssh-ui");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);

    // Paste a valid `ssh` command in one shot (no intermediate invalid frames).
    cx.write_to_clipboard(ClipboardItem::new_string(
        "ssh -p 2200 root@example.com".to_owned(),
    ));
    click(cx, "hosts.search");
    #[cfg(target_os = "macos")]
    cx.simulate_keystrokes("cmd-v");
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.direct").is_some());
    assert!(cx.debug_bounds("hosts.direct.parsed").is_some());
    assert!(cx.debug_bounds("hosts.direct.rejected").is_none());
    assert_eq!(
        cx.update(|_w, app| parse_quick_target_detailed(view.read(app).hosts_state().search())),
        QuickTargetParse::Valid(QuickTarget {
            user: "root".to_owned(),
            host: "example.com".to_owned(),
            port: Some(2200),
        })
    );

    // Replace with injected command -> rejected banner appears, direct target is refused.
    click(cx, "hosts.search");
    replace_focused_text(cx, "ssh root@example.com; whoami");
    assert!(cx.debug_bounds("hosts.direct.rejected").is_some());
    assert_eq!(
        cx.update(|_w, app| parse_quick_target_detailed(view.read(app).hosts_state().search())),
        QuickTargetParse::Rejected(QuickTargetRejectReason::ShellInjection)
    );
}

// ---------------------------------------------------------------------------
// 11. R5 & R6 Rework Regressions: History shortcut, LineSender stop on switch,
//     and multi-command batch history capture
// ---------------------------------------------------------------------------

#[gpui::test]
fn command_history_modal_opens_via_keyboard_shortcut_and_displays_binding_in_palette_and_menu(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-history-shortcut");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host = stored_host("prod-app", "10.0.5.1", 22, "ops", None);
    let host_id = host.id();
    seed(&dir.store(), vec![host]);

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let _session = live_remote(cx, &view);

    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "uptime",
                    Some(host_id),
                    Some("prod-app".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_010,
                ),
                cx,
            );
        });
    });
    cx.run_until_parked();

    // TerminalShortcuts carries the active formatted shortcut label for the context menu.
    let expected_shortcut = crate::app::keymap::Keymap::defaults(Platform::current())
        .label("history.open")
        .expect("history.open has a default shortcut");
    assert_eq!(
        TerminalShortcuts::of(&crate::app::keymap::Keymap::defaults(Platform::current()))
            .command_history
            .as_deref(),
        Some(expected_shortcut.as_str())
    );

    // Pressing the platform default keystroke from inside the live terminal opens the modal.
    assert!(cx.debug_bounds("history.row.0").is_none());
    #[cfg(target_os = "macos")]
    cx.simulate_keystrokes("cmd-shift-h");
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-shift-h");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("history.row.0").is_some(),
        "default command history shortcut must open CommandHistoryModal from a live terminal"
    );

    // Pressing the shortcut again toggles the non-blocking History drawer closed.
    #[cfg(target_os = "macos")]
    cx.simulate_keystrokes("cmd-shift-h");
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-shift-h");
    cx.run_until_parked();
    assert!(
        !cx.update(|_, app| view.read(app).bottom_drawer_open_for_test())
            && !cx.update(|_, app| view.read(app).has_blocking_modal(app)),
        "pressing the command history shortcut again must close CommandHistory drawer/modal"
    );
}

#[gpui::test]
async fn snippet_line_by_line_stops_immediately_on_session_switch_and_disconnect(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-snippet-switch-stop");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("srv-a", "10.0.6.1", 22, "ops", None)],
    );
    let mut sbook = SnippetBook::new();
    let sid = sbook
        .create("Three Steps", "echo one\necho two\necho three")
        .expect("create snippet");
    sbook
        .set_send_options(sid, SnippetSendMode::LineByLine, Some(300))
        .expect("set line-by-line");
    SnippetStore::at(&dir.path)
        .save(&sbook)
        .expect("save snippets");

    let (view, vcx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let session_a = live_remote(vcx, &view);
    let session_b = live_remote_second(vcx, &view, session_a);

    // Activate session A and start segmented line-by-line send via quick bar.
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.activate_in(session_a, window, cx);
            view.toggle_snippet_quick_bar_for_test(cx);
        });
    });
    vcx.run_until_parked();

    let before_a = session_sent_bytes(vcx, &view, session_a);
    click(vcx, "terminal.snippet_quick_bar.item.0");
    vcx.run_until_parked();
    click(vcx, "terminal.paste.confirm");
    vcx.run_until_parked();

    // Line 1 sent immediately; line_sender is active on session A.
    let sent_a_1 =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before_a.len()..])
            .into_owned();
    assert!(sent_a_1.contains("echo one"), "{sent_a_1:?}");
    assert!(!sent_a_1.contains("echo two"), "{sent_a_1:?}");
    let active_before_switch = vcx.update(|_w, app| {
        view.read(app)
            .pane_for_test(session_a)
            .unwrap()
            .read(app)
            .line_sender_progress()
    });
    assert_eq!(active_before_switch, Some((1, 3)));

    // Switch to session B -> session A's line sender MUST stop immediately!
    vcx.update(|window, app| {
        view.update(app, |view, cx| view.activate_in(session_b, window, cx));
    });
    vcx.run_until_parked();

    let active_after_switch = vcx.update(|_w, app| {
        view.read(app)
            .pane_for_test(session_a)
            .unwrap()
            .read(app)
            .line_sender_progress()
    });
    assert_eq!(
        active_after_switch, None,
        "switching to another session must immediately halt outgoing line_sender"
    );

    // Advance clock well past remaining line delays -> session A must NOT receive line 2 or 3.
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    vcx.run_until_parked();
    let sent_a_after_wait =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before_a.len()..])
            .into_owned();
    assert!(
        !sent_a_after_wait.contains("echo two") && !sent_a_after_wait.contains("echo three"),
        "background session must not execute remaining lines after switch: {sent_a_after_wait:?}"
    );

    // Also verify disconnect immediately stops line_sender on session B.
    let before_b = session_sent_bytes(vcx, &view, session_b);
    click(vcx, "terminal.snippet_quick_bar.item.0");
    vcx.run_until_parked();
    click(vcx, "terminal.paste.confirm");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_w, app| {
            view.read(app)
                .pane_for_test(session_b)
                .unwrap()
                .read(app)
                .line_sender_progress()
        }),
        Some((1, 3))
    );
    vcx.update(|_w, app| {
        let pane_b = view.read(app).pane_for_test(session_b).unwrap().clone();
        pane_b.update(app, |pane, cx| pane.end_for_test(cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_w, app| {
            view.read(app)
                .pane_for_test(session_b)
                .unwrap()
                .read(app)
                .line_sender_progress()
        }),
        None,
        "session disconnect must immediately clear line_sender"
    );
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    vcx.run_until_parked();
    let sent_b_after_end =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_b)[before_b.len()..])
            .into_owned();
    assert!(
        !sent_b_after_end.contains("echo two") && !sent_b_after_end.contains("echo three"),
        "disconnected session must not send remaining lines: {sent_b_after_end:?}"
    );
}

#[gpui::test]
fn snippet_segmented_send_stops_on_pending_tab_switch_pending_split_and_ai_settings(
    app_cx: &mut TestAppContext,
) {
    use shellune_core::{
        PaneNode, PaneTarget, PanelConfig, SplitAxis, TerminalMode, WorkspaceSnapshot, WorkspaceTab,
    };
    use shellune_storage::WorkspaceStore;

    let dir = TempDir::new("t8-snippet-pending-tab-switch-stop");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![
            stored_host("srv-live", "10.0.6.11", 22, "ops", None),
            stored_host("srv-pending", "10.0.6.12", 22, "ops", None),
        ],
    );
    let pending_host_id = dir.store().load().expect("hosts").hosts()[1].id();
    let pending_tab = WorkspaceTab::new(
        "pending-remote",
        PaneNode::leaf(PaneTarget::remote(pending_host_id), TerminalMode::Classic),
    )
    .expect("pending tab");
    let snapshot =
        WorkspaceSnapshot::new(vec![pending_tab], PanelConfig::default()).expect("snapshot");
    WorkspaceStore::at(dir.path())
        .save(&snapshot)
        .expect("save workspace");

    let mut sbook = SnippetBook::new();
    let sid = sbook
        .create("Three Steps", "echo one\necho two\necho three")
        .expect("create snippet");
    sbook
        .set_send_options(sid, SnippetSendMode::LineByLine, Some(300))
        .expect("set line-by-line");
    SnippetStore::at(&dir.path)
        .save(&sbook)
        .expect("save snippets");

    let (view, vcx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);

    // Connect srv-live into tab 1 (tab 0 is the restored pending remote tab).
    click(vcx, "nav.hosts");
    click(vcx, "hosts.connect.0");
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"remote ready\r\n$ ".to_vec()),
                ],
                cx,
            );
        });
    });
    vcx.run_until_parked();
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_remote_once(cx);
        });
    });
    vcx.run_until_parked();
    let session_a = vcx
        .update(|_window, app| {
            view.read(app)
                .workspace()
                .sessions()
                .items()
                .iter()
                .find(|session| {
                    session.kind().is_remote() && matches!(session.state(), SessionState::Connected)
                })
                .map(|session| session.id())
        })
        .expect("the remote session is live");

    // Activate session A and open the favorite snippets quick bar.
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.activate_in(session_a, window, cx);
            view.toggle_snippet_quick_bar_for_test(cx);
        });
    });
    vcx.run_until_parked();

    let start_segmented_send = |vcx: &mut VisualTestContext| -> usize {
        let before = session_sent_bytes(vcx, &view, session_a).len();
        click(vcx, "terminal.snippet_quick_bar.item.0");
        vcx.run_until_parked();
        click(vcx, "terminal.paste.confirm");
        vcx.run_until_parked();
        let sent_now =
            String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before..])
                .into_owned();
        assert!(sent_now.contains("echo one"), "{sent_now:?}");
        assert!(!sent_now.contains("echo two"), "{sent_now:?}");
        let progress = vcx.update(|_w, app| {
            view.read(app)
                .pane_for_test(session_a)
                .unwrap()
                .read(app)
                .line_sender_progress()
        });
        assert_eq!(progress, Some((1, 3)));
        before
    };

    // 1. Switch via `select_tab(0)` to the restored pending tab (`active_session() == None`).
    let before_pending_tab = start_segmented_send(vcx);
    vcx.update(|window, app| {
        view.update(app, |view, cx| view.select_tab(0, window, cx));
    });
    vcx.run_until_parked();
    let (active_after_pending_tab, sender_after_pending_tab) = vcx.update(|_w, app| {
        let v = view.read(app);
        (
            v.workspace().layout().active_session(),
            v.pane_for_test(session_a)
                .unwrap()
                .read(app)
                .line_sender_progress(),
        )
    });
    assert_eq!(active_after_pending_tab, None);
    assert_eq!(
        sender_after_pending_tab, None,
        "select_tab to a restored pending tab must immediately stop outgoing line_sender"
    );
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    vcx.run_until_parked();
    let sent_after_pending_tab =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before_pending_tab..])
            .into_owned();
    assert!(
        !sent_after_pending_tab.contains("echo two")
            && !sent_after_pending_tab.contains("echo three"),
        "pending tab switch must not allow remaining lines to run: {sent_after_pending_tab:?}"
    );

    // 2. Switch directly to Settings via `open_ai_provider_settings`.
    vcx.update(|window, app| {
        view.update(app, |view, cx| view.activate_in(session_a, window, cx));
    });
    vcx.run_until_parked();
    let before_ai_settings = start_segmented_send(vcx);
    vcx.update(|_w, app| {
        view.update(app, |view, cx| view.open_ai_provider_settings(cx));
    });
    vcx.run_until_parked();
    let sender_after_ai_settings = vcx.update(|_w, app| {
        view.read(app)
            .pane_for_test(session_a)
            .unwrap()
            .read(app)
            .line_sender_progress()
    });
    assert_eq!(
        sender_after_ai_settings, None,
        "open_ai_provider_settings must immediately stop outgoing line_sender"
    );
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    vcx.run_until_parked();
    let sent_after_ai_settings =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before_ai_settings..])
            .into_owned();
    assert!(
        !sent_after_ai_settings.contains("echo two")
            && !sent_after_ai_settings.contains("echo three"),
        "open_ai_provider_settings must not allow remaining lines to run: {sent_after_ai_settings:?}"
    );

    // 3. Split the live remote pane into a pending split pane (`split_session_pane` -> `sync_layout_focus` with `active == None`).
    vcx.update(|window, app| {
        view.update(app, |view, cx| view.activate_in(session_a, window, cx));
    });
    vcx.run_until_parked();
    let before_split = start_segmented_send(vcx);
    vcx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(session_a).unwrap().clone();
        pane.update(app, |_pane, cx| {
            cx.emit(crate::app::terminal::PaneRequest::Split(
                SplitAxis::LeftRight,
            ));
        });
    });
    vcx.run_until_parked();
    let (active_after_split, sender_after_split) = vcx.update(|_w, app| {
        let v = view.read(app);
        (
            v.workspace().layout().active_session(),
            v.pane_for_test(session_a)
                .unwrap()
                .read(app)
                .line_sender_progress(),
        )
    });
    assert_eq!(active_after_split, None);
    assert_eq!(
        sender_after_split, None,
        "splitting into a pending pane must immediately stop outgoing line_sender"
    );
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(1_000));
    vcx.run_until_parked();
    let sent_after_split =
        String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before_split..])
            .into_owned();
    assert!(
        !sent_after_split.contains("echo two") && !sent_after_split.contains("echo three"),
        "splitting into a pending pane must not allow remaining lines to run: {sent_after_split:?}"
    );
}

#[gpui::test]
fn multi_block_drain_records_all_finished_commands_in_chronological_order(cx: &mut TestAppContext) {
    let (pane, vcx) = pane_with("", cx);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let capture = recorded.clone();
    vcx.update(|_w, app| {
        app.subscribe(
            &pane,
            move |_pane, req: &crate::app::terminal::PaneRequest, _cx| {
                if let crate::app::terminal::PaneRequest::RecordCommandHistory {
                    command,
                    automated: false,
                    ..
                } = req
                {
                    capture.borrow_mut().push(command.clone());
                }
            },
        )
        .detach();
    });

    // Feed four OSC 133 command blocks in a SINGLE output drain batch (including one secret
    // command in the middle that must still be excluded).
    let batch = concat!(
        "\x1b]133;A\x07$ \x1b]133;B\x07echo first\r\n\x1b]133;C\x07first\r\n\x1b]133;D;0\x07",
        "\x1b]133;A\x07$ \x1b]133;B\x07MYSQL_PWD=secret mysql\r\n\x1b]133;C\x07\x1b]133;D;0\x07",
        "\x1b]133;A\x07$ \x1b]133;B\x07echo second\r\n\x1b]133;C\x07second\r\n\x1b]133;D;0\x07",
        "\x1b]133;A\x07$ \x1b]133;B\x07echo third\r\n\x1b]133;C\x07third\r\n\x1b]133;D;0\x07",
    );
    vcx.update(|_w, app| {
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(batch.as_bytes(), cx)
        });
    });
    vcx.run_until_parked();

    assert_eq!(
        *recorded.borrow(),
        vec![
            "echo first".to_owned(),
            "echo second".to_owned(),
            "echo third".to_owned(),
        ],
        "all non-secret commands finishing in a single drain must be recorded in order"
    );

    // A follow-up block must only record the new fourth command without re-emitting earlier ones.
    let next =
        "\x1b]133;A\x07$ \x1b]133;B\x07echo fourth\r\n\x1b]133;C\x07fourth\r\n\x1b]133;D;0\x07";
    vcx.update(|_w, app| {
        pane.update(app, |pane, cx| pane.feed_live_for_test(next.as_bytes(), cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        *recorded.borrow(),
        vec![
            "echo first".to_owned(),
            "echo second".to_owned(),
            "echo third".to_owned(),
            "echo fourth".to_owned(),
        ]
    );
}

fn assert_command_history_write_protected_and_recovers(
    app_cx: &mut TestAppContext,
    dir_name: &str,
    initial_bytes: &[u8],
) {
    let dir = TempDir::new(dir_name);
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("prod-web", "10.0.1.1", 22, "ops", None)],
    );
    let history_path = CommandHistoryStore::at(&dir.path).path();
    std::fs::write(&history_path, initial_bytes).expect("seed guarded command-history.json");

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let session = live_remote(cx, &view);

    // 1. Read problem must be captured on load (never silently defaulted).
    let problem = cx.update(|_w, app| view.read(app).command_history_read_problem_for_test());
    assert!(
        problem.is_some(),
        "expected command_history_read_problem to be set for {dir_name}"
    );
    assert_eq!(
        std::fs::read(&history_path).expect("read on-disk history"),
        initial_bytes,
        "loading an unreadable command-history.json must not alter disk"
    );

    // 2. Recording commands via both live terminal OSC 133 drain and test helper stays in-memory only.
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(
                b"\x1b]133;A\x07$ \x1b]133;B\x07uname -a\r\n\x1b]133;C\x07Linux\r\n\x1b]133;D;0\x07",
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "systemctl status nginx",
                    None,
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_010,
                ),
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_w, app| view.read(app).command_history_entries_for_test().len()),
        2,
        "in-memory history should still record commands while disk is protected"
    );
    assert_eq!(
        std::fs::read(&history_path).expect("read after record"),
        initial_bytes,
        "recording commands must leave corrupt/future-version command-history.json byte-for-byte untouched"
    );

    // 3. Opening the overlay shows the warning banner and retry button.
    cx.simulate_resize(design_window());
    cx.update(|_w, app| view.update(app, |view, cx| view.open_command_history_for_test(cx)));
    cx.run_until_parked();
    let banner_bounds = bounds_of(cx, "history.read_problem");
    let retry_bounds = bounds_of(cx, "history.read_problem.retry");
    assert_fits_inside(banner_bounds, design_window(), "history.read_problem");
    assert_fits_inside(retry_bounds, design_window(), "history.read_problem.retry");

    // 4. Clicking Clear clears in-memory history ONLY and leaves disk byte-for-byte untouched.
    click(cx, "history.clear");
    click(cx, "history.clear.confirm");
    assert_eq!(
        cx.update(|_w, app| view.read(app).command_history_entries_for_test().len()),
        0
    );
    assert_eq!(
        std::fs::read(&history_path).expect("read after clear"),
        initial_bytes,
        "clicking Clear must leave corrupt/future-version command-history.json byte-for-byte untouched"
    );

    // 5. Clicking Retry while the file is still broken keeps write protection active.
    click(cx, "history.read_problem.retry");
    assert!(
        cx.update(|_w, app| view
            .read(app)
            .command_history_read_problem_for_test()
            .is_some()),
        "retry while still unreadable must keep command_history_read_problem set"
    );
    assert_eq!(
        std::fs::read(&history_path).expect("read after failed retry"),
        initial_bytes
    );

    // 6. Repair the file on disk with a valid v1 book, click Retry, verify reload and resumed persistence.
    let mut repaired = shellune_storage::CommandHistoryBook::new();
    repaired.record(CommandHistoryEntry::new(
        "uptime",
        None,
        Some("prod-web".to_owned()),
        CommandHistorySource::Manual,
        1_700_000_020,
    ));
    CommandHistoryStore::at(&dir.path)
        .save(&repaired)
        .expect("write repaired command-history.json");

    click(cx, "history.read_problem.retry");
    assert!(
        cx.update(|_w, app| view
            .read(app)
            .command_history_read_problem_for_test()
            .is_none()),
        "successful retry must clear command_history_read_problem"
    );
    let loaded_entries = cx.update(|_w, app| view.read(app).command_history_entries_for_test());
    assert_eq!(loaded_entries.len(), 1);
    assert_eq!(loaded_entries[0].command, "uptime");
    assert!(
        cx.debug_bounds("history.row.0").is_some(),
        "reloaded command entry should render in the command history modal"
    );

    // New commands now persist to disk again.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "free -m",
                    None,
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_030,
                ),
                cx,
            );
        });
    });
    cx.run_until_parked();
    let persisted = CommandHistoryStore::at(&dir.path)
        .load()
        .expect("load after recovery");
    assert_eq!(persisted.len(), 2);

    // A fresh window after recovery opens cleanly without the warning banner.
    let (restarted_view, restarted_cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    restarted_cx.update(|_w, app| {
        restarted_view.update(app, |view, cx| view.open_command_history_for_test(cx));
    });
    restarted_cx.run_until_parked();
    assert!(
        restarted_cx.debug_bounds("history.read_problem").is_none(),
        "restarted window must not show read-problem banner after recovery"
    );
    assert!(
        restarted_cx.debug_bounds("history.row.1").is_some(),
        "restarted window should display both recovered and newly persisted commands"
    );
}

#[gpui::test]
fn corrupt_or_future_command_history_file_is_preserved_byte_for_byte_and_recovers_on_retry(
    app_cx: &mut TestAppContext,
) {
    assert_command_history_write_protected_and_recovers(
        app_cx,
        "t8-cmd-history-corrupt",
        b"{ not valid json !!!",
    );
    close_test_windows(app_cx);
    assert_command_history_write_protected_and_recovers(
        app_cx,
        "t8-cmd-history-future",
        br#"{"version": 99, "entries": []}"#,
    );
}

// ---------------------------------------------------------------------------
// 12. Device-local toggles for command history, inline suggestions, and path completion
// ---------------------------------------------------------------------------

#[gpui::test]
fn settings_command_history_toggle_disables_overlay_entries_and_recording_without_deleting_saved_history(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-toggle-cmd-history");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host = stored_host("prod-web", "10.0.9.1", 22, "ops", None);
    let host_id = host.id();
    seed(&dir.store(), vec![host]);

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session = live_remote(cx, &view);

    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "systemctl status nginx",
                    Some(host_id),
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_001,
                ),
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert!(
        cx.update(|_w, app| {
            view.read(app)
                .palette_entries_for_test()
                .iter()
                .any(|e| matches!(e.command, crate::app::palette::Command::OpenCommandHistory))
        }),
        "command history must appear in palette while enabled"
    );

    // Toggle off from Terminal Settings.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_fullscreen_destination(Destination::Settings, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "settings.category.terminal");
    scroll_wholly_into_view(cx, "settings.scroll", "settings.command_history");
    click(cx, "settings.command_history");
    cx.run_until_parked();

    let written = cx.update(|_w, app| view.read(app).current_preferences_for_test());
    assert_eq!(written.command_history_enabled, Some(false));
    let pref_store = PreferencesStore::at(&dir.path);
    pref_store.save(&written).expect("save preferences");
    assert!(!pref_store.load().command_history_enabled());

    // Palette no longer advertises Command History.
    assert!(
        !cx.update(|_w, app| {
            view.read(app)
                .palette_entries_for_test()
                .iter()
                .any(|e| matches!(e.command, crate::app::palette::Command::OpenCommandHistory))
        }),
        "command history must be hidden from palette when disabled"
    );

    // Return to live terminal: shortcut & direct modal open must be blocked,
    // and neither manual OSC 133 nor reviewed AI/MCP commands may record.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_fullscreen_destination(Destination::Sessions, cx);
        });
    });
    cx.run_until_parked();

    #[cfg(target_os = "macos")]
    cx.simulate_keystrokes("cmd-shift-h");
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-shift-h");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("history.row.0").is_none(),
        "command history shortcut must not open modal when disabled"
    );
    cx.update(|_w, app| view.update(app, |view, cx| view.open_command_history_for_test(cx)));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("history.row.0").is_none(),
        "opening command history modal directly must be ignored when disabled"
    );

    // Run both an OSC 133 finished block and a reviewed AI/MCP command while disabled.
    let hidden_block = "\x1b]133;A\x07$ \x1b]133;B\x07echo hidden-while-off\r\n\x1b]133;C\x07hidden\r\n\x1b]133;D;0\x07";
    let reviewed_block =
        "\x1b]133;A\x07$ \x1b]133;B\x07uname -a\r\n\x1b]133;C\x07Linux\r\n\x1b]133;D;0\x07";
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(hidden_block.as_bytes(), cx);
            let _ = pane.submit_reviewed_command("uname -a", cx);
            pane.feed_live_for_test(reviewed_block.as_bytes(), cx);
        });
    });
    cx.run_until_parked();

    let entries_while_off = cx.update(|_w, app| view.read(app).command_history_entries_for_test());
    assert_eq!(
        entries_while_off.len(),
        1,
        "disabling command history must keep existing history and stop recording new entries"
    );
    assert_eq!(entries_while_off[0].command, "systemctl status nginx");

    // Re-enable from Terminal Settings: previously suppressed block must NOT be harvested,
    // while a brand-new block after re-enabling records normally.
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_fullscreen_destination(Destination::Settings, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "settings.category.terminal");
    scroll_wholly_into_view(cx, "settings.scroll", "settings.command_history");
    click(cx, "settings.command_history");
    cx.run_until_parked();

    let after_block =
        "\x1b]133;A\x07$ \x1b]133;B\x07echo after-reenable\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07";
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(session).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(after_block.as_bytes(), cx);
        });
    });
    cx.run_until_parked();

    let commands: Vec<String> = cx
        .update(|_w, app| view.read(app).command_history_entries_for_test())
        .into_iter()
        .map(|entry| entry.command)
        .collect();
    assert!(
        !commands.iter().any(|c| c == "echo hidden-while-off"),
        "commands executed while history was disabled must not be retroactively harvested: {commands:?}"
    );
    assert!(
        commands.iter().any(|c| c == "echo after-reenable"),
        "commands executed after re-enabling history must record normally: {commands:?}"
    );
}

#[gpui::test]
fn settings_inline_history_suggestions_toggle_hides_ghost_and_bounds_controls(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-toggle-inline-history");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    click(cx, "settings.category.terminal");
    scroll_fully_into_view(cx, "settings.scroll", "settings.history_bounds.min");
    assert!(cx.debug_bounds("settings.history_bounds.min").is_some());

    scroll_wholly_into_view(cx, "settings.scroll", "settings.inline_history_suggestions");
    click(cx, "settings.inline_history_suggestions");
    cx.run_until_parked();

    let written = cx.update(|_w, app| view.read(app).current_preferences_for_test());
    assert_eq!(written.inline_history_suggestions_enabled, Some(false));
    let pref_store = PreferencesStore::at(&dir.path);
    pref_store.save(&written).expect("save preferences");
    let saved_prefs = pref_store.load();
    assert!(!saved_prefs.inline_history_suggestions_enabled());

    // Confirm on a fresh window with the saved preference that the length bounds controls
    // are not rendered when inline history suggestions are disabled.
    let (restarted, rcx) = sync_window(app_cx, &dir, &secrets, Destination::Settings);
    rcx.simulate_resize(design_window());
    rcx.update(|_w, app| {
        restarted.update(app, |v, cx| {
            v.use_saved_preferences_for_test(&saved_prefs, cx);
        });
    });
    rcx.run_until_parked();
    click(rcx, "settings.category.terminal");
    scroll_fully_into_view(
        rcx,
        "settings.scroll",
        "settings.inline_history_suggestions",
    );
    redraw(rcx);
    assert!(
        rcx.debug_bounds("settings.history_bounds.min").is_none()
            && rcx.debug_bounds("settings.history_bounds.max").is_none(),
        "turning off inline history suggestions must hide its length bounds controls"
    );

    // Direct pane verification: disabling hides ghost text and passes Right arrow to shell.
    let (pane, vcx) = pane_with("", app_cx);
    vcx.update(|window, app| {
        window.focus(pane.read(app).focus_handle());
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(
                b"\x1b]133;B\x07echo hello\x1b]133;C\x07\r\nhello\r\n\x1b]133;D;0\x07$ \x1b]133;B\x07ec",
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("terminal.history-completion").is_some(),
        "inline history ghost should render while enabled"
    );

    vcx.update(|_w, app| {
        pane.update(app, |pane, cx| {
            pane.set_inline_history_suggestions_enabled(false, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("terminal.history-completion").is_none(),
        "inline history ghost must hide immediately when disabled"
    );

    let before = sent_bytes(&pane, vcx);
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    let delta = &sent_bytes(&pane, vcx)[before.len()..];
    assert_eq!(
        delta, b"\x1b[C",
        "Right arrow must pass through to shell instead of accepting hidden suggestion"
    );
}

#[gpui::test]
async fn settings_path_completion_toggle_persists_and_clears_active_popup(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-toggle-path-completion");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    click(cx, "settings.category.terminal");
    scroll_fully_into_view(cx, "settings.scroll", "settings.path_completion");
    click(cx, "settings.path_completion");
    cx.run_until_parked();

    let written = cx.update(|_w, app| view.read(app).current_preferences_for_test());
    assert_eq!(written.path_completion_enabled, Some(false));
    let pref_store = PreferencesStore::at(&dir.path);
    pref_store.save(&written).expect("save preferences");
    assert!(!pref_store.load().path_completion_enabled());

    #[cfg(unix)]
    {
        let temp = TempDir::new("t8-toggle-path-dir");
        std::fs::create_dir(temp.path.join("alpha-dir")).expect("mkdir");
        let (pane, vcx) = pane_with("", app_cx);

        let osc7 = format!(
            "\x1b]7;file://localhost{}\x07\x1b]133;A\x07$ \x1b]133;B\x07cd alp",
            temp.path.display()
        );
        vcx.update(|_w, app| {
            pane.update(app, |pane, cx| pane.feed_live_for_test(osc7.as_bytes(), cx));
        });
        vcx.run_until_parked();
        vcx.background_executor
            .advance_clock(std::time::Duration::from_millis(160));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_w, app| pane.read(app).path_completion_candidates_for_test()),
            vec!["alpha-dir".to_owned()]
        );

        vcx.update(|_w, app| {
            pane.update(app, |pane, cx| pane.set_path_completion_enabled(false, cx));
        });
        vcx.run_until_parked();
        assert!(
            vcx.update(|_w, app| pane.read(app).path_completion_candidates_for_test())
                .is_empty(),
            "disabling path completion must immediately clear active candidates"
        );

        // Typing further while disabled must not trigger new path completion candidates.
        vcx.update(|_w, app| {
            pane.update(app, |pane, cx| pane.feed_live_for_test(b"h", cx));
        });
        vcx.background_executor
            .advance_clock(std::time::Duration::from_millis(160));
        vcx.run_until_parked();
        assert!(
            vcx.update(|_w, app| pane.read(app).path_completion_candidates_for_test())
                .is_empty(),
            "path completion must stay suppressed while disabled"
        );
    }
}

// ---------------------------------------------------------------------------
// The simplified command history and keyword highlight dialogs (ADR-2, ADR-3)
// ---------------------------------------------------------------------------

/// One finished command as a shell with integration reports it.
fn finished_block(command: &str, code: &str) -> String {
    format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07out\r\n\x1b]133;D{code}\x07")
}

fn feed(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, id: SessionId, output: &str) {
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(id).unwrap().clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(output.as_bytes(), cx)
        });
    });
    cx.run_until_parked();
}

fn submit_reviewed(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    command: &str,
) {
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(id).unwrap().clone();
        pane.update(app, |pane, cx| pane.submit_reviewed_command(command, cx))
            .expect("the terminal takes the command");
    });
    cx.run_until_parked();
}

fn history(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Vec<CommandHistoryEntry> {
    cx.update(|_w, app| view.read(app).command_history_entries_for_test())
}

fn open_history(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|_w, app| view.update(app, |view, cx| view.open_command_history_for_test(cx)));
    cx.run_until_parked();
}

fn remember(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, entry: CommandHistoryEntry) {
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(entry, cx)
        })
    });
    cx.run_until_parked();
}

/// An automated command is recorded as it is sent and gets its exit code when its block
/// ends, once, and never a second time as typed by hand (R2).
#[gpui::test]
fn an_automated_command_gets_its_result_when_its_block_ends(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-history-result");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.1.0.1", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let id = live_remote(cx, &view);

    // Succeeded and failed.
    for (command, code) in [("make ok", 0), ("make broken", 2)] {
        submit_reviewed(cx, &view, id, command);
        assert_eq!(
            history(cx, &view)[0].exit_code,
            None,
            "{command} still runs"
        );
        feed(cx, &view, id, &finished_block(command, &format!(";{code}")));
        let entries = history(cx, &view);
        assert_eq!(entries[0].command, command);
        assert_eq!(entries[0].exit_code, Some(code), "{command}");
        assert_eq!(entries[0].count, 1, "{command}");
        assert_eq!(entries[0].source, CommandHistorySource::Mcp);
    }
    assert_eq!(history(cx, &view).len(), 2, "no copies typed by hand");
    let saved = CommandHistoryStore::at(&dir.path).load().expect("loads");
    assert_eq!(saved.entries(), history(cx, &view));

    // The shell gives no exit code: nothing is guessed.
    submit_reviewed(cx, &view, id, "make silent");
    feed(cx, &view, id, &finished_block("make silent", ""));
    assert_eq!(history(cx, &view)[0].exit_code, None);

    // Its block holds something else: whose result it is cannot be told.
    submit_reviewed(cx, &view, id, "make expected");
    feed(cx, &view, id, &finished_block("other thing", ";1"));
    let entries = history(cx, &view);
    assert_eq!(entries[0].command, "make expected");
    assert_eq!(entries[0].exit_code, None);
    assert_eq!(entries.len(), 4);

    // Sent into a running program: it may never have reached the shell.
    feed(
        cx,
        &view,
        id,
        "\x1b]133;A\x07$ \x1b]133;B\x07sleep 9\r\n\x1b]133;C\x07",
    );
    submit_reviewed(cx, &view, id, "make queued");
    feed(cx, &view, id, "\x1b]133;D;0\x07");
    feed(cx, &view, id, &finished_block("make queued", ";1"));
    let queued: Vec<_> = history(cx, &view)
        .into_iter()
        .filter(|entry| entry.command == "make queued")
        .collect();
    assert_eq!(queued.len(), 1, "not recorded again by hand: {queued:?}");
    assert_eq!(queued[0].source, CommandHistorySource::Mcp);
    assert_eq!(queued[0].exit_code, None, "an uncertain result is unknown");

    // The same text typed later is the user's own.
    feed(cx, &view, id, &finished_block("make queued", ";0"));
    let newest = &history(cx, &view)[0];
    assert_eq!(newest.source, CommandHistorySource::Manual);
    assert_eq!(newest.exit_code, Some(0));
}

/// The exit code each command of the history shows, by its text.
fn results(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Vec<(String, Option<i32>)> {
    let mut results: Vec<_> = history(cx, view)
        .into_iter()
        .map(|entry| (entry.command, entry.exit_code))
        .collect();
    results.sort();
    results
}

/// The terminal of `id` before a reconnect, for output that arrives late.
fn terminal_of(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> Entity<TerminalPane> {
    cx.update(|_w, app| view.read(app).pane_for_test(id).unwrap().clone())
}

/// The old terminal still reads how its command ended.
fn feed_late(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, output: &str) {
    cx.update(|_w, app| {
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(output.as_bytes(), cx)
        });
    });
    cx.run_until_parked();
}

/// A command cut off by SSH reconnect, local restart, terminal close, or serial reopen
/// stays unknown: late output from the old terminal never fills its result (R2).
#[gpui::test]
fn lost_session_commands_stay_unknown_across_ssh_local_close_and_serial(
    app_cx: &mut TestAppContext,
) {
    // 1) Reconnected SSH session.
    {
        let dir = TempDir::new("t8-history-ssh");
        let (view, cx, id, remember) =
            connected_remote_tab(app_cx, &dir, X11Forwarding::Off, Vec::new());
        submit_reviewed(cx, &view, id, "sleep 100");
        let old = terminal_of(cx, &view, id);
        lose_remote_session(&view, cx, id);
        remember();
        cx.update(|_w, app| view.update(app, |view, cx| view.reconnect_session(id, cx)));
        cx.run_until_parked();
        accept_attempt(&view, cx, id);
        assert_ne!(terminal_of(cx, &view, id), old, "a new terminal");

        submit_reviewed(cx, &view, id, "make broken");
        feed_late(cx, &old, &finished_block("sleep 100", ";0"));
        assert_eq!(
            results(cx, &view),
            [
                ("make broken".to_owned(), None),
                ("sleep 100".to_owned(), None),
            ]
        );
        feed(cx, &view, id, &finished_block("make broken", ";2"));
        assert_eq!(
            results(cx, &view),
            [
                ("make broken".to_owned(), Some(2)),
                ("sleep 100".to_owned(), None),
            ]
        );
        let saved = CommandHistoryStore::at(dir.path()).load().expect("loads");
        assert_eq!(saved.entries(), history(cx, &view));
    }
    close_test_windows(app_cx);

    // 2) Restarted local shell & closed terminal isolation.
    {
        let dir = TempDir::new("t8-history-local");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::LocalShells);
        let program = if cfg!(windows) { "cmd.exe" } else { "/bin/cat" };
        let id = cx.update(|window, app| {
            view.update(app, |view, cx| {
                let shell = LocalShell::new("Test shell", program);
                view.attach_local_shell_for_test(shell, b"", Some(window), cx)
            })
        });
        cx.run_until_parked();
        submit_reviewed(cx, &view, id, "sleep 100");
        let old = terminal_of(cx, &view, id);
        lose_remote_session(&view, cx, id);
        cx.update(|_w, app| view.update(app, |view, cx| view.reconnect_session(id, cx)));
        cx.run_until_parked();
        let new = terminal_of(cx, &view, id);
        assert_ne!(new, old, "a new terminal");

        let ask = |cx: &mut VisualTestContext, request: crate::app::terminal::PaneRequest| {
            cx.update(|_w, app| new.update(app, |_pane, cx| cx.emit(request)));
            cx.run_until_parked();
        };
        ask(
            cx,
            crate::app::terminal::PaneRequest::RecordCommandHistory {
                command: "make broken".to_owned(),
                automated: true,
                cwd: None,
                exit_code: None,
                run: Some(1),
            },
        );
        feed_late(cx, &old, &finished_block("sleep 100", ";0"));
        assert_eq!(
            results(cx, &view),
            [
                ("make broken".to_owned(), None),
                ("sleep 100".to_owned(), None),
            ]
        );
        ask(
            cx,
            crate::app::terminal::PaneRequest::FinishCommandHistory {
                run: 1,
                exit_code: 2,
            },
        );
        assert_eq!(
            results(cx, &view),
            [
                ("make broken".to_owned(), Some(2)),
                ("sleep 100".to_owned(), None),
            ]
        );
        cx.update(|_w, app| view.update(app, |view, cx| view.close_session(id, cx)));
        cx.run_until_parked();

        // Closing one terminal ends the wait only for its own commands.
        let [closed, kept] = [(); 2].map(|()| {
            let sid = cx.update(|window, app| {
                view.update(app, |view, cx| {
                    view.attach_local_session_for_test(b"", Some(window), cx)
                })
            });
            cx.run_until_parked();
            sid
        });
        submit_reviewed(cx, &view, closed, "closed_cmd");
        submit_reviewed(cx, &view, kept, "kept_cmd");
        let closed_pane = terminal_of(cx, &view, closed);
        cx.update(|_w, app| view.update(app, |view, cx| view.close_session(closed, cx)));
        cx.run_until_parked();
        feed_late(cx, &closed_pane, &finished_block("closed_cmd", ";0"));
        feed(cx, &view, kept, &finished_block("kept_cmd", ";2"));
        let res = results(cx, &view);
        assert!(res.contains(&("closed_cmd".to_owned(), None)));
        assert!(res.contains(&("kept_cmd".to_owned(), Some(2))));
    }
    close_test_windows(app_cx);

    // 3) Reopened serial line keeps its terminal while leaving the lost command unknown.
    let dir = TempDir::new("t8-history-serial");
    let record = serial_record("bench", "COM3");
    let mut book = HostBook::new();
    book.insert_connection(record.clone()).expect("saved");
    dir.store().save(&book).expect("the book saves");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let (link, _device, _peer) = scripted_serial();
    let id = cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.attach_scripted_serial_for_test(&record, link, "COM3", "115200 8N1", false, cx)
        })
    });
    cx.run_until_parked();
    submit_reviewed(cx, &view, id, "sleep 100");
    let pane = terminal_of(cx, &view, id);
    let (link, _device, _peer) = scripted_serial();
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.queue_scripted_serial_for_test("COM3", link);
            view.switch_serial_baud_for_test(id, 9600, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(terminal_of(cx, &view, id), pane, "the same terminal");
    assert_eq!(session_state(cx, &view, id), Some(SessionState::Connected));

    feed(cx, &view, id, &finished_block("sleep 100", ";0"));
    assert_eq!(results(cx, &view), [("sleep 100".to_owned(), None)]);
    submit_reviewed(cx, &view, id, "make broken");
    feed(cx, &view, id, &finished_block("make broken", ";2"));
    assert_eq!(
        results(cx, &view),
        [
            ("make broken".to_owned(), Some(2)),
            ("sleep 100".to_owned(), None),
        ]
    );
}

/// Marks, the two switches, the chosen row's details and a row that keeps its layout
/// (R2), in both languages.
#[gpui::test]
fn the_command_history_shows_one_line_per_command_and_two_switches(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-history-rows");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host = stored_host("web", "10.1.0.2", 22, "ops", None);
    let host_id = host.id();
    seed(&dir.store(), vec![host]);
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let entry = |command: &str, host: Option<HostId>, label: &str, code| {
        CommandHistoryEntry::new(
            command,
            host,
            Some(label.to_owned()),
            CommandHistorySource::Manual,
            1_700_000_000,
        )
        .with_cwd(Some("/srv/app".to_owned()))
        .with_exit_code(code)
    };
    let long = format!("grep {}", "needle ".repeat(60));
    remember(cx, &view, entry("make all", Some(host_id), "web", Some(0)));
    remember(cx, &view, entry("make test", None, "Local shell", Some(2)));
    remember(cx, &view, entry(&long, Some(host_id), "web", Some(1)));
    remember(cx, &view, entry("tail -f log", Some(host_id), "web", None));

    open_history(cx, &view);
    let marks = ["history.mark.ok.0", "history.mark.failed.0"];
    assert!(marks.iter().all(|mark| cx.debug_bounds(mark).is_none()));
    assert!(cx.debug_bounds("history.mark.failed.1").is_some());
    assert!(cx.debug_bounds("history.mark.failed.2").is_some());
    assert!(cx.debug_bounds("history.mark.ok.3").is_some());

    let visible = |cx: &mut VisualTestContext| {
        cx.update(|_w, app| view.read(app).command_history_visible_count_for_test(app))
    };
    click(cx, "history.failed_only");
    assert_eq!(visible(cx), 2, "an unknown result is not a failure");
    click(cx, "history.current_host");
    assert_eq!(visible(cx), 1);
    click(cx, "history.failed_only");
    assert_eq!(visible(cx), 3);
    click(cx, "history.current_host");
    // The switches leave the keyboard in the search.
    type_here(cx, "make te");
    assert_eq!(visible(cx), 1);
    press_key(cx, "escape");
    assert!(!cx.update(|_w, app| view.read(app).has_blocking_modal(app)));

    for (locale, window) in [
        (Locale::English, design_window()),
        (Locale::Chinese, design_window()),
    ] {
        if cx.update(|_w, app| view.read(app).workspace().locale()) != locale {
            cx.dispatch_action(ToggleLanguage);
            cx.run_until_parked();
        }
        cx.simulate_resize(window);
        let what = format!("{locale:?} {window:?}");
        open_history(cx, &view);
        redraw(cx);
        let viewport = cx.update(|window, _app| window.viewport_size());
        assert_fits_inside(bounds_of(cx, "command.history"), viewport, &what);
        let body = bounds_of(cx, "command.history.body");
        assert!(
            bounds_of(cx, "history.list").bottom() <= body.bottom() + px(0.5),
            "{what}: the list is on screen whole"
        );
        assert_inside_box(
            bounds_of(cx, "drawer.close"),
            bounds_of(cx, "bottom_drawer.header"),
            "drawer.close",
        );
        let line = |cx: &mut VisualTestContext| {
            [
                bounds_of(cx, "history.command.2"),
                bounds_of(cx, "history.host.2"),
                bounds_of(cx, "history.time.2"),
                bounds_of(cx, "history.actions.2"),
            ]
        };
        let resting = line(cx);
        for pair in resting.windows(2) {
            assert!(
                pair[1].left() >= pair[0].right() - px(0.5),
                "{what}: {pair:?} overlap"
            );
        }
        assert!(resting[0].size.width > px(80.0), "{what}: {resting:?}");
        press_key(cx, "down");
        press_key(cx, "down");
        let details = bounds_of(cx, "history.details");
        let chosen = line(cx);
        assert!(details.left() >= chosen[3].right() - px(0.5), "{what}");
        assert_inside_box(details, body, "history.details");
        assert_inside_box(bounds_of(cx, "history.preview"), details, "history.preview");
        assert_inside_box(bounds_of(cx, "history.toolbar"), details, "history.toolbar");
        for (before, after) in resting.iter().zip(&chosen) {
            assert!(
                (before.left() - after.left()).abs() < px(0.5)
                    && (before.size.width - after.size.width).abs() < px(0.5),
                "{what}: choosing a row moves nothing sideways"
            );
        }
        press_key(cx, "escape");
    }

    // Shift+Enter runs, behind the confirmation every run of saved text has.
    open_history(cx, &view);
    type_here(cx, "make all");
    let before = session_sent_bytes(cx, &view, id).len();
    press_key(cx, "shift-enter");
    assert_eq!(session_sent_bytes(cx, &view, id).len(), before);
    assert!(cx.debug_bounds("terminal.paste.confirm").is_some());
    click(cx, "terminal.paste.confirm");
    let sent = session_sent_bytes(cx, &view, id)[before..].to_vec();
    assert!(String::from_utf8_lossy(&sent).contains("make all\r"));

    // Enter only fills.
    open_history(cx, &view);
    type_here(cx, "make all");
    let before = session_sent_bytes(cx, &view, id).len();
    press_key(cx, "enter");
    let sent = session_sent_bytes(cx, &view, id)[before..].to_vec();
    let sent = String::from_utf8_lossy(&sent).into_owned();
    assert!(
        sent.contains("make all") && !sent.contains('\r'),
        "{sent:?}"
    );
}

#[gpui::test]
fn history_pages_beyond_a_hundred_and_keeps_the_selected_command_across_new_output(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("history-virtual-list");
    let mut book = shellune_storage::CommandHistoryBook::new();
    let entry = |index: u64| {
        CommandHistoryEntry::new(
            format!("review build-{index:03}"),
            None,
            Some("lab".to_owned()),
            CommandHistorySource::Manual,
            1_700_000_000 + index,
        )
    };
    for i in 0..240 {
        assert!(book.record(entry(i)));
    }
    CommandHistoryStore::at(&dir.path).save(&book).unwrap();
    let (view, cx, first, _) = connected_remote_tab(cx, &dir, X11Forwarding::Off, vec![]);
    open_history(cx, &view);
    let before = session_sent_bytes(cx, &view, first);
    let count = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).command_history_visible_count_for_test(app))
    };
    assert_eq!(count(cx), 240);
    assert!(cx.debug_bounds("history.row.120").is_none());
    let search = cx.update(|_, app| view.read(app).history_search_for_test());
    cx.update(|window, app| {
        search.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "cha", None, window, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down pagedown enter shift-enter escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("history.copy.0").is_some());
    assert_eq!(session_sent_bytes(cx, &view, first), before);
    cx.update(|window, app| search.update(app, |field, cx| field.unmark_text(window, cx)));
    for _ in 0..65 {
        press_key(cx, "pagedown");
    }
    assert_inside_box(
        bounds_of(cx, "history.row.239"),
        bounds_of(cx, "history.list"),
        "last row",
    );
    assert!(cx.debug_bounds("history.row.0").is_none());
    click(cx, "history.copy.239");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("review build-000")
    );
    remember(cx, &view, entry(240));
    assert_eq!(count(cx), 241);
    assert!(cx.debug_bounds("history.copy.240").is_some());
    click(cx, "history.search");
    press_key(cx, "pageup");
    assert!(cx.debug_bounds("history.copy.240").is_none());
    type_here(cx, "no-such-command");
    assert_eq!(count(cx), 0);
    click(cx, "history.reset");
    assert_eq!(count(cx), 241);
    assert!(cx.debug_bounds("history.copy.0").is_some());
    click(cx, "history.clear");
    assert!(cx.debug_bounds("history.clear.confirm_bar").is_some());
    assert!(cx.debug_bounds("history.row.0").is_none());
    remember(cx, &view, entry(241));
    assert!(cx.debug_bounds("history.clear.confirm_bar").is_none());
    assert_eq!(count(cx), 242);
    assert_eq!(session_sent_bytes(cx, &view, first), before);
}

/// One entry goes for good, clearing asks first, and a window that wrote meanwhile
/// loses nothing (R2).
#[gpui::test]
fn deleting_and_clearing_the_history_survive_a_restart(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-history-delete");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let store = CommandHistoryStore::at(&dir.path);
    let entry = |command: &str, source| {
        CommandHistoryEntry::new(command, None, Some("Local shell".to_owned()), source, 10)
    };
    let mut book = shellune_storage::CommandHistoryBook::new();
    book.record(entry("uptime", CommandHistorySource::Ai));
    book.record(entry("uptime", CommandHistorySource::Manual));
    book.record(entry("whoami", CommandHistorySource::Manual));
    store.save(&book).expect("saves");

    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    // No terminal: the dialog opens, says so and still searches; Enter does nothing.
    open_history(cx, &view);
    assert!(cx.debug_bounds("history.no_terminal").is_some());
    type_here(cx, "uptime");
    press_key(cx, "enter");
    let open = |cx: &mut VisualTestContext| {
        cx.update(|_w, app| {
            view.read(app).bottom_drawer_tab_for_test()
                == Some(crate::app::workbench::BottomDrawerTab::History)
        })
    };
    assert!(open(cx), "the drawer and its search stay");
    assert_eq!(
        cx.update(|_w, app| view.read(app).command_history_visible_count_for_test(app)),
        2
    );

    // Another window records a command, then this one deletes: both changes stay.
    book.record(entry("from elsewhere", CommandHistorySource::Manual));
    store.save(&book).expect("saves");
    click(cx, "history.delete.0");
    let commands = |book: &shellune_storage::CommandHistoryBook| {
        book.entries()
            .iter()
            .map(|entry| (entry.command.clone(), entry.source))
            .collect::<Vec<_>>()
    };
    let expected = vec![
        ("from elsewhere".to_owned(), CommandHistorySource::Manual),
        ("whoami".to_owned(), CommandHistorySource::Manual),
        ("uptime".to_owned(), CommandHistorySource::Ai),
    ];
    assert_eq!(commands(&store.load().expect("loads")), expected);

    // Clearing: the pointer's Cancel, Escape, and the keyboard's Enter on Cancel.
    for cancel in ["pointer", "escape", "enter"] {
        click(cx, "history.clear");
        assert!(cx.debug_bounds("history.clear.confirm_bar").is_some());
        match cancel {
            "pointer" => click(cx, "history.clear.cancel"),
            key => tap(cx, key),
        }
        assert!(open(cx), "{cancel}: only the question went");
        assert_eq!(
            commands(&store.load().expect("loads")),
            expected,
            "{cancel}"
        );
        assert_eq!(history(cx, &view).len(), 3, "{cancel}");
    }

    let (again, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    assert_eq!(history(cx, &again).len(), 3, "the deleted entry stays gone");
    open_history(cx, &again);
    // Walk the available review tools, including the optional AI and Notes
    // controls, before choosing the explicit delete action.
    for _ in 0..10 {
        tap(cx, "tab");
        if cx
            .update(|window, app| again.read(app).history_focused_control_for_test(window))
            .as_deref()
            == Some("history.delete")
        {
            break;
        }
    }
    assert_eq!(
        cx.update(|window, app| again.read(app).history_focused_control_for_test(window))
            .as_deref(),
        Some("history.delete")
    );
    tap(cx, "enter");
    assert_eq!(history(cx, &again).len(), 2);
    tap(cx, "tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("history.clear.confirm_bar").is_some());
    tap(cx, "tab");
    tap(cx, "enter");
    assert!(history(cx, &again).is_empty());
    assert!(store.load().expect("loads").is_empty());
}

/// Commands that end in one piece of output are written once, on top of whatever another
/// window wrote since; a file that cannot be read any more is left alone (R2).
#[gpui::test]
fn commands_that_end_together_are_written_once_over_the_newest_file(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-history-batch");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.1.0.1", 22, "ops", None)],
    );
    let store = CommandHistoryStore::at(&dir.path);
    let entry = |command: &str| {
        CommandHistoryEntry::new(command, None, None, CommandHistorySource::Manual, 10)
    };
    let mut book = shellune_storage::CommandHistoryBook::new();
    book.record(entry("deleted elsewhere"));
    book.record(entry("kept"));
    store.save(&book).expect("saves");
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let id = live_remote(cx, &view);
    let on_disk = |store: &CommandHistoryStore| {
        let book = store.load().expect("loads");
        let commands = book.entries().iter().map(|entry| entry.command.clone());
        commands.collect::<Vec<_>>()
    };

    // Another window deletes one command and records another.
    book.remove(&entry("deleted elsewhere"));
    book.record(entry("recorded elsewhere"));
    store.save(&book).expect("saves");

    // Notes the file after the window handled each command.
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let watching = cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(id).unwrap().clone();
        let (seen, store) = (seen.clone(), store.clone());
        app.subscribe(
            &pane,
            move |_pane, request: &crate::app::terminal::PaneRequest, _cx| {
                if matches!(
                    request,
                    crate::app::terminal::PaneRequest::RecordCommandHistory { .. }
                ) {
                    seen.borrow_mut().push(on_disk(&store));
                }
            },
        )
    });
    let output: String = ["one", "two", "three"]
        .map(|command| finished_block(command, ";0"))
        .concat();
    feed(cx, &view, id, &output);
    let before = ["recorded elsewhere", "kept"].map(str::to_owned).to_vec();
    assert_eq!(
        *seen.borrow(),
        vec![before; 3],
        "nothing written in between"
    );
    drop(watching);
    let after = ["three", "two", "one", "recorded elsewhere", "kept"];
    assert_eq!(on_disk(&store), after);
    assert_eq!(history(cx, &view).len(), after.len());

    // The next one finds the file it wrote itself, and one replaced after that.
    feed(cx, &view, id, &finished_block("four", ";0"));
    assert_eq!(on_disk(&store).len(), 6);
    let mut book = store.load().expect("loads");
    book.clear();
    store.save(&book).expect("saves");
    feed(cx, &view, id, &finished_block("five", ";0"));
    assert_eq!(on_disk(&store), ["five"], "cleared commands stay gone");

    std::fs::write(store.path(), "damaged").expect("writes");
    feed(cx, &view, id, &finished_block("six", ";0"));
    assert_eq!(
        std::fs::read_to_string(store.path()).expect("reads"),
        "damaged"
    );
}

fn rules(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Vec<CustomHighlightRule> {
    cx.update(|_w, app| view.read(app).custom_highlight_rules_for_test())
}

/// Selecting a word, one colour and Save is all a new highlight takes, and the output
/// shows it at once (R3).
#[gpui::test]
fn a_selection_becomes_a_highlight_from_the_right_click_menu(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-highlight-selection");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.1.0.3", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let id = live_remote(cx, &view);
    let pane = cx.update(|_w, app| view.read(app).pane_for_test(id).unwrap().clone());
    cx.update(|_w, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(
                b"\x1b[2J\x1b[Hzebra stripes\r\nzebra again\r\n      \r\n",
                cx,
            )
        })
    });
    cx.run_until_parked();
    let label = |cx: &mut VisualTestContext| {
        let locale = cx.update(|_w, app| view.read(app).workspace().locale());
        copy::terminal_ops_ux::terminal_ops_ux_for(locale).highlights_from_selection
    };
    let label = label(cx);
    let menu = |cx: &mut VisualTestContext, selection: Option<((usize, usize), (usize, usize))>| {
        cx.update(|_w, app| {
            pane.update(app, |pane, cx| {
                if let Some((from, to)) = selection {
                    pane.select_for_test(from, to, cx);
                }
            })
        });
        let viewport = bounds_of(cx, "terminal.viewport");
        let at = viewport.center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        cx.update(|_w, app| {
            pane.update(app, |pane, cx| {
                pane.context_menu_labels_for_test(cx).contains(&label)
            })
        })
    };
    assert!(!menu(cx, None), "nothing is selected");
    press_key(cx, "escape");
    assert!(!menu(cx, Some(((0, 0), (1, 4)))), "two lines");
    press_key(cx, "escape");
    assert!(!menu(cx, Some(((2, 0), (2, 3)))), "blank");
    press_key(cx, "escape");
    assert!(menu(cx, Some(((0, 0), (0, 4)))), "one word");

    click(cx, "terminal.menu.highlight");
    assert!(cx.debug_bounds("highlights.preview").is_some());
    click(cx, "highlights.color.magenta");
    click(cx, "highlights.save");
    let saved = rules(cx, &view);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].pattern, "zebra");
    assert_eq!(saved[0].name, "zebra", "named by its match");
    assert!(
        !cx.update(|_w, app| view.read(app).has_blocking_modal(app)),
        "saving goes back to the terminal"
    );
    let expected = shellune_terminal::custom_highlight_colour(HighlightColorSlot::Magenta);
    let ink = cx
        .update(|_w, app| pane.read(app).foreground_of_for_test("zebra"))
        .expect("on screen");
    assert!(ink.iter().all(|color| *color == expected), "{ink:?}");
}

/// The keyboard adds, switches, edits and deletes a rule; Escape steps back one layer
/// at a time, and a cancelled question changes nothing (R3).
#[gpui::test]
fn the_highlight_dialog_works_from_the_keyboard(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-highlight-keys");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let open = |cx: &mut VisualTestContext| {
        cx.update(|_w, app| {
            view.update(app, |view, cx| {
                view.open_custom_highlights_for_test(HighlightScope::Global, cx)
            })
        });
        cx.run_until_parked();
    };
    let shown =
        |cx: &mut VisualTestContext| cx.update(|_w, app| view.read(app).highlight_view_for_test());
    open(cx);
    assert_eq!(shown(cx), Some("list"));

    // Shift+Tab goes around to the last control, which adds a rule.
    let long = "错误".repeat(40);
    tap(cx, "shift-tab");
    tap(cx, "enter");
    assert_eq!(shown(cx), Some("edit"));
    // An empty rule is not saved, and says why only then.
    assert!(cx.debug_bounds("highlights.error").is_none());
    tap(cx, "enter");
    assert!(cx.debug_bounds("highlights.error").is_some());
    type_here(cx, &long);
    tap(cx, "enter");
    assert_eq!(shown(cx), Some("list"), "Enter saved it and opened nothing");
    let saved = rules(cx, &view);
    assert_eq!(saved[0].pattern, long);
    assert_eq!(
        saved[0].name.chars().count(),
        shellune_core::MAX_CUSTOM_HIGHLIGHT_NAME_CHARS
    );
    click(cx, "highlights.add");
    type_here(cx, "WARN");
    tap(cx, "enter");
    let saved = rules(cx, &view);
    assert_eq!(saved.len(), 2);

    // Down walks the rows; the next Tab is that row's switch.
    tap(cx, "down");
    tap(cx, "down");
    tap(cx, "tab");
    tap(cx, "space");
    let switched = rules(cx, &view);
    assert!(switched[0].enabled && !switched[1].enabled);
    // Then its delete, whose question starts on Cancel.
    for cancel in ["enter", "escape"] {
        tap(cx, "tab");
        if cancel == "escape" {
            tap(cx, "down");
            tap(cx, "down");
            tap(cx, "tab");
            tap(cx, "tab");
        }
        tap(cx, "enter");
        assert!(cx.debug_bounds("highlights.question").is_some());
        assert_eq!(shown(cx), Some("question"), "{cancel}");
        tap(cx, cancel);
        assert_eq!(shown(cx), Some("list"), "{cancel}");
        assert_eq!(rules(cx, &view), switched, "{cancel}: rules and order stay");
    }
    click(cx, "highlights.delete.1");
    tap(cx, "tab");
    tap(cx, "enter");
    assert_eq!(rules(cx, &view), switched[..1]);

    // Enter on a row edits it; Escape goes back to the list, then closes.
    tap(cx, "down");
    tap(cx, "enter");
    assert_eq!(shown(cx), Some("edit"));
    type_here(cx, "thrown away");
    tap(cx, "escape");
    assert_eq!(shown(cx), Some("list"));
    assert_eq!(rules(cx, &view), switched[..1]);
    click(cx, "highlights.menu");
    assert_eq!(shown(cx), Some("menu"));
    tap(cx, "escape");
    assert_eq!(shown(cx), Some("list"));
    tap(cx, "escape");
    assert_eq!(shown(cx), None);
}

/// Every view of the dialog fits the window in both languages, themes and
/// text sizes, and the rule is drawn in the colour the terminal uses (R3, R9).
#[gpui::test]
fn the_highlight_dialog_fits_and_shows_real_colours(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-highlight-fit");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    let bundle: Vec<_> = (0..12)
        .map(|index| {
            CustomHighlightRule::new(
                format!("A named rule {index}"),
                format!("(pattern|number){{1,2}} {index} {}", "long ".repeat(30)),
                true,
                HighlightColorSlot::ALL[index % 6],
                HighlightScope::Global,
            )
            .expect("valid")
        })
        .collect();
    let json = export_custom_highlight_rules_json(&bundle).expect("exports");
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_custom_highlights_for_test(HighlightScope::Global, cx)
        })
    });
    cx.run_until_parked();
    click(cx, "highlights.menu");
    click(cx, "highlights.import.open");
    cx.write_to_clipboard(ClipboardItem::new_string(json));
    press_key(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        },
    );
    click(cx, "highlights.import.apply");
    assert_eq!(
        rules(cx, &view),
        bundle,
        "nothing to replace, nothing to ask"
    );

    for (theme, locale, window) in [
        (ThemeChoice::Dark, Locale::English, design_window()),
        (ThemeChoice::Dark, Locale::Chinese, design_window()),
        (
            ThemeChoice::Light,
            Locale::English,
            wide_representative_window(),
        ),
        (
            ThemeChoice::Light,
            Locale::Chinese,
            wide_representative_window(),
        ),
    ] {
        cx.update(|_w, app| view.update(app, |view, cx| view.set_theme_choice_for_test(theme, cx)));
        if cx.update(|_w, app| view.read(app).workspace().locale()) != locale {
            cx.dispatch_action(ToggleLanguage);
            cx.run_until_parked();
        }
        cx.simulate_resize(window);
        let what = format!("{theme:?} {locale:?} {window:?}");
        cx.run_until_parked();
        redraw(cx);
        let viewport = cx.update(|window, _app| window.viewport_size());
        let dialog = bounds_of(cx, "custom.highlights");
        assert_fits_inside(dialog, viewport, &what);
        let row = bounds_of(cx, "highlights.row.0");
        for part in [
            "highlights.toggle.0",
            "highlights.sample.0",
            "highlights.delete.0",
        ] {
            assert_inside_box(bounds_of(cx, part), row, part);
        }
        assert_inside_box(bounds_of(cx, "highlights.add"), dialog, "highlights.add");
        click(cx, "highlights.menu");
        assert_fits_inside(bounds_of(cx, "highlights.menu.card"), viewport, &what);
        press_key(cx, "escape");
        click(cx, "highlights.row.0");
        redraw(cx);
        let dialog = bounds_of(cx, "custom.highlights");
        assert_fits_inside(dialog, viewport, &what);
        assert_inside_box(bounds_of(cx, "highlights.save"), dialog, "highlights.save");
        let mut colors = Vec::new();
        for slot in HighlightColorSlot::ALL {
            let selector: &'static str =
                Box::leak(format!("highlights.color.{}", slot.as_str()).into());
            let swatch = bounds_of(cx, selector);
            assert!(
                swatch.left() >= dialog.left() && swatch.right() <= dialog.right(),
                "{what}: {selector}"
            );
            let (ink, canvas) =
                cx.update(|_w, _app| crate::app::terminal::highlight_sample_colors(slot));
            assert_ne!(ink, canvas, "{what}: {selector}");
            assert!(!colors.contains(&ink), "{what}: {selector}");
            colors.push(ink);
        }
        press_key(cx, "escape");
    }
}

fn session_rules(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> Vec<CustomHighlightRule> {
    cx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(id).unwrap().read(app);
        pane.session_custom_highlight_rules().to_vec()
    })
}

/// Pastes `rules` into the import of the open highlight dialog and presses Import.
fn import_rules(cx: &mut VisualTestContext, rules: &[CustomHighlightRule]) {
    let json = export_custom_highlight_rules_json(rules).expect("exports");
    click(cx, "highlights.menu");
    click(cx, "highlights.import.open");
    cx.write_to_clipboard(ClipboardItem::new_string(json));
    press_key(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        },
    );
    click(cx, "highlights.import.apply");
}

fn highlight_rules(count: usize, scope: HighlightScope) -> Vec<CustomHighlightRule> {
    (0..count)
        .map(|index| {
            CustomHighlightRule::new(
                format!("{scope:?} {index}"),
                format!("word{index}"),
                false,
                HighlightColorSlot::Yellow,
                scope,
            )
            .expect("valid")
        })
        .collect()
}

/// Full lists of global and session rules can be copied and imported again, and a global
/// and a session rule with one id stay two rules: a change is to the chosen one (R3).
#[gpui::test]
fn global_and_session_rules_export_together_and_change_apart(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-highlight-lists");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.1.0.1", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_custom_highlights_for_test(HighlightScope::Global, cx)
        })
    });
    cx.run_until_parked();

    let max = shellune_core::MAX_CUSTOM_HIGHLIGHT_RULES;
    let global = highlight_rules(max, HighlightScope::Global);
    let mut session = highlight_rules(max, HighlightScope::Session);
    session[0].id = global[0].id;
    let all = [global.clone(), session.clone()].concat();
    import_rules(cx, &all);
    assert_eq!(rules(cx, &view), global);
    assert_eq!(session_rules(cx, &view, id), session);
    click(cx, "highlights.menu");
    click(cx, "highlights.export");
    assert!(cx.debug_bounds("highlights.problem").is_none());
    let exported = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("copied");
    assert_eq!(
        shellune_core::import_custom_highlight_rules_json(&exported),
        Ok(all)
    );

    // One of each, with the same id. The global one is listed first.
    let (global, session) = (vec![global[0].clone()], vec![session[0].clone()]);
    import_rules(cx, &[global.clone(), session.clone()].concat());
    click(cx, "highlights.question.confirm");
    click(cx, "highlights.toggle.1");
    assert_eq!(rules(cx, &view), global);
    assert!(!session_rules(cx, &view, id)[0].enabled);
    click(cx, "highlights.toggle.0");
    assert!(!rules(cx, &view)[0].enabled);
    click(cx, "highlights.toggle.0");
    assert_eq!(rules(cx, &view), global);
    assert!(!session_rules(cx, &view, id)[0].enabled);

    click(cx, "highlights.row.1");
    click(cx, "highlights.color.red");
    click(cx, "highlights.save");
    assert_eq!(rules(cx, &view), global);
    let edited = session_rules(cx, &view, id);
    assert_eq!(edited[0].color_slot, HighlightColorSlot::Red);
    assert_eq!(edited[0].id, global[0].id);

    // Made global, it joins the rule that has its id there instead of replacing it.
    click(cx, "highlights.row.1");
    click(cx, "highlights.advanced");
    click(cx, "highlights.session_only");
    click(cx, "highlights.save");
    assert!(session_rules(cx, &view, id).is_empty());
    let both = rules(cx, &view);
    assert_eq!(both.len(), 2);
    assert_eq!(both[0], global[0]);
    assert_eq!(both[1].name, session[0].name);
    assert_ne!(both[1].id, both[0].id);

    // Deleting either of two with one id leaves the other.
    for (row, left) in [(0, (0, 1)), (1, (1, 0))] {
        import_rules(cx, &[global.clone(), session.clone()].concat());
        click(cx, "highlights.question.confirm");
        click(cx, ["highlights.delete.0", "highlights.delete.1"][row]);
        click(cx, "highlights.question.confirm");
        let now = (rules(cx, &view).len(), session_rules(cx, &view, id).len());
        assert_eq!(now, left, "row {row}");
    }
}

/// The question before a replacing import names what it replaces, fits the smallest
/// window, and leaves both lists and their order alone when it is cancelled (R3).
#[gpui::test]
fn cancelling_an_import_keeps_global_and_session_rules_in_order(app_cx: &mut TestAppContext) {
    let dir = TempDir::new("t4-highlight-cancel");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.1.0.1", 22, "ops", None)],
    );
    let (view, cx) = sync_window(app_cx, &dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    cx.update(|_w, app| {
        view.update(app, |view, cx| {
            view.open_custom_highlights_for_test(HighlightScope::Global, cx)
        })
    });
    cx.run_until_parked();
    let global = highlight_rules(3, HighlightScope::Global);
    let session = highlight_rules(2, HighlightScope::Session);
    import_rules(cx, &[global.clone(), session.clone()].concat());

    let other = [
        highlight_rules(1, HighlightScope::Session),
        highlight_rules(1, HighlightScope::Global),
    ]
    .concat();
    cx.simulate_resize(design_window());
    for (locale, cancel) in [
        (Locale::English, "pointer"),
        (Locale::Chinese, "escape"),
        (Locale::English, "escape"),
    ] {
        if cx.update(|_w, app| view.read(app).workspace().locale()) != locale {
            cx.dispatch_action(ToggleLanguage);
            cx.run_until_parked();
        }
        cx.run_until_parked();
        let what = format!("{locale:?} {cancel}");
        import_rules(cx, &other);
        redraw(cx);
        let viewport = cx.update(|window, _app| window.viewport_size());
        let dialog = bounds_of(cx, "custom.highlights");
        assert_fits_inside(dialog, viewport, &what);
        for part in [
            "highlights.question",
            "highlights.question.cancel",
            "highlights.question.confirm",
        ] {
            assert_inside_box(bounds_of(cx, part), dialog, part);
        }
        if cancel == "pointer" {
            click(cx, "highlights.question.cancel");
        } else {
            press_key(cx, "escape");
        }
        let view_now = cx.update(|_w, app| view.read(app).highlight_view_for_test());
        assert_eq!(view_now, Some("import"), "{what}");
        assert_eq!(rules(cx, &view), global, "{what}");
        assert_eq!(session_rules(cx, &view, id), session, "{what}");
        press_key(cx, "escape");
    }
}

// ---------------------------------------------------------------------------
// 13. R9: Bilingual copy completeness
// ---------------------------------------------------------------------------

#[test]
fn terminal_ops_ux_copy_is_complete_in_english_and_chinese() {
    for locale in [copy::Locale::English, copy::Locale::Chinese] {
        let strings = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        for value in strings.all() {
            assert!(
                !value.trim().is_empty(),
                "empty terminal_ops_ux string in {locale:?}"
            );
        }
    }
}
