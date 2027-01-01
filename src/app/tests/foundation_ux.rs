//! Layout templates beside a startup layout that cannot be read.

use super::*;

fn check_protected_workspace(cx: &mut TestAppContext, name: &str, original: &[u8]) {
    use shellune_core::{PaneNode, PaneTarget, SplitAxis, WorkspaceSnapshot, WorkspaceTab};
    use shellune_storage::templates::{LayoutTemplate, Templates};

    let dir = TempDir::new("template-protected-workspace");
    let path = dir.path().join(WORKSPACE_FILE_NAME);
    std::fs::write(&path, original).unwrap();
    let tab = WorkspaceTab::new(
        "Local",
        PaneNode::leaf(PaneTarget::local(None), Default::default()),
    )
    .unwrap();
    let template = LayoutTemplate {
        name: "Saved".into(),
        layout: WorkspaceSnapshot::new(vec![tab], Default::default()).unwrap(),
    };
    Templates::update(&dir.path(), None, Some(template)).unwrap();
    let handle = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut main = VisualTestContext::from_window(handle.into(), cx);
    main.simulate_resize(design_window());
    main.run_until_parked();
    let source = handle.root(&mut main).unwrap();
    main.update(|_, app| assert!(source.read(app).layout_error_for_test().is_some()));
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(size(px(720.), px(480.)));
    library.run_until_parked();
    click(&mut library, "templates.preview.0");
    click(&mut library, "templates.open");
    let other = main.update(|_, app| {
        crate::app::AppHub::sibling_windows(Some(handle.window_id()), &dir.path(), app)[0].2
    });
    let mut target = VisualTestContext::from_window(other.into(), cx);
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: opening the template"
    );
    let view = other.root(&mut target).unwrap();
    target.update(|window, app| {
        view.update(app, |view, cx| {
            assert_eq!(view.pending_pane_count_for_test(), 1);
            view.split_pending_for_test(SplitAxis::LeftRight, PaneTarget::local(None), window, cx)
                .unwrap();
            assert_eq!(view.pending_pane_count_for_test(), 2);
            assert!(view.open_sessions().is_empty());
        });
    });
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: editing the layout"
    );
    cx.update(crate::app::AppHub::begin_app_quit);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: freezing the windows"
    );
    close_test_windows(cx);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: closing the windows"
    );
}

/// A startup layout this build cannot read is never written over, whatever is done with
/// a template meanwhile.
#[gpui::test]
fn layout_templates_never_write_over_an_unreadable_startup_workspace(cx: &mut TestAppContext) {
    for (name, original) in [
        ("damaged", &b"{broken\n"[..]),
        (
            "newer",
            &br#"{"version":999,"windows":[{"future":true}]}"#[..],
        ),
    ] {
        check_protected_workspace(cx, name, original);
    }

    // R7: locked tabs confirm before closing, reopened tabs restore layout and cwd,
    // double-click/hover behaviour follows preferences, and startup restore honours
    // Keep/Ask/Discard.
    exercise_tab_and_window_preferences(cx);
}

fn double_click(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds_of(cx, selector).center();
    for count in 1..=2 {
        cx.simulate_mouse_move(at, None, Modifiers::default());
        cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: count,
        });
        cx.run_until_parked();
    }
}

fn exercise_tab_and_window_preferences(cx: &mut TestAppContext) {
    use shellune_core::{
        PaneNode, PaneTarget, SplitAxis, WindowWorkspace, WorkspaceSnapshot, WorkspaceTab,
    };
    use shellune_storage::{Preferences, PreferencesStore};
    use std::time::Duration;

    let program = if cfg!(windows) { "cmd.exe" } else { "/bin/cat" };
    let dir = TempDir::new("t9-tab-preferences");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    {
        let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::LocalShells);
        vcx.update(|_, app| {
            view.update(app, |view, cx| {
                view.use_saved_preferences_for_test(&Preferences::default(), cx);
            });
        });
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        let first = vcx.update(|window, app| {
            view.update(app, |view, cx| {
                let shell = LocalShell::new("Test shell", program).with_cwd(Some(work.clone()));
                view.attach_local_shell_for_test(shell, b"", Some(window), cx)
            })
        });
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                view.split_pending_for_test(
                    SplitAxis::LeftRight,
                    PaneTarget::remote(shellune_core::HostId::new()),
                    window,
                    cx,
                )
                .expect("split pending");
            });
        });
        let second = vcx.update(|window, app| {
            view.update(app, |view, cx| {
                let shell = LocalShell::new("Second shell", program);
                view.attach_local_shell_for_test(shell, b"", Some(window), cx)
            })
        });
        assert_ne!(first, second);
        vcx.update(|_, app| {
            view.update(app, |view, cx| {
                view.use_saved_preferences_for_test(&Preferences::default(), cx);
            });
        });
        // Default hover switching is off: waiting on an inactive tab changes nothing.
        click(vcx, "session.tab.0");
        let active0 = vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id());
        hover(vcx, "session.tab.1");
        vcx.executor().advance_clock(Duration::from_millis(600));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id()),
            active0,
            "hover switching is off by default"
        );

        // Locking a tab marks it and asks before closing, listing the sessions.
        right_click(vcx, "session.tab.0");
        assert!(vcx.debug_bounds("tab.menu.lock").is_some());
        click(vcx, "tab.menu.lock");
        assert!(vcx.debug_bounds("session.tab.lock.0").is_some());
        right_click(vcx, "session.tab.0");
        assert!(vcx.debug_bounds("tab.menu.unlock").is_some());
        click(vcx, "tab.menu.unlock");
        assert!(vcx.debug_bounds("session.tab.lock.0").is_none());
        right_click(vcx, "session.tab.0");
        click(vcx, "tab.menu.lock");
        assert!(vcx.debug_bounds("session.tab.lock.0").is_some());
        click(vcx, "session.tab.close.0");
        assert!(vcx.debug_bounds("tab.locked.close.question").is_some());
        assert!(vcx.debug_bounds("tab.locked.close.session.0").is_some());
        assert_eq!(
            vcx.update(|_, app| view.read(app).open_tabs().len()),
            2,
            "locked tab stays open until confirmed"
        );
        click(vcx, "tab.locked.close.cancel");
        assert_eq!(vcx.update(|_, app| view.read(app).open_tabs().len()), 2);
        click(vcx, "session.tab.close.0");
        click(vcx, "tab.locked.close.confirm");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).open_tabs()),
            vec![second]
        );

        // Reopen the closed tab from the tab menu: split layout and working directory return.
        right_click(vcx, "session.tab.0");
        click(vcx, "tab.menu.reopen_closed");
        vcx.run_until_parked();
        let reopened = vcx.update(|_, app| {
            let view = view.read(app);
            let tabs = view.open_tabs();
            assert_eq!(tabs.len(), 2, "reopened tab was added");
            let id = tabs[1];
            let tab = view
                .workspace()
                .layout()
                .active_tab()
                .expect("active reopened tab");
            assert_eq!(tab.pane_count(), 2, "split layout restored");
            assert!(
                view.workspace()
                    .local_entry(id)
                    .and_then(|shell| shell.cwd())
                    .is_some_and(|cwd| cwd == work.as_path()),
                "working directory restored"
            );
            id
        });
        assert!(
            vcx.update(|_, app| view.read(app).layout_ratios_for_test())
                .contains(&(SplitAxis::LeftRight, 5000)),
            "split ratio restored"
        );

        // Default double-click renames; preference switches it to duplicate and close.
        double_click(vcx, "session.tab.0");
        assert!(vcx.update(|_, app| view.read(app).tab_rename_open()));
        press_key(vcx, "escape");
        assert!(!vcx.update(|_, app| view.read(app).tab_rename_open()));

        // Settings UI persists the three device-local preferences.
        click(vcx, "nav.settings");
        click(vcx, "settings.search.open");
        vcx.simulate_input("tabs & windows");
        vcx.run_until_parked();
        click(vcx, "settings.search.result.tab-behavior");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).settings_page_id()),
            ("appearance", "tab-behavior")
        );
        click(vcx, "settings.tab_double_click.1");
        click(vcx, "settings.tab_hover_switch.1");
        click(vcx, "settings.restore_windows.1");
        redraw(vcx);
        let saved = PreferencesStore::at(dir.path()).load();
        assert_eq!(saved.tab_double_click(), "duplicate");
        assert_eq!(saved.tab_hover_switch_ms(), Some(200));
        assert_eq!(saved.restore_windows(), "ask");

        // Double-click duplicate opens an independent session.
        click(vcx, "nav.local");
        click(vcx, "session.tab.0");
        let before = vcx.update(|_, app| view.read(app).open_tabs());
        double_click(vcx, "session.tab.0");
        vcx.run_until_parked();
        let after = vcx.update(|_, app| view.read(app).open_tabs());
        assert_eq!(after.len(), before.len() + 1, "duplicate opens a new tab");
        assert!(
            after.iter().any(|id| !before.contains(id)),
            "duplicate creates an independent session"
        );
        assert_ne!(reopened, before[0]);

        // Hover switching honours the configured delay and cancels when leaving.
        click(vcx, "session.tab.0");
        let first_tab = vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id());
        let second_tab = vcx.update(|_, app| view.read(app).workspace().layout().tabs()[1].id());
        hover(vcx, "session.tab.1");
        vcx.executor().advance_clock(Duration::from_millis(250));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id()),
            Some(second_tab),
            "hover switches after the configured delay"
        );
        hover(vcx, "session.tab.0");
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id()),
            Some(second_tab),
            "leaving before the delay cancels the switch"
        );
        assert_ne!(first_tab, Some(second_tab));

        // Opening a menu or modal cancels a pending hover switch.
        click(vcx, "session.tab.0");
        let guarded = vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id());
        hover(vcx, "session.tab.1");
        right_click(vcx, "session.tab.0");
        assert!(vcx.debug_bounds("tab.menu.lock").is_some());
        vcx.executor().advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id()),
            guarded,
            "a menu cancels hover switching"
        );
        press_key(vcx, "escape");
        hover(vcx, "session.tab.1");
        go(vcx, crate::app::actions::OpenPalette);
        vcx.executor().advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).workspace().layout().active_tab_id()),
            guarded,
            "the palette rejects a pending hover switch"
        );
        press_key(vcx, "escape");

        // Double-click Close follows the preference too.
        click(vcx, "nav.settings");
        click(vcx, "settings.search.open");
        vcx.simulate_input("tabs & windows");
        vcx.run_until_parked();
        click(vcx, "settings.search.result.tab-behavior");
        vcx.run_until_parked();
        click(vcx, "settings.tab_double_click.2");
        click(vcx, "nav.local");
        click(vcx, "session.tab.0");
        let tabs_before_close = vcx.update(|_, app| view.read(app).open_tabs().len());
        double_click(vcx, "session.tab.0");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).open_tabs().len()),
            tabs_before_close - 1
        );
    }
    close_test_windows(cx);

    // A busy split tab keeps the whole original snapshot when it is finally reopened.
    {
        let dir = TempDir::new("t9-busy-split-reopen");
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::LocalShells);
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        let file = dir.path().join("busy.txt");
        std::fs::write(&file, b"busy").expect("file");
        let first = vcx.update(|window, app| {
            view.update(app, |view, cx| {
                let shell = LocalShell::new("Test shell", program).with_cwd(Some(work.clone()));
                view.attach_local_shell_for_test(shell, b"", Some(window), cx)
            })
        });
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                view.split_active_for_test(SplitAxis::LeftRight, window, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).active_leaf_sessions_for_test().len()),
            2,
            "split has two panes"
        );
        let task = vcx.update(|_, app| {
            view.update(app, |view, cx| {
                view.attach_transfers_for_test(first, Box::new(TransferAnswers::accepting()), cx);
                view.transfers_mut_for_test()
                    .upload(first, &file.display().to_string(), Some("/remote"))
                    .expect("active transfer")
            })
        });
        assert!(vcx.update(|_, app| view.read(app).transfer_active_count(first)) > 0);
        click(vcx, "session.tab.close.0");
        assert!(vcx.debug_bounds("session.close.question").is_some());
        click(vcx, "session.close.confirm");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).open_tabs().len()),
            0,
            "busy split tab closes after confirmation"
        );
        go(vcx, crate::app::actions::OpenPalette);
        type_here(vcx, "reopen closed");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).palette_selected_title())
                .as_deref(),
            Some("Reopen closed tab")
        );
        press_key(vcx, "enter");
        vcx.run_until_parked();
        vcx.run_until_parked();
        let sessions = vcx.update(|_, app| {
            let view = view.read(app);
            let sessions = view.active_leaf_sessions_for_test();
            assert_eq!(sessions.len(), 2, "split layout restored from busy close");
            assert!(
                view.layout_ratios_for_test()
                    .contains(&(SplitAxis::LeftRight, 5000)),
                "split ratio restored"
            );
            for session in sessions.into_iter().flatten() {
                assert_eq!(
                    view.workspace()
                        .local_entry(session)
                        .and_then(|shell| shell.cwd()),
                    Some(work.as_path()),
                    "each restored pane keeps its working directory"
                );
            }
            view.open_tabs().len()
        });
        assert_eq!(sessions, 1);
        let _ = task;
    }
    close_test_windows(cx);

    // Startup restore preference: Discard starts blank, Keep restores pending tabs.
    let pending_tab = || {
        let tab = WorkspaceTab::new(
            "Saved",
            PaneNode::split(
                SplitAxis::LeftRight,
                4000,
                PaneNode::leaf(
                    PaneTarget::local(Some(program.to_owned())),
                    Default::default(),
                ),
                PaneNode::leaf(PaneTarget::local(None), Default::default()),
            )
            .expect("split"),
        )
        .expect("tab");
        WorkspaceSnapshot::new(vec![tab], Default::default()).expect("snapshot")
    };
    for (mode, expect_restored) in [("discard", false), ("keep", true)] {
        let dir = TempDir::new(&format!("t9-restore-{mode}"));
        seed_restore_workspace(&dir, &pending_tab());
        let prefs = Preferences {
            restore_windows: Some(mode.to_owned()),
            ..Preferences::default()
        };
        PreferencesStore::at(dir.path())
            .save(&prefs)
            .expect("prefs");
        launch_restore_test(cx, &dir, |view, vcx| {
            let restored = vcx.update(|_, app| view.read(app).workspace().layout().tabs().len());
            assert_eq!(
                restored,
                usize::from(expect_restored),
                "restore_windows={mode}"
            );
            if expect_restored {
                assert_eq!(
                    vcx.update(|_, app| view.read(app).pending_pane_count_for_test()),
                    2
                );
            } else {
                assert_eq!(
                    vcx.update(|_, app| view.read(app).pending_pane_count_for_test()),
                    0,
                    "Discard leaves a blank window"
                );
            }
        });
    }

    // Ask shows one question; Restore installs the saved layout, blank skips it.
    for (answer, expect_restored) in [
        ("startup.restore.confirm", true),
        ("startup.restore.cancel", false),
    ] {
        let dir = TempDir::new(&format!("t9-restore-ask-{}", answer.ends_with("confirm")));
        seed_restore_workspace(&dir, &pending_tab());
        let prefs = Preferences {
            restore_windows: Some("ask".to_owned()),
            ..Preferences::default()
        };
        PreferencesStore::at(dir.path())
            .save(&prefs)
            .expect("prefs");
        launch_restore_test(cx, &dir, |view, vcx| {
            assert!(
                vcx.debug_bounds("startup.restore.question").is_some(),
                "Ask shows the confirmation"
            );
            assert!(
                vcx.update(|_, app| view.read(app).workspace().layout().tabs().is_empty()),
                "nothing is installed before the answer"
            );
            click(vcx, answer);
            vcx.run_until_parked();
            assert!(
                vcx.debug_bounds("startup.restore.question").is_none(),
                "the question closes"
            );
            assert_eq!(
                vcx.update(|_, app| view.read(app).workspace().layout().tabs().len()),
                usize::from(expect_restored)
            );
            assert_eq!(
                vcx.update(|_, app| view.read(app).pending_pane_count_for_test()),
                if expect_restored { 2 } else { 0 }
            );
        });
    }

    // Ask + Restore reopens the other saved windows of a multi-window snapshot too.
    {
        let tab = |name: &str| {
            WorkspaceTab::new(
                name,
                PaneNode::split(
                    SplitAxis::LeftRight,
                    5000,
                    PaneNode::leaf(
                        PaneTarget::local(Some(program.to_owned())),
                        Default::default(),
                    ),
                    PaneNode::leaf(PaneTarget::local(None), Default::default()),
                )
                .expect("split"),
            )
            .expect("tab")
        };
        let snapshot = WorkspaceSnapshot::from_windows(vec![
            WindowWorkspace::new(vec![tab("First")], Default::default()).expect("window 1"),
            WindowWorkspace::new(vec![tab("Second")], Default::default()).expect("window 2"),
        ])
        .expect("multi-window snapshot");
        let dir = TempDir::new("t9-restore-ask-multi");
        seed_restore_workspace(&dir, &snapshot);
        let prefs = Preferences {
            restore_windows: Some("ask".to_owned()),
            ..Preferences::default()
        };
        PreferencesStore::at(dir.path())
            .save(&prefs)
            .expect("prefs");
        launch_restore_test(cx, &dir, |view, vcx| {
            click(vcx, "startup.restore.confirm");
            vcx.run_until_parked();
            vcx.run_until_parked();
            assert_eq!(
                vcx.update(|_, app| view.read(app).pending_pane_count_for_test()),
                2,
                "first window restored"
            );
            assert!(
                vcx.update(|_, app| app.windows().len()) >= 2,
                "the saved second window is opened after Restore"
            );
        });
    }

    // Quitting during the Ask startup splash, with the window registered and its
    // splash layout seeded into the hub, must leave the full multi-window file untouched.
    {
        let tab = |name: &str| {
            WorkspaceTab::new(
                name,
                PaneNode::leaf(
                    PaneTarget::local(Some(program.to_owned())),
                    Default::default(),
                ),
            )
            .expect("tab")
        };
        let snapshot = WorkspaceSnapshot::from_windows(vec![
            WindowWorkspace::new(vec![tab("First")], Default::default()).expect("window 1"),
            WindowWorkspace::new(vec![tab("Second")], Default::default()).expect("window 2"),
        ])
        .expect("multi-window snapshot");
        let dir = TempDir::new("t9-restore-ask-splash-quit");
        seed_restore_workspace(&dir, &snapshot);
        let prefs = Preferences {
            restore_windows: Some("ask".to_owned()),
            ..Preferences::default()
        };
        PreferencesStore::at(dir.path())
            .save(&prefs)
            .expect("prefs");
        let store = HostStore::at(dir.path());
        let (view, vcx) = cx.add_window_view(move |_window, cx| {
            ShelluneView::launching_for_test(cx, Workspace::new(), store)
        });
        vcx.simulate_resize(design_window());
        let slot = vcx.update(|window, app| {
            let handle = window
                .window_handle()
                .downcast::<ShelluneView>()
                .expect("shell window");
            let data_root = view.read(app).data_root_for_test();
            crate::app::AppHub::register_window(handle, data_root, None, app)
        });
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                view.attach_window_registration(
                    window.window_handle().window_id(),
                    slot,
                    window,
                    cx,
                );
            });
        });
        assert!(
            vcx.update(|_, app| view.read(app).starting()),
            "the window is still on its startup splash"
        );
        let path = dir.path().join(WORKSPACE_FILE_NAME);
        let before = std::fs::read(&path).expect("saved workspace");
        cx.update(crate::app::AppHub::begin_app_quit);
        assert_eq!(
            std::fs::read(&path).expect("saved workspace"),
            before,
            "quitting on the Ask splash keeps every saved window"
        );
        close_test_windows(cx);
    }
}

fn seed_restore_workspace(dir: &TempDir, snapshot: &shellune_core::WorkspaceSnapshot) {
    shellune_storage::WorkspaceStore::at(dir.path())
        .save(snapshot)
        .expect("workspace snapshot");
}

fn launch_restore_test(
    app_cx: &mut TestAppContext,
    dir: &TempDir,
    ready: impl FnOnce(&Entity<ShelluneView>, &mut VisualTestContext),
) {
    use crate::app::view::{BRAND_ENTRANCE, PAGE_ENTRANCE};
    let store = HostStore::at(dir.path());
    let (view, cx) = app_cx.add_window_view(move |_window, cx| {
        ShelluneView::launching_for_test(cx, Workspace::new(), store)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx.executor().advance_clock(BRAND_ENTRANCE + PAGE_ENTRANCE);
    cx.run_until_parked();
    cx.run_until_parked();
    ready(&view, cx);
    close_test_windows(app_cx);
}
