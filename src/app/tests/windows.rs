//! The saved workspace and several windows.

use super::*;

fn layout_script(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let marker = dir.join("restore-ran.txt");
    let script = if cfg!(windows) {
        let script = dir.join("should-not-run.cmd");
        std::fs::write(
            &script,
            format!("@echo off\r\necho leaked>\"{}\"\r\n", marker.display()),
        )
        .expect("script");
        script
    } else {
        let script = dir.join("should-not-run.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho leaked > \"{}\"\n", marker.display()),
        )
        .expect("script");
        script
    };
    (script, marker)
}

#[gpui::test]
async fn restoring_a_workspace_stays_pending_and_a_bad_host_is_local(cx: &mut TestAppContext) {
    let dir = TempDir::new("layout-restore");
    let (script, marker) = layout_script(&dir.path());
    let secret = "hunter2-layout-restore";
    let port = layout_port();
    let mut saved = stored_host("web", "10.0.0.5", 22, "deploy", None);
    saved
        .set_proxy_command(Some(script.display().to_string()))
        .expect("no proxy is set");
    saved.set_startup_command(Some(secret));
    seed(&dir.store(), vec![saved.clone()]);
    let gone = shellune_core::HostId::new();
    let root = PaneNode::split(
        SplitAxis::LeftRight,
        5000,
        PaneNode::leaf(
            PaneTarget::local(Some(script.display().to_string())),
            TerminalMode::Classic,
        ),
        PaneNode::split(
            SplitAxis::TopBottom,
            4000,
            PaneNode::leaf(PaneTarget::remote(saved.id()), TerminalMode::Integrated),
            PaneNode::leaf(PaneTarget::remote(gone), TerminalMode::Classic),
        )
        .expect("inner"),
    )
    .expect("outer");
    let mut tab = WorkspaceTab::new("Work", root).expect("title");
    tab.set_active_pane(Some(shellune_core::PaneId::new()));
    let mut snapshot =
        WorkspaceSnapshot::new(vec![tab], PanelConfig::new(true, PanelSection::Files))
            .expect("snapshot");
    snapshot.set_active_tab(Some(shellune_core::TabId::new()));
    WorkspaceStore::at(dir.path())
        .save(&snapshot)
        .expect("snapshot saves");
    let mut rules = ForwardBook::new();
    rules
        .insert(ForwardRule::local(
            saved.id(),
            Endpoint::loopback(port).expect("listen"),
            Endpoint::new("db.internal", 5432).expect("target"),
        ))
        .expect("rule");
    ForwardStore::at(dir.path()).save(&rules).expect("rules");
    let before = std::fs::read(dir.path().join(WORKSPACE_FILE_NAME)).expect("file");
    assert!(
        !marker.exists(),
        "writing the snapshot must not run anything"
    );

    let workspace = Workspace::new();
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    assert_eq!(
        std::fs::read(dir.path().join(WORKSPACE_FILE_NAME)).expect("file"),
        before,
        "loading the layout must not rewrite it"
    );
    assert!(
        !marker.exists(),
        "restore must not run the shell or ProxyCommand"
    );
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("restore must not listen");
    assert_eq!(
        cx.update(|_window, app| view.read(app).forward_restore_state()),
        (1, false),
        "the saved rule is loaded and is not listening"
    );
    assert!(
        cx.update(|_window, app| view.read(app).open_sessions().is_empty()),
        "no terminal process was started"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        0,
        "no connection was started"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_pane_count_for_test()),
        3
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).missing_host_panes_for_test()),
        vec![gone],
        "only the missing host is marked"
    );
    assert!(
        cx.update(|_window, app| view.read(app).layout_notice_count_for_test()) >= 2,
        "stale tab and pane ids stay as notices"
    );
    assert!(cx.debug_bounds("pane.pending").is_some());
    assert!(cx.debug_bounds("pane.missing").is_some());
    let saved_text = String::from_utf8_lossy(&before);
    assert!(
        !saved_text.contains(secret),
        "the snapshot does not keep the startup command"
    );
    assert!(
        !saved_text.to_lowercase().contains("password")
            && !saved_text.to_lowercase().contains("passphrase")
    );

    assert!(
        cx.update(|_window, app| { view.update(app, |view, cx| view.close_pending_for_test(cx)) }),
        "one pending pane can be removed"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_pane_count_for_test()),
        2,
        "the other panes stay"
    );
    assert!(!marker.exists());
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("removing a pane must not listen");
    let rewritten = std::fs::read(dir.path().join(WORKSPACE_FILE_NAME)).expect("file");
    assert_ne!(rewritten, before, "removing one pane is saved");
    assert!(!String::from_utf8_lossy(&rewritten).contains(secret));
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.close_all_sessions(cx));
    });
    assert_eq!(
        std::fs::read(dir.path().join(WORKSPACE_FILE_NAME)).expect("file"),
        rewritten,
        "closing the window does not replace the saved layout"
    );

    // R7: tab/window preferences default without changing the existing restore format.
    cx.update(|_window, app| {
        let table = view.read(app).current_preferences_for_test();
        assert_eq!(table.tab_double_click(), "rename");
        assert_eq!(table.tab_hover_switch_ms(), None);
        assert_eq!(table.restore_windows(), "keep");
    });
}

#[gpui::test]
async fn t7_multi_window_live_tab_transfer_menu_and_vertical_tear_off_without_disconnect(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-live-tab-transfer");
    let secrets: Arc<dyn shellune_storage::SecretStore> =
        Arc::new(shellune_storage::MemorySecrets::new());

    let handle1 = cx.add_window(|_window, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            secrets.clone(),
        )
    });
    let mut vcx1 = gpui::VisualTestContext::from_window(handle1.into(), cx);
    vcx1.simulate_resize(design_window());
    vcx1.run_until_parked();
    let view1 = handle1.root(&mut vcx1).expect("view1");
    let win1_id = vcx1
        .update(|_window, app| view1.read(app).window_id_for_test())
        .expect("win1 id");

    // Open two live sessions in Window 1 with distinct terminal output.
    let s1 = vcx1.update(|window, app| {
        view1.update(app, |view, cx| {
            view.attach_local_session_for_test(b"alpha-live-output\r\n", Some(window), cx)
        })
    });
    let s2 = vcx1.update(|window, app| {
        view1.update(app, |view, cx| {
            view.attach_local_session_for_test(b"beta-live-output\r\n", Some(window), cx)
        })
    });
    vcx1.run_until_parked();

    let (tab1_id, pane1_entity_id, tab2_id, pane2_entity_id) = vcx1.update(|_window, app| {
        let v = view1.read(app);
        (
            v.workspace().tab_of_session(s1).expect("tab1"),
            v.pane_of(s1).expect("pane1").entity_id(),
            v.workspace().tab_of_session(s2).expect("tab2"),
            v.pane_of(s2).expect("pane2").entity_id(),
        )
    });

    // 1. Right-click Tab 0 -> tab menu shows "Move to new window" and clicking it moves
    //    the live session to Window 2 without disconnecting or recreating TerminalPane.
    let tab0_center = bounds_of(&mut vcx1, "session.tab.0").center();
    vcx1.simulate_mouse_down(
        tab0_center,
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx1.simulate_mouse_up(
        tab0_center,
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx1.run_until_parked();
    assert!(
        vcx1.debug_bounds("tab.menu.move_new_window").is_some(),
        "tab context menu must offer Move to new window"
    );
    click(&mut vcx1, "tab.menu.move_new_window");
    vcx1.run_until_parked();

    let siblings = vcx1.update(|_window, app| {
        crate::app::AppHub::sibling_windows(Some(win1_id), &dir.path(), app)
    });
    assert_eq!(siblings.len(), 1, "Move to new window opens Window 2");
    let (win2_id, win2_num, handle2) = siblings[0];
    let mut vcx2 = gpui::VisualTestContext::from_window(handle2.into(), cx);
    vcx2.simulate_resize(design_window());
    vcx2.run_until_parked();
    let view2 = handle2.root(&mut vcx2).expect("view2");

    // Verify Window 1 no longer owns s1, while Window 2 owns the EXACT same live TerminalPane entity!
    vcx1.update(|_window, app| {
        let v1 = view1.read(app);
        assert!(!v1.open_sessions().contains(&s1));
        assert!(v1.open_sessions().contains(&s2));
    });
    vcx2.update(|_window, app| {
        let v2 = view2.read(app);
        assert!(v2.open_sessions().contains(&s1));
        assert_eq!(v2.workspace().tab_of_session(s1), Some(tab1_id));
        let moved_pane = v2.pane_of(s1).expect("pane1 live in Window 2");
        assert_eq!(
            moved_pane.entity_id(),
            pane1_entity_id,
            "moving tab across windows must preserve the exact live TerminalPane entity without reconnecting"
        );
        assert_eq!(
            v2.workspace().session(s1).map(|s| s.state().clone()),
            Some(SessionState::Connected),
            "moved session remains Connected"
        );
        assert!(
            moved_pane
                .read(app)
                .tail_text(10, 4096)
                .text
                .contains("alpha-live-output"),
            "moved terminal preserves live screen buffer"
        );
    });

    // 2. Right-click Tab 0 (now s2) in Window 1 -> tab menu offers "Move to window #N" ->
    //    moves s2 live into Window 2 without disconnecting!
    let tab_s2_center = bounds_of(&mut vcx1, "session.tab.0").center();
    vcx1.simulate_mouse_down(
        tab_s2_center,
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx1.simulate_mouse_up(
        tab_s2_center,
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx1.run_until_parked();
    let move_selector: &'static str =
        Box::leak(format!("tab.menu.move_window.{win2_num}").into_boxed_str());
    assert!(
        vcx1.debug_bounds(move_selector).is_some(),
        "tab context menu must list sibling window #{win2_num}"
    );
    click(&mut vcx1, move_selector);
    vcx1.run_until_parked();
    vcx2.run_until_parked();

    vcx2.update(|_window, app| {
        let v2 = view2.read(app);
        assert!(v2.open_sessions().contains(&s1));
        assert!(v2.open_sessions().contains(&s2));
        assert_eq!(
            v2.pane_of(s2).expect("pane2").entity_id(),
            pane2_entity_id,
            "Move to window #N preserves live pane entity without disconnect"
        );
        assert_eq!(v2.workspace().tab_of_session(s2), Some(tab2_id));
    });

    // 3. Activate Tab 0 and perform a vertical tear-off drag (>40px downward off tab strip)
    //    in Window 2 to detach Tab 0 into Window 3 (inactive tab drags over edges trigger R4 drag-to-split).
    click(&mut vcx2, "session.tab.0");
    vcx2.run_until_parked();
    let drag_start = bounds_of(&mut vcx2, "session.tab.0").center();
    let drag_end = gpui::point(drag_start.x, drag_start.y + gpui::px(72.0));
    vcx2.simulate_mouse_down(drag_start, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx2.run_until_parked();
    vcx2.simulate_mouse_move(
        drag_end,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    vcx2.run_until_parked();
    vcx2.simulate_mouse_up(drag_end, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx2.run_until_parked();

    let total_windows =
        vcx2.update(|_window, app| crate::app::AppHub::window_count_for_root(&dir.path(), app));
    assert_eq!(
        total_windows, 3,
        "vertical tear-off drag (>40px) detaches tab into a third window"
    );
    let win3_handle = vcx2.update(|_window, app| {
        crate::app::AppHub::windows_for_root(&dir.path(), app)
            .into_iter()
            .find(|(id, _, _)| *id != win1_id && *id != win2_id)
            .map(|(_, h, _)| h)
            .expect("Window 3 handle")
    });
    let mut vcx3 = gpui::VisualTestContext::from_window(win3_handle.into(), cx);
    vcx3.run_until_parked();
    let view3 = win3_handle.root(&mut vcx3).expect("view3");
    vcx3.update(|_window, app| {
        let v3 = view3.read(app);
        assert!(v3.open_sessions().contains(&s1));
        assert_eq!(
            v3.pane_of(s1).expect("pane1 in Window 3").entity_id(),
            pane1_entity_id,
            "vertical tear-off preserves exact live TerminalPane entity without disconnect"
        );
    });

    // Also cover test helper paths cleanly.
    vcx3.update(|_window, app| {
        view3.update(app, |view, cx| {
            view.move_tab_to_window_for_test(tab1_id, win2_id, cx);
        });
    });
    vcx3.run_until_parked();
    vcx2.run_until_parked();
    vcx2.update(|_window, app| {
        assert!(view2.read(app).open_sessions().contains(&s1));
        view2.update(app, |view, cx| {
            view.move_tab_to_new_window_for_test(tab1_id, cx);
        });
    });
    vcx2.run_until_parked();
}

#[gpui::test]
async fn t7_multi_window_cross_window_store_preferences_keymap_and_vault_lock_sync(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-cross-window-sync");
    let secrets: Arc<dyn shellune_storage::SecretStore> =
        Arc::new(shellune_storage::MemorySecrets::new());

    let handle1 = cx.add_window(|_window, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            secrets.clone(),
        )
    });
    let mut vcx1 = gpui::VisualTestContext::from_window(handle1.into(), cx);
    vcx1.simulate_resize(design_window());
    vcx1.run_until_parked();
    let view1 = handle1.root(&mut vcx1).expect("view1");
    let win1_id = vcx1
        .update(|_window, app| view1.read(app).window_id_for_test())
        .expect("win1 id");

    vcx1.update(|_window, app| {
        view1.update(app, |view, cx| view.open_new_window(cx));
    });
    vcx1.run_until_parked();
    let (_, _, handle2) = vcx1.update(|_window, app| {
        crate::app::AppHub::sibling_windows(Some(win1_id), &dir.path(), app)[0]
    });
    let mut vcx2 = gpui::VisualTestContext::from_window(handle2.into(), cx);
    vcx2.simulate_resize(design_window());
    vcx2.run_until_parked();
    let view2 = handle2.root(&mut vcx2).expect("view2");

    // 1. Store sync: save a host in Window 1's store and notify -> Window 2 immediately reloads it.
    let mut book = shellune_storage::HostBook::new();
    book.insert(stored_host("synced-host", "10.20.30.40", 22, "admin", None))
        .expect("insert host");
    dir.store().save(&book).expect("save hosts");
    vcx1.update(|_window, app| {
        view1.update(app, |view, cx| {
            view.broadcast_hub(crate::app::hub::HubBroadcast::Stores, cx);
        });
    });
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    let w2_has_host = vcx2.update(|_window, app| {
        view2
            .read(app)
            .workspace()
            .hosts()
            .items()
            .iter()
            .any(|h| h.name() == "synced-host")
    });
    assert!(w2_has_host, "store edits broadcast across sibling windows");

    // 2. Preferences + locale + zoom + theme + keymap sync: edit in Window 1 -> Window 2 follows.
    vcx1.update(|_window, app| {
        view1.update(app, |view, cx| {
            view.set_capture_locale(Locale::Chinese, cx);
            view.set_theme_choice_for_test(theme::ThemeChoice::Light, cx);
            view.set_zoom_for_test(theme::Zoom::Compact, cx);
            view.set_keymap_for_test("window.new", "ctrl-alt-y", cx);
        });
    });
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    let expected_new_win_label =
        vcx1.update(|_window, app| view1.read(app).keymap_label_for_test("window.new"));
    vcx2.update(|_window, app| {
        let v2 = view2.read(app);
        assert_eq!(
            v2.workspace().locale(),
            Locale::Chinese,
            "locale change syncs immediately to sibling Window 2"
        );
        assert_eq!(
            v2.theme_choice(),
            theme::ThemeChoice::Light,
            "theme change syncs immediately to sibling Window 2"
        );
        assert_eq!(
            v2.workspace().zoom(),
            theme::Zoom::Compact,
            "zoom change syncs immediately to sibling Window 2"
        );
        assert_eq!(
            v2.keymap_label_for_test("window.new"),
            expected_new_win_label,
            "keymap override syncs immediately to sibling Window 2"
        );
    });

    // 3. Vault lock sync: configure lock policy and lock in Window 1 -> Window 2 immediately locks!
    vcx1.update(|_window, app| {
        view1.update(app, |view, cx| {
            view.security_lock_settings_for_test(shellune_storage::LockPolicy::UnlockVault, cx);
            view.security_lock_now_for_test(cx);
        });
    });
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    assert!(
        vcx2.update(|_window, app| view2.read(app).security_locked_for_test()),
        "locking the Vault in Window 1 immediately locks sibling Window 2"
    );
}
