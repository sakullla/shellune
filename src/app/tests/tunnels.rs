//! Stopping and deleting tunnels.

use super::*;

#[gpui::test]
async fn stopping_or_deleting_a_tunnel_asks_first_and_the_answer_is_what_changes_it(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-confirm");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = hosts_view(cx, dir.store());
    // The forwards of a host are in its menu (ADR-3).
    right_click(cx, "hosts.row.0");
    click(cx, "host.menu.forwards");
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Forwards)
    );

    let host = cx.update(|_window, app| view.read(app).book().hosts()[0].id());
    let port = layout_port();
    let rule = ForwardRule::local(
        host,
        Endpoint::loopback(port).expect("listen"),
        Endpoint::new("db.internal", 5432).expect("target"),
    );
    let id = rule.id();
    let (mut observed, session) = cx.update(|_window, app| {
        let session = SessionId::new();
        let observed = view.update(app, |view, cx| {
            let observed =
                view.install_listening_forward_for_test(session, rule, "127.0.0.1", port);
            cx.notify();
            observed
        });
        (observed, session)
    });
    let _ = session;
    cx.run_until_parked();
    assert!(cx.debug_bounds("forwards.row.0").is_some());
    assert!(
        cx.debug_bounds("forwards.listening.0").is_some(),
        "the row says it is listening"
    );

    // R8: Active local forward offers 1-click Open in Browser (safe loopback URL)
    // and Copy ssh -L command.
    pick(cx, "forwards.more.0", "forwards.open_browser");
    assert_eq!(
        cx.update(|_window, app| view.read(app).last_opened_forward_url_for_test()),
        Some(format!("http://127.0.0.1:{port}")),
        "Open in Browser uses safe loopback http URL"
    );
    pick(cx, "forwards.more.0", "forwards.copy_ssh");
    let copied_ssh = cx
        .update(|_window, app| app.read_from_clipboard())
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied_ssh.starts_with("ssh -L ")
            && copied_ssh.contains(&format!("{port}:db.internal:5432")),
        "Copy ssh -L copies ready-to-use ssh -L command, got: {copied_ssh}"
    );

    // R8: Stop all retains confirmation while single-tunnel Stop acts directly, and Escape
    // dismisses the Stop-all confirmation banner cleanly.
    {
        pick(cx, "forwards.more", "forwards.host.stop_all");
        assert_eq!(
            cx.update(|_window, app| view.read(app).forward_stop_all_confirm_for_test()),
            Some(host),
            "Stop all asks for confirmation before stopping all active tunnels"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, app| view.read(app).forward_stop_all_confirm_for_test()),
            None,
            "Escape dismisses the Stop-all confirmation banner"
        );
        pick(cx, "forwards.more", "forwards.host.stop_all");
        click(cx, "forwards.stop_all.no");
        assert_eq!(
            cx.update(|_window, app| view.read(app).forward_stop_all_confirm_for_test()),
            None
        );
        assert!(
            cx.update(|_window, app| view.read(app).forward_listening_for_test(id)),
            "cancelling Stop all leaves the tunnel listening"
        );
    }

    // R8: the filter menu leaves out what no tunnel is in, and the filter in force is
    // named beside it and dropped by a press.
    click(cx, "forwards.filter");
    assert!(cx.debug_bounds("forwards.filter.failed").is_none());
    click(cx, "forwards.filter.active");
    click(cx, "forwards.filter.clear");
    assert!(cx.debug_bounds("forwards.filter.clear").is_none());

    // The row is one line; choosing it shows the rest, and Escape puts that away first.
    assert!(cx.debug_bounds("forwards.details").is_none());
    click(cx, "forwards.row.0");
    assert!(cx.debug_bounds("forwards.details.stats").is_some());
    tap(cx, "escape");
    assert!(cx.debug_bounds("forwards.details").is_none());
    assert!(cx.debug_bounds("forwards.row.0").is_some());

    // R8: Single-tunnel Stop acts directly in 1 click without repetitive confirmation.
    click(cx, "forwards.start.0");
    assert!(
        !cx.update(|_window, app| view.read(app).forward_listening_for_test(id)),
        "direct single-tunnel Stop stops the listener immediately"
    );
    assert_eq!(
        observed.commands(),
        vec![shellune_ssh::ForwardCommand::Stop { id }]
    );

    // Deleting is asked about too, and the rule stays listed until the answer.
    pick(cx, "forwards.more.0", "forwards.delete");
    assert_eq!(
        cx.update(|_window, app| view.read(app).forward_confirm_for_test()),
        Some((id, crate::app::forwarding::ForwardConfirm::Delete))
    );
    click(cx, "forwards.confirm.no");
    assert!(
        cx.update(|_window, app| view.read(app).forward_row_summary_for_test(0))
            .is_some(),
        "cancelling keeps the rule in the list"
    );

    pick(cx, "forwards.more.0", "forwards.delete");
    click(cx, "forwards.confirm.yes");
    assert!(
        cx.update(|_window, app| view.read(app).forward_row_summary_for_test(0))
            .is_none(),
        "the confirmed answer removes the rule from the list"
    );
    assert!(
        ForwardStore::at(dir.path())
            .load()
            .expect("rules")
            .rule(id)
            .is_none(),
        "and from the file"
    );
}

#[gpui::test]
async fn deleting_a_running_tunnel_while_a_file_is_unreadable_is_refused_and_keeps_it_running(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("guard-forward-delete");
    let web = stored_host("web", "10.0.0.5", 22, "deploy", None);
    seed(&dir.store(), vec![web.clone()]);
    let port = layout_port();
    let rule = ForwardRule::local(
        web.id(),
        Endpoint::loopback(port).expect("listen"),
        Endpoint::new("db.internal", 5432).expect("target"),
    );
    let id = rule.id();
    let mut rules = ForwardBook::new();
    rules.insert(rule.clone()).expect("rule");
    ForwardStore::at(dir.path()).save(&rules).expect("rules");
    // A newer Shellune wrote the group tree.
    std::fs::write(
        dir.path().join(shellune_storage::GROUP_FILE_NAME),
        r#"{"version":99,"groups":[],"something_new":true}"#,
    )
    .expect("the newer file is written");
    let before = guarded_files(&dir);

    let (view, cx) = hosts_view(cx, dir.store());
    assert!(refusal(&view, cx).is_some(), "saves are refused");
    let mut observed = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let observed =
                view.install_listening_forward_for_test(SessionId::new(), rule, "127.0.0.1", port);
            cx.notify();
            observed
        })
    });
    cx.run_until_parked();
    right_click(cx, "hosts.row.0");
    click(cx, "host.menu.forwards");
    assert!(cx.debug_bounds("forwards.listening.0").is_some());

    scroll_wholly_into_view(cx, "drawer.forwards", "forwards.more.0");
    pick(cx, "forwards.more.0", "forwards.delete");
    scroll_wholly_into_view(cx, "drawer.forwards", "forwards.confirm.yes");
    click(cx, "forwards.confirm.yes");
    let error = cx.update(|_window, app| view.read(app).forward_action_error_for_test());
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("groups")),
        "the delete says why it was refused: {error:?}"
    );
    assert!(
        cx.update(|_window, app| view.read(app).forward_listening_for_test(id)),
        "the tunnel is still listening"
    );
    assert!(
        observed.commands().is_empty(),
        "no stop reached the connection: {:?}",
        observed.commands()
    );
    assert!(
        cx.update(|_window, app| view.read(app).forward_row_summary_for_test(0))
            .is_some(),
        "the rule stays listed"
    );
    assert_eq!(
        guarded_files(&dir),
        before,
        "no data file was written while one could not be read"
    );
}

/// Deleting a running tunnel writes the rules without it first and stops the tunnel
/// only once that write is done: a write that fails on disk leaves the tunnel
/// listening, the rule listed, and says why; once the file can be written the same
/// delete removes the rule and stops the tunnel (R7).
#[gpui::test]
async fn deleting_a_running_tunnel_whose_rules_cannot_be_written_keeps_it_running(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-delete-write-fails");
    let web = stored_host("web", "10.0.0.5", 22, "deploy", None);
    seed(&dir.store(), vec![web.clone()]);
    let port = layout_port();
    let rule = ForwardRule::local(
        web.id(),
        Endpoint::loopback(port).expect("listen"),
        Endpoint::new("db.internal", 5432).expect("target"),
    );
    let id = rule.id();
    let mut rules = ForwardBook::new();
    rules.insert(rule.clone()).expect("rule");
    let store = ForwardStore::at(dir.path());
    store.save(&rules).expect("rules");

    let (view, cx) = hosts_view(cx, dir.store());
    assert!(refusal(&view, cx).is_none(), "every file was read");
    let mut observed = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let observed =
                view.install_listening_forward_for_test(SessionId::new(), rule, "127.0.0.1", port);
            cx.notify();
            observed
        })
    });
    cx.run_until_parked();
    right_click(cx, "hosts.row.0");
    click(cx, "host.menu.forwards");
    assert!(cx.debug_bounds("forwards.listening.0").is_some());

    // The rules file can no longer be replaced: a directory with something in it
    // stands where it was.
    std::fs::remove_file(store.path()).expect("the rules file is removed");
    std::fs::create_dir(store.path()).expect("a directory takes its place");
    std::fs::write(store.path().join("keep"), b"x").expect("the directory is not empty");

    pick(cx, "forwards.more.0", "forwards.delete");
    click(cx, "forwards.confirm.yes");
    let error = cx.update(|_window, app| view.read(app).forward_action_error_for_test());
    let expected = copy::ux_for(cx.update(|_window, app| view.read(app).workspace().locale()))
        .fwd_delete_unsaved
        .replace("{reason}", "");
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains(expected.trim())),
        "the delete says it was not saved and why: {error:?}"
    );
    assert!(
        cx.update(|_window, app| view.read(app).forward_listening_for_test(id)),
        "the tunnel is still listening"
    );
    assert!(
        observed.commands().is_empty(),
        "no stop reached the connection: {:?}",
        observed.commands()
    );
    assert!(
        cx.update(|_window, app| view.read(app).forward_row_summary_for_test(0))
            .is_some(),
        "the rule stays listed"
    );

    // Once the file can be written again, the delete goes through and then stops
    // the tunnel.
    std::fs::remove_dir_all(store.path()).expect("the directory is removed");
    // The notice that said why is put away first; it floats over the list.
    click(cx, "toast.close.0");
    scroll_wholly_into_view(cx, "drawer.forwards", "forwards.more.0");
    pick(cx, "forwards.more.0", "forwards.delete");
    scroll_wholly_into_view(cx, "drawer.forwards", "forwards.confirm.yes");
    click(cx, "forwards.confirm.yes");
    let commands = observed.commands();
    assert!(
        commands.iter().any(|command| matches!(
            command,
            shellune_ssh::ForwardCommand::Stop { id: stopped } if *stopped == id
        )),
        "the saved delete stopped the tunnel: {commands:?}"
    );
    assert!(
        store.load().expect("the rules read").rule(id).is_none(),
        "the rule is gone from the file"
    );
}
