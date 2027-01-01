//! Command history, saved commands and automatic tunnels.

use super::*;
use shellune_core::{Endpoint, ForwardBook, ForwardRule, SnippetBook, SnippetSendMode};
use shellune_storage::{
    CommandHistoryEntry, CommandHistorySource, CommandHistoryStore, SnippetStore,
};

fn session_sent_bytes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> Vec<u8> {
    let pane = cx.update(|_, app| view.read(app).pane_for_test(session).unwrap().clone());
    sent_bytes(&pane, cx)
}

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
    let mut observed = cx.update(|_w, app| {
        view.update(app, |view, cx| {
            let link =
                view.install_listening_forward_for_test(session, loopback_rule, "127.0.0.1", 18080);
            view.note_forward_stats_for_test(loopback_id, 3, 2048, 4096, cx);
            link
        })
    });
    cx.dispatch_action(crate::app::actions::GoToForwards);
    cx.run_until_parked();
    click(cx, "forwards.row.0");
    assert!(cx.debug_bounds("forwards.details.auto_start").is_some());
    assert!(cx.debug_bounds("forwards.details.stats").is_some());

    // Starting the exposed rule asks first, and only the confirmed answer listens.
    for (answer, started) in [
        ("forwards.exposure.cancel", false),
        ("forwards.exposure.confirm", true),
    ] {
        click(cx, "forwards.start.1");
        assert_inside_bounds(
            bounds_of(cx, "forwards.exposure"),
            bounds_of(cx, "drawer.forwards"),
            "exposure question",
        );
        assert!(observed.commands().is_empty(), "nothing listens yet");
        click(cx, answer);
        assert!(cx.debug_bounds("forwards.exposure").is_none());
        let sent = observed.commands().iter().any(|command| {
            matches!(command, shellune_ssh::ForwardCommand::Start(spec) if spec.id == exposed_id)
        });
        assert_eq!(sent, started, "{answer}");
    }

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

#[gpui::test]
async fn snippet_line_by_line_stops_immediately_on_session_switch_and_disconnect(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t8-snippet-switch-stop");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let host = stored_host("srv-a", "10.0.6.1", 22, "ops", None);
    let host_id = host.id();
    seed(&dir.store(), vec![host]);
    let mut sbook = SnippetBook::new();
    let sid = sbook
        .create("Three Steps", "echo one\necho two\necho three")
        .expect("create snippet");
    sbook
        .set_send_options(sid, SnippetSendMode::LineByLine, Some(300))
        .expect("set line-by-line");
    sbook
        .set_shortcut(sid, Some("alt-k"))
        .expect("terminal shortcut");
    let long_body = (1..=12)
        .map(|line| format!("echo long line {line}"))
        .chain(std::iter::once(format!("echo {}", "x".repeat(180))))
        .collect::<Vec<_>>()
        .join("\n");
    let long_id = sbook
        .create("Long Preview", long_body.clone())
        .expect("create long preview snippet");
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

    // R2: the command composer asks the window for the current host's history,
    // shows only that host's commands, and hands its text to the snippet editor.
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.activate_in(session_a, window, cx);
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "echo srv-a",
                    Some(host_id),
                    Some("srv-a".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_101,
                ),
                cx,
            );
            view.record_command_history_for_test(
                CommandHistoryEntry::new(
                    "echo local",
                    None,
                    Some("Local shell".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_102,
                ),
                cx,
            );
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, app| {
        let pane = view.read(app).pane_for_test(session_a).unwrap().clone();
        pane.update(app, |pane, cx| pane.toggle_composer(window, cx));
    });
    vcx.run_until_parked();
    redraw(vcx);
    let pane = vcx.update(|_, app| view.read(app).pane_for_test(session_a).unwrap().clone());
    assert_eq!(
        vcx.update(|_, app| pane.read(app).composer_history_for_test().to_vec()),
        vec!["echo srv-a".to_owned()],
        "only the current host's history is offered"
    );
    vcx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_composer_text_for_test("echo from composer", cx);
        });
    });
    redraw(vcx);
    click(vcx, "terminal.composer.save_snippet");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("snippet.editor").is_some(),
        "the composer's text opens the snippet editor"
    );
    click(vcx, "snippet.editor.save");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("snippet.editor").is_none(),
        "the prefilled snippet saves"
    );

    the_delete_question_of_a_command_fits_a_small_window(vcx, &view);
    vcx.simulate_resize(tall_window());
    vcx.update(|_, app| {
        use crate::app::theme::{UiDensity, Zoom};
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::English);
            view.set_ui_density_for_test(UiDensity::Regular, cx);
            view.set_zoom_for_test(Zoom::Regular, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);

    // T4/R3: the list row carries the complete multi-line command as its hover preview,
    // shows the bound shortcut, and saving rejects built-in or snippet collisions.
    let tip = vcx
        .update(|_, app| view.read(app).snippet_row_tooltip_for_test(sid))
        .expect("the seeded snippet has a tooltip");
    assert!(
        tip.contains("echo one\necho two\necho three"),
        "hover preview shows the whole multi-line command: {tip:?}"
    );
    let long_tip = vcx
        .update(|_, app| view.read(app).snippet_row_tooltip_for_test(long_id))
        .expect("the long snippet has a tooltip");
    assert!(long_tip.contains("echo long line 12"), "{long_tip:?}");
    assert!(long_tip.contains(&"x".repeat(180)), "{long_tip:?}");
    assert!(vcx.debug_bounds("snippet.shortcut.0").is_some());
    let list_width = bounds_of(vcx, "snippets.list").size.width;
    vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
    vcx.run_until_parked();
    hover(vcx, "snippet.row.1");
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(700));
    vcx.run_until_parked();
    redraw(vcx);
    redraw(vcx);
    let preview = bounds_of(vcx, "snippet.preview.tooltip");
    assert!(
        preview.size.height > px(170.0),
        "the real hover preview keeps all 13 lines instead of clamping at 8: {preview:?}"
    );
    assert_eq!(
        bounds_of(vcx, "snippets.list").size.width,
        list_width,
        "the floating preview does not widen the list"
    );
    vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
    vcx.run_until_parked();
    redraw(vcx);
    redraw(vcx);
    assert!(
        vcx.debug_bounds("snippet.preview.tooltip").is_none(),
        "the preview disappears when the pointer leaves the row"
    );
    click(vcx, "snippet.row.2");
    click(vcx, "snippet.edit.2");
    assert!(vcx.debug_bounds("snippet.editor").is_some());
    type_into(vcx, "snippet.editor.shortcut", "Alt+Shift+F");
    click(vcx, "snippet.editor.save");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("snippet.editor").is_some()
            && vcx.debug_bounds("snippet.editor.limit").is_some(),
        "a built-in shortcut collision is refused with a message"
    );
    clear_field(vcx, "snippet.editor.shortcut", 11);
    type_into(vcx, "snippet.editor.shortcut", "Alt+K");
    click(vcx, "snippet.editor.save");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("snippet.editor").is_some(),
        "another snippet's shortcut is refused"
    );
    clear_field(vcx, "snippet.editor.shortcut", 5);
    type_into(vcx, "snippet.editor.shortcut", "Alt+J");
    click(vcx, "snippet.editor.save");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("snippet.editor").is_none(),
        "a free shortcut typed as Alt+J saves"
    );
    let stored = SnippetStore::at(&dir.path).load().expect("saved snippets");
    assert!(
        stored
            .snippets()
            .iter()
            .any(|snippet| snippet.body() == "echo from composer"
                && snippet.shortcut() == Some("alt-j")),
        "the shortcut is persisted in snippets.json"
    );

    // The shortcut runs only while the terminal is visible: terminal page sends,
    // settings and hosts pages ignore the key.
    click(vcx, "snippets.dialog.close");
    vcx.run_until_parked();
    // The composer from the R2 check above still had the keyboard; close it so the
    // terminal context owns the key again.
    vcx.update(|window, app| {
        let pane = view
            .read(app)
            .pane_for_test(session_a)
            .expect("pane")
            .clone();
        if pane.read(app).composer_open() {
            pane.update(app, |pane, cx| pane.toggle_composer(window, cx));
        }
    });
    vcx.run_until_parked();
    let before = session_sent_bytes(vcx, &view, session_a);
    press_key(vcx, "alt-j");
    if vcx.debug_bounds("terminal.paste").is_some() {
        click(vcx, "terminal.paste.confirm");
        vcx.run_until_parked();
    }
    let sent = String::from_utf8_lossy(&session_sent_bytes(vcx, &view, session_a)[before.len()..])
        .into_owned();
    assert!(
        sent.contains("echo from composer"),
        "shortcut ran: {sent:?}"
    );
    vcx.dispatch_action(crate::app::actions::GoToSettings);
    vcx.run_until_parked();
    let before = session_sent_bytes(vcx, &view, session_a);
    press_key(vcx, "alt-j");
    assert_eq!(
        session_sent_bytes(vcx, &view, session_a),
        before,
        "settings page must not trigger a terminal shortcut"
    );
    vcx.dispatch_action(crate::app::actions::GoToHosts);
    vcx.run_until_parked();
    let before = session_sent_bytes(vcx, &view, session_a);
    press_key(vcx, "alt-j");
    assert_eq!(
        session_sent_bytes(vcx, &view, session_a),
        before,
        "hosts page must not trigger a terminal shortcut"
    );

    // T4/R3: export writes JSON including the shortcut; import merges text and skips
    // commands already in the library.
    let export_path = dir.path.join("snippets-export.json");
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.export_snippets_to_path(
                &export_path,
                shellune_storage::SnippetExportFormat::Json,
                cx,
            )
            .expect("export snippets");
        });
    });
    let exported = std::fs::read_to_string(&export_path).expect("exported json");
    assert!(exported.contains("\"shortcut\": \"alt-k\""), "{exported}");
    let import_path = dir.path.join("snippets-import.txt");
    std::fs::write(&import_path, "echo from composer\nbrand new command\n").expect("import file");
    let report = vcx
        .update(|_, app| {
            view.update(app, |view, cx| {
                view.import_snippets_from_path(&import_path, cx)
            })
        })
        .expect("import snippets");
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped, 1);
    let library = vcx.update(|_, app| view.read(app).snippets().snippets().to_vec());
    assert!(
        library
            .iter()
            .any(|snippet| snippet.body() == "brand new command")
    );

    // T4/R3: an imported shortcut that clashes with a built-in action is refused
    // instead of entering the library and shadowing that action.
    let conflict_path = dir.path.join("snippets-conflict.json");
    let mut conflict_book = SnippetBook::new();
    let conflict_id = conflict_book
        .create("conflict", "echo conflict")
        .expect("conflict snippet");
    conflict_book
        .set_shortcut(conflict_id, Some("alt-shift-f"))
        .expect("built-in combination");
    shellune_storage::export_snippets_to_path(
        &conflict_book,
        &conflict_path,
        shellune_storage::SnippetExportFormat::Json,
    )
    .expect("write conflict export");
    let report = vcx
        .update(|_, app| {
            view.update(app, |view, cx| {
                view.import_snippets_from_path(&conflict_path, cx)
            })
        })
        .expect("import reports refused records");
    assert_eq!(report.imported, 0);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    let library = vcx.update(|_, app| view.read(app).snippets().snippets().to_vec());
    assert!(
        !library.iter().any(|snippet| snippet.name() == "conflict"),
        "the conflicting shortcut record is not saved"
    );
}

/// The question before a saved command is deleted, with both of its answers, is in view as
/// soon as it is asked, in the smallest window and at the largest text.
fn the_delete_question_of_a_command_fits_a_small_window(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) {
    use crate::app::theme::{UiDensity, Zoom};

    vcx.simulate_resize(size(px(720.0), px(480.0)));
    for locale in [Locale::English, Locale::Chinese] {
        for (density, zoom) in [
            (UiDensity::Regular, Zoom::Regular),
            (UiDensity::Comfortable, Zoom::Comfortable),
        ] {
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_ui_density_for_test(density, cx);
                    view.set_zoom_for_test(zoom, cx);
                    view.open_snippets(false, cx);
                    view.capture_edit_command(true, cx).expect("a command");
                });
            });
            redraw(vcx);
            redraw(vcx);
            let tag = format!("{locale:?} {density:?} {zoom:?}");
            let detail = bounds_of(vcx, "snippet.detail");
            assert_inside_bounds(detail, bounds_of(vcx, "snippets.dialog"), &tag);
            let question = bounds_of(vcx, "snippet.delete.question");
            assert_inside_bounds(question, detail, &format!("{tag}: the question"));
            for answer in ["snippet.delete.no", "snippet.delete.yes"] {
                let bounds = bounds_of(vcx, answer);
                assert_inside_bounds(bounds, question, &format!("{tag}: {answer}"));
            }
            click(vcx, "snippet.delete.no");
            redraw(vcx);
            assert!(vcx.debug_bounds("snippet.delete.question").is_none());
        }
    }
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
    // Retry went with its notice, and the keyboard did not go to the shell. Pressing a
    // command only chooses it.
    assert!(
        cx.update(|window, app| view
            .read(app)
            .bottom_drawer_focus_for_test()
            .contains_focused(window, app)),
        "the page keeps the keyboard of a control that is gone"
    );
    let sent = session_sent_bytes(cx, &view, session);
    type_here(cx, "up");
    click(cx, "history.row.0");
    assert!(cx.debug_bounds("history.details").is_some());
    assert_eq!(
        session_sent_bytes(cx, &view, session),
        sent,
        "neither the keys nor the press reached the shell"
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
    let mut record = serial_record("bench", "COM3");
    if let shellune_core::ConnectionRecord::Serial(config) = &mut record {
        config.set_receive_lf_as_crlf(true);
    }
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
    assert!(
        cx.update(|_w, app| pane.read(app).serial_receive_lf_as_crlf()),
        "the saved serial record's received-LF setting reaches the pane"
    );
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
