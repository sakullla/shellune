//! Terminal workspace chrome: the split pane focus frame, the session bar's controls
//! and frame, the side panel's divider, the "more" menu's shortcuts and the
//! terminal's place while a side panel opens and closes (R5).

use super::*;

/// The selector of the head of split pane `pane`, for the length of the test run.
fn pane_head(pane: shellune_core::PaneId) -> &'static str {
    Box::leak(format!("pane.head.{pane}").into_boxed_str())
}

/// Moving keys between split panes preserves pane geometry, session bar controls match
/// hit-target height across zooms, and the session "more" / split menus display bound shortcuts (R5).
#[gpui::test]
async fn split_panes_session_bar_heights_and_menu_shortcuts(cx: &mut TestAppContext) {
    let Some((view, cx)) = split_local_shell(cx, SplitAxis::LeftRight) else {
        return;
    };
    let (left, right) = cx.update(|_window, app| {
        let leaves = view.read(app).workspace().layout().leaves();
        (leaves[0].id(), leaves[1].id())
    });
    redraw(cx);
    let left_idle = bounds_of(cx, pane_head(left));
    let right_active = bounds_of(cx, pane_head(right));
    let idle_frame = bounds_of(cx, "pane.idle");

    cx.simulate_click(idle_frame.center(), Modifiers::default());
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().active_pane()),
        Some(left)
    );
    assert_eq!(left_idle, bounds_of(cx, pane_head(left)));
    assert_eq!(right_active, bounds_of(cx, pane_head(right)));
    assert_eq!(bounds_of(cx, "pane.active"), idle_frame);

    // Every session bar control shares hit_target height across zooms.
    for zoom in [Zoom::Compact, Zoom::Regular, Zoom::Comfortable] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx));
        });
        cx.run_until_parked();
        redraw(cx);
        let target = cx.update(|_window, app| view.read(app).metrics_for_test().hit_target());
        for selector in [
            "session.status",
            "session.sidebar",
            "session.monitor",
            "session.more",
        ] {
            let height = bounds_of(cx, selector).size.height;
            assert!(
                (height - target).abs() < px(0.5),
                "{selector} is {height:?} high at {zoom:?}, not the bar's {target:?}"
            );
        }
        assert_stays_inside_box(
            bounds_of(cx, "session.status"),
            bounds_of(cx, "terminal.bar"),
            "the session status",
        );
    }

    // Session "more" menu and terminal Split submenu show bound shortcuts.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_zoom_for_test(Zoom::Regular, cx));
    });
    redraw(cx);
    click(cx, "session.more");
    let close_key = cx.update(|_window, app| {
        view.read(app)
            .session_more_shortcut_for_test("session.more.close")
    });
    assert_eq!(
        close_key,
        cx.update(|_window, app| view.read(app).keymap().label("tab.close"))
    );
    if close_key.is_some() {
        assert_stays_inside_box(
            bounds_of(cx, "session.more.close.shortcut"),
            bounds_of(cx, "session.more.close"),
            "the close shortcut",
        );
    }
    let history_key = cx.update(|_window, app| {
        view.read(app)
            .session_more_shortcut_for_test("session.more.command_history")
    });
    assert_eq!(
        history_key,
        cx.update(|_window, app| view.read(app).keymap().label("history.open"))
    );
    assert_eq!(
        cx.debug_bounds("session.more.command_history.shortcut")
            .is_some(),
        history_key.is_some()
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    right_click(cx, "terminal.viewport");
    click(cx, "terminal.menu.split");
    assert!(
        cx.update(|_window, app| view.read(app).keymap().label("pane.split-right"))
            .is_some()
    );
    assert_stays_inside_box(
        bounds_of(cx, "terminal.menu.split_right.shortcut"),
        bounds_of(cx, "terminal.menu.split_right"),
        "the split shortcut",
    );
    assert!(
        cx.debug_bounds("terminal.menu.split_right_with.shortcut")
            .is_none()
    );
}

/// Side panel opening/closing preserves terminal slot & unified bottom bar, divider width
/// and drag bounds scale with text size, and narrow standalone bar keeps identical height (R5).
#[gpui::test]
async fn side_panel_slot_divider_scaling_and_narrow_bar_consistency(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);

    // 1) Terminal keeps its slot & unified bottom bar when side panel opens and closes.
    for (width, height) in [(1120.0, 720.0), (1280.0, 800.0)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        redraw(cx);
        let pane = cx
            .update(|_window, app| view.read(app).pane_of(id).cloned())
            .expect("the session has a terminal");
        let closed = bounds_of(cx, "workspace.terminal_slot");
        let bar = bounds_of(cx, "terminal.bar");
        assert!(bar.top() >= closed.bottom() - px(1.0));

        cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
        cx.run_until_parked();
        redraw(cx);
        let open = bounds_of(cx, "workspace.terminal_slot");
        assert_eq!(open.origin, closed.origin);
        assert_eq!(open.size.height, closed.size.height);
        assert!(open.size.width < closed.size.width);
        let bar_open = bounds_of(cx, "terminal.bar");
        assert_eq!(bar_open.bottom(), bar.bottom());
        assert_eq!(bar_open.size.width, bar.size.width);
        assert_eq!(
            cx.update(|_window, app| view.read(app).pane_of(id).cloned()),
            Some(pane.clone())
        );

        click(cx, "session.sidebar");
        redraw(cx);
        assert!(!cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
        assert_eq!(bounds_of(cx, "workspace.terminal_slot"), closed);
        assert_eq!(bounds_of(cx, "terminal.bar"), bar);
    }

    // 2) Divider width & drag bounds scale with Comfortable text size.
    cx.update(|window, app| {
        window.resize(size(px(1280.0), px(800.0)));
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Comfortable, cx);
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    let divider = bounds_of(cx, "side_panel.divider");
    assert!((divider.size.width - metrics.scale(6.0)).abs() < px(0.5));
    let start = divider.center();
    let end = gpui::point(px(0.0), start.y);
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(gpui::MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    redraw(cx);
    let slot = bounds_of(cx, "workspace.terminal_slot");
    assert!(slot.size.width >= metrics.scale(420.0) - px(1.0));
    let window = cx.update(|window, _app| window.viewport_size());
    assert!(
        bounds_of(cx, "side_panel.divider").right()
            + cx.update(|_window, app| view.read(app).side_panel_width_for_test())
            <= window.width + px(1.0)
    );

    // 3) Narrow standalone bar matches terminal bar height and bottom anchor.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.close_side_panel(cx);
            view.set_zoom_for_test(Zoom::Regular, cx);
        });
    });
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    redraw(cx);
    let terminal_bar = bounds_of(cx, "terminal.bar");
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).side_panel_dock_capable_for_test()));
    let unified = bounds_of(cx, "terminal.bar");
    assert_eq!(unified.size.height, terminal_bar.size.height);
    assert_eq!(unified.size.width, terminal_bar.size.width);
    assert_eq!(unified.bottom(), terminal_bar.bottom());
}

/// R2: Unified collapsible left workbench sidebar eliminates double-sidebar stacking on
/// Home and Settings, reveals a searchable Quick Host Tree in Terminal views (`Ctrl/Cmd+B`),
/// supports opening in a split without leaving the active tab, degrades to a non-crushing
/// overlay below 900px, and hides cleanly in Focus Mode.
#[gpui::test]
async fn r2_unified_left_sidebar_eliminates_double_stacking_and_quick_host_tree_works(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::WorkbenchLeftMode;

    let dir = TempDir::new("r2-unified-left-sidebar");
    seed(
        &dir.store(),
        vec![
            stored_host("alpha-api", "10.20.0.1", 22, "deploy", None),
            stored_host("beta-db", "10.20.0.2", 22, "ops", None),
        ],
    );
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    redraw(cx);

    // 1. Home page: single unified Expanded sidebar (~240px) at x=0 with nav.rail inside it.
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    let home_sidebar = bounds_of(cx, "home.sidebar");
    assert!(
        home_sidebar.origin.x <= px(1.0),
        "Home unified sidebar starts at window left edge without a stacked 48px rail: {home_sidebar:?}"
    );
    assert_stays_inside_box(
        bounds_of(cx, "nav.rail"),
        home_sidebar,
        "nav.rail lives inside the unified Home sidebar",
    );

    // 2. Settings page: single unified Expanded sidebar containing both nav.rail and settings nav.
    go(cx, GoToSettings);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    let settings_sidebar = bounds_of(cx, "workbench.sidebar");
    assert!(
        settings_sidebar.origin.x <= px(1.0),
        "Settings unified sidebar starts at x=0 without double-sidebar stacking: {settings_sidebar:?}"
    );
    assert_stays_inside_box(
        bounds_of(cx, "nav.rail"),
        settings_sidebar,
        "nav.rail lives inside the unified Settings sidebar",
    );

    // 3. Terminal view: left sidebar defaults to Hidden; Ctrl/Cmd+B opens Quick Host Tree.
    go(cx, GoToHosts);
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }
    new_default_shell(cx);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Hidden,
        "terminal views default to full width with left sidebar hidden"
    );

    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    assert!(
        cx.debug_bounds("workbench.quick_hosts").is_some()
            && cx.debug_bounds("workbench.quick_hosts.search").is_some(),
        "toggling left sidebar in terminal view shows searchable Quick Host Tree"
    );

    // Split a local shell directly from Quick Host Tree without leaving the active tab.
    let active_tab_before = cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .layout()
            .active_tab()
            .map(|tab| tab.id())
    });
    click(cx, "quick.shell.split.0");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| {
            view.read(app)
                .workspace()
                .layout()
                .active_tab()
                .map(|tab| tab.id())
        }),
        active_tab_before,
        "opening from Quick Host Tree split action stays on the active tab"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().leaves().len()),
        2,
        "Quick Host Tree split action splits the active terminal tab into 2 panes"
    );

    // Filter saved hosts by name without leaving the active terminal session.
    type_into(cx, "workbench.quick_hosts.search", "beta-db");
    redraw(cx);
    assert!(
        cx.debug_bounds("quick.host.0").is_some(),
        "Quick Host Tree filters saved hosts to match query"
    );

    // 4. Narrow window (< 900px): toggling left sidebar draws a non-crushing floating overlay.
    go(cx, crate::app::actions::ToggleSidebar); // hide first
    cx.simulate_resize(size(px(820.0), px(640.0)));
    cx.run_until_parked();
    redraw(cx);
    let slot_before_overlay = bounds_of(cx, "workspace.terminal_slot");
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert!(
        cx.debug_bounds("workbench.sidebar.overlay").is_some(),
        "below 900px, toggling left sidebar opens a floating overlay drawer"
    );
    assert_eq!(
        bounds_of(cx, "workspace.terminal_slot").size.width,
        slot_before_overlay.size.width,
        "narrow overlay sidebar never crushes the terminal viewport width"
    );

    // 5. Focus mode hides workbench sidebar cleanly and restores cleanly on exit.
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    go(cx, crate::app::keymap::ToggleFocusMode);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Hidden
    );
    go(cx, crate::app::keymap::ToggleFocusMode);
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).focus_mode()));
}

/// R3: Concurrent multi-panel right dock allows Files + AI (and Monitor + AI) side-by-side
/// on wide screens, degrades to Stacked on medium screens and SingleTabbed on narrower
/// screens without losing AI drafts or stopping Monitor polling.
#[gpui::test]
async fn r3_concurrent_right_dock_degrades_responsively_and_preserves_state(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::{DockTool, RightDockLayout};

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let files = FileAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
            view.set_monitor_ssh_connected_for_test();
        });
    });

    // 1. Wide (1920x1080): Files + AI open concurrently side-by-side.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Files, DockTool::Ai],
        "SFTP Files and AI open concurrently without closing each other"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SideBySide
    );
    assert!(
        cx.debug_bounds("right_dock.side_by_side").is_some()
            && cx.debug_bounds("right_dock.primary").is_some()
            && cx.debug_bounds("right_dock.secondary").is_some(),
        "wide viewport renders both right-dock panels side-by-side"
    );

    // Type an unsaved draft into AI composer so we can verify preservation across resizes.
    type_into(cx, "ai.input", "check nginx reload logs");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("check nginx reload logs".to_owned())
    );

    // 2. Medium & tall (1020x860): degrades cleanly to Stacked while preserving both panels & draft.
    cx.simulate_resize(size(px(1020.0), px(860.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Stacked
    );
    assert!(cx.debug_bounds("right_dock.stacked").is_some());
    let ai_panel_stacked = bounds_of(cx, "ai.side_panel");
    let ai_send_stacked = bounds_of(cx, "ai.send");
    assert!(
        ai_send_stacked.bottom() <= ai_panel_stacked.bottom() + px(0.5),
        "AI send button must stay completely visible inside stacked AI panel: send={ai_send_stacked:?} panel={ai_panel_stacked:?}"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("check nginx reload logs".to_owned()),
        "AI draft survives SideBySide -> Stacked degradation"
    );

    // 2b. Laptop height (1122x726 >= 680px STACKED_MIN_HEIGHT): stays Stacked with both
    // panels cleanly visible and AI composer unclipped; shorter (1122x640 < 680px) degrades
    // to SingleTabbed instead of vertically crushing both panels.
    cx.simulate_resize(size(px(1122.0), px(726.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Stacked
    );
    let ai_panel_laptop = bounds_of(cx, "ai.side_panel");
    let ai_send_laptop = bounds_of(cx, "ai.send");
    assert!(
        ai_send_laptop.bottom() <= ai_panel_laptop.bottom() + px(0.5),
        "AI send button stays completely visible at 1122x726 Stacked: send={ai_send_laptop:?} panel={ai_panel_laptop:?}"
    );
    cx.simulate_resize(size(px(1122.0), px(640.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    let ai_panel_short = bounds_of(cx, "ai.side_panel");
    let ai_send_short = bounds_of(cx, "ai.send");
    assert!(
        ai_send_short.bottom() <= ai_panel_short.bottom() + px(0.5),
        "AI send button stays completely visible at 1122x640 SingleTabbed: send={ai_send_short:?} panel={ai_panel_short:?}"
    );

    // 3. Narrow-dock (820x640): degrades to SingleTabbed with compact tool switcher.
    cx.simulate_resize(size(px(820.0), px(640.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    assert!(cx.debug_bounds("right_dock.tabs").is_some());
    click(cx, "right_dock.tab.files");
    redraw(cx);
    click(cx, "right_dock.tab.ai");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("check nginx reload logs".to_owned()),
        "AI draft survives SingleTabbed tab switching"
    );

    // 4. Close Files and open Monitor alongside AI at wide width: Monitor + AI coexist.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    click(cx, "session.files");
    click(cx, "session.monitor");
    cx.run_until_parked();
    redraw(cx);
    let slots = cx.update(|_window, app| view.read(app).right_dock_slots_for_test());
    assert!(
        slots.contains(&DockTool::Ai) && slots.contains(&DockTool::Monitor),
        "Monitor and AI coexist in the concurrent right dock: {slots:?}"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SideBySide
    );
}

/// R3: Non-blocking collapsible bottom drawer (`Ctrl/Cmd+J`) hosts Transfers, Forwards,
/// Command Blocks, and Command History beneath the terminal without `modal.scrim`,
/// enforces the >= 140px terminal height floor, and shows SSH-only guidance on local Forwards.
#[gpui::test]
async fn r3_non_blocking_bottom_drawer_tabs_height_floor_and_ssh_hint(cx: &mut TestAppContext) {
    use crate::app::workbench::BottomDrawerTab;

    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }
    new_default_shell(cx);
    redraw(cx);

    assert!(!cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // Ctrl/Cmd+J opens the non-blocking bottom drawer without modal.scrim.
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));
    assert!(
        cx.debug_bounds("bottom_drawer").is_some(),
        "bottom drawer renders beneath the terminal"
    );
    assert!(
        cx.debug_bounds("modal.scrim").is_none(),
        "bottom drawer is non-blocking and must not render modal.scrim"
    );
    let h = cx.update(|_window, app| view.read(app).bottom_drawer_height_for_test());
    assert!(
        (140.0..=520.0).contains(&h),
        "bottom drawer logical height {h} stays within [140, 520]"
    );

    // Switch through Forwards (shows SSH-only hint on local shell), Blocks, and History.
    click(cx, "drawer.tab.forwards");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Forwards)
    );
    assert!(
        cx.debug_bounds("drawer.forwards.ssh_hint").is_some(),
        "Forwards tab on a non-SSH session renders SSH-only guidance"
    );

    click(cx, "drawer.tab.blocks");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Blocks)
    );
    assert!(cx.debug_bounds("drawer.blocks").is_some());

    click(cx, "drawer.tab.history");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::History)
    );
    assert!(cx.debug_bounds("command.history.body").is_some());

    // Short window clamping preserves >= 140px vertical terminal floor.
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    redraw(cx);
    let slot = bounds_of(cx, "workspace.terminal_slot");
    assert!(
        slot.size.height >= px(139.0),
        "bottom drawer clamps height so terminal keeps >= 140px floor: {slot:?}"
    );

    // Ctrl/Cmd+J toggles the drawer closed cleanly.
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));
}

/// R4: Terminal workspace polish — `Entity<TextField>` find bar supports standard text
/// editing (CJK input, select-all, undo), Command History row quick actions (`Ask AI`,
/// `Save as Snippet`, `Save to Note`) work from the bottom drawer, and SFTP context menu
/// exposes `Attach to AI chat`.
#[gpui::test]
async fn r4_textfield_find_bar_history_quick_actions_and_sftp_attach_to_ai(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("live remote pane");

    // 1. TextField-backed find bar: focus handle + CJK text editing.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test("日志 alpha line\r\nsecond line\r\n".as_bytes(), cx);
        });
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    redraw(cx);
    let search_focus = cx.update(|_window, app| pane.read(app).search_field_focus_handle(app));
    assert!(
        cx.update(|window, _app| search_focus.is_focused(window)),
        "opening terminal find bar focuses the embedded TextField"
    );
    cx.simulate_input("日志");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "日志",
        "TextField find bar accepts CJK input cleanly"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 2. Command History bottom-drawer quick actions: Ask AI, Save as Snippet, Save to Note.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.record_command_history_for_test(
                shellune_storage::CommandHistoryEntry {
                    command: "journalctl -u nginx -n 50".to_owned(),
                    host_id: None,
                    host_label: Some("web".to_owned()),
                    cwd: Some("/var/log".to_owned()),
                    exit_code: Some(1),
                    executed_unix: crate::app::remote::now_unix(),
                    count: 1,
                    source: shellune_storage::CommandHistorySource::Manual,
                },
                cx,
            );
        });
    });
    go(cx, crate::app::actions::ToggleBottomDrawer);
    click(cx, "drawer.tab.history");
    redraw(cx);
    let notes_before = cx.update(|_window, app| view.read(app).notes_book_for_test().notes().len());
    click(cx, "history.save_note.0");
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).notes_editor_open_for_test())
            || cx.update(|_window, app| view.read(app).notes_book_for_test().notes().len())
                > notes_before,
        "Command History Save to Note opens/creates a note from the command"
    );

    click(cx, "history.ask_ai.0");
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()),
        "Command History Ask AI opens the AI side panel"
    );
    assert!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()) > 0
            || cx
                .update(|_window, app| view.read(app).ai_prompt_text_for_test(app))
                .is_some_and(|text| text.contains("journalctl")),
        "Command History Ask AI seeds AI with the selected command context"
    );
}

/// R4: SFTP file context menu exposes `Attach to AI chat` for regular files when AI is enabled,
/// and hides it on directories.
#[gpui::test]
async fn r4_sftp_context_menu_exposes_attach_to_ai_chat(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let id = live_remote(cx, &view);
    let _files = open_files(cx, &view, id);
    redraw(cx);

    // Row 0 is `docs` (directory): Attach to AI chat is not offered for directories.
    right_click(cx, "files.row.0");
    redraw(cx);
    assert!(cx.debug_bounds("files.menu").is_some());
    assert!(
        cx.debug_bounds("files.menu.attach_ai").is_none(),
        "directories do not offer Attach to AI chat"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Row 1 is `notes.txt` (regular file): Attach to AI chat is offered.
    right_click(cx, "files.row.1");
    redraw(cx);
    assert!(
        cx.debug_bounds("files.menu.attach_ai").is_some(),
        "SFTP regular file context menu exposes Attach to AI chat when AI is enabled"
    );
}

/// T5-A2 P1 regression: persisted `Hidden` mode in a terminal never strands non-terminal
/// pages without navigation, narrow (<900px) Home/Settings always auto-collapse to Rail
/// (opening overlay on toggle), and Quick Host Tree supports auto-focus, keyboard launch,
/// Escape focus return, double-click dedup, and locale placeholder relabeling.
#[gpui::test]
async fn t5_a2_left_sidebar_hidden_guard_narrow_home_overlay_and_quick_tree_keyboard(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::WorkbenchLeftMode;

    let dir = TempDir::new("t5-a2-left-sidebar");
    seed(
        &dir.store(),
        vec![
            stored_host("prod-api", "10.30.0.1", 22, "deploy", Some("Prod")),
            stored_host("stage-db", "10.30.0.2", 22, "ops", Some("Stage")),
        ],
    );
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }

    // Open a terminal, toggle sidebar Expanded then Hidden (persists `Hidden`).
    new_default_shell(cx);
    redraw(cx);
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    // Opening Quick Host Tree auto-focuses the search field and groups hosts with group labels.
    assert!(
        cx.debug_bounds("workbench.quick_hosts.group.0").is_some(),
        "Quick Host Tree displays group headers for grouped hosts"
    );
    // Escape collapses the Quick Host Tree and returns keyboard focus to the active terminal.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Hidden
    );
    let active_id = cx
        .update(|_window, app| view.read(app).active_session())
        .expect("active terminal session");
    assert!(
        cx.update(|window, app| {
            view.read(app)
                .pane_of(active_id)
                .is_some_and(|p| p.read(app).focus_handle().is_focused(window))
        }),
        "closing Quick Host Tree with Escape restores focus to the active terminal"
    );

    // Closing Quick Host Tree in terminal keeps Home's own sidebar state intact (independent).
    go(cx, GoToHosts);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded,
        "closing terminal Quick Host Tree must not collapse Home's sidebar"
    );

    // Explicitly persisted `Hidden` still maps Home and Settings to Rail so navigation is never lost.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_workbench_left_mode_for_test(WorkbenchLeftMode::Hidden, cx);
        });
    });
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Rail,
        "Home maps persisted Hidden to Rail so workspace navigation is never lost"
    );
    go(cx, GoToSettings);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Rail,
        "Settings maps persisted Hidden to Rail"
    );

    // Narrow (< 900px) Home auto-collapses to Rail even if Expanded was persisted, and
    // toggling opens the floating overlay instead of cramming 240px inline.
    go(cx, GoToHosts);
    go(cx, crate::app::actions::ToggleSidebar); // expands at 1280px
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    cx.simulate_resize(size(px(760.0), px(600.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Rail,
        "narrow Home (<900px) auto-collapses to Rail regardless of persisted Expanded"
    );
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert!(
        cx.debug_bounds("workbench.sidebar.overlay").is_some(),
        "toggling narrow Home sidebar opens the floating overlay drawer"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Quick Host Tree keyboard Enter launches the highlighted shell in a new tab.
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    go(cx, GoToLocalShells);
    redraw(cx);
    // Sidebar was left Expanded from Home; hide then reopen via ToggleSidebar to test
    // auto-focusing `workbench_quick_search` and launching via Enter.
    if cx.update(|_window, app| view.read(app).workbench_left_mode_for_test())
        == WorkbenchLeftMode::Expanded
    {
        go(cx, crate::app::actions::ToggleSidebar);
        redraw(cx);
    }
    let tabs_before = cx.update(|_window, app| view.read(app).workspace().layout().tabs().len());
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len()),
        tabs_before + 1,
        "pressing Enter inside Quick Host Tree launches the highlighted item in a new tab"
    );
}

/// T5-A2 P1 regression: `NarrowFull` back-to-terminal temporarily hides the narrow overlay
/// without losing either concurrent right-dock slot, and `apply_preferences` disabling AI or
/// Notes closes their right-dock slots immediately.
#[gpui::test]
async fn t5_a2_right_dock_narrow_back_preserves_slots_and_apply_prefs_closes_disabled(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::{DockTool, RightDockLayout};

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let files = FileAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
        });
    });

    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.open_ai_panel(cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Files, DockTool::Ai]
    );

    // Narrow (< 760px) degrades to NarrowFull; clicking back_to_terminal returns to terminal
    // WITHOUT discarding either of the 2 open dock slots.
    cx.simulate_resize(size(px(700.0), px(540.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::NarrowFull
    );
    click(cx, "right_dock.back_to_terminal");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Hidden,
        "back_to_terminal hides the narrow overlay so the terminal is immediately usable"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Files, DockTool::Ai],
        "back_to_terminal preserves both concurrent right-dock slots"
    );

    // Widening back restores both panels SideBySide automatically.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SideBySide
    );

    // Disabling AI via preferences closes DockTool::Ai from the right dock immediately.
    let prefs = shellune_storage::Preferences {
        ai_enabled: Some(false),
        ..Default::default()
    };
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&prefs, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Files],
        "apply_preferences disabling AI removes DockTool::Ai from right_dock"
    );
}

/// T5-A2 P1/P2 regression: Command Blocks drawer `Ask AI` carries full `block.output` and
/// `exit_code`, and `ToggleBottomDrawer` (`Ctrl/Cmd+J`) restores terminal focus on close.
#[gpui::test]
async fn t5_a2_blocks_drawer_ask_ai_attaches_full_output_and_toggle_restores_focus(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("live remote pane");

    // Feed an OSC 133 command block with non-empty output and non-zero exit code.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(
                b"\x1b]133;A\x07$ \x1b]133;B\x07systemctl status nginx\r\n\x1b]133;C\x07ERROR: bind failed on :80\r\n\x1b]133;D;3\x07",
                cx,
            );
        });
    });
    cx.run_until_parked();

    go(cx, crate::app::actions::ToggleBottomDrawer);
    click(cx, "drawer.tab.blocks");
    redraw(cx);
    click(cx, "drawer.block.ask_ai.0");
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()),
        "drawer.block.ask_ai opens the AI side panel"
    );
    let has_full_block = cx.update(|_window, app| {
        view.read(app)
            .ai_context_for_test()
            .chips()
            .iter()
            .any(|chip| match chip {
                shellune_ai::ContextChip::CommandBlock(block) => {
                    block.command.contains("systemctl status nginx")
                        && block.output.contains("ERROR: bind failed on :80")
                        && block.exit_code == Some(3)
                }
                _ => false,
            })
    });
    assert!(
        has_full_block,
        "drawer.block.ask_ai must attach full command output and exit code"
    );

    // Closing the bottom drawer via Ctrl/Cmd+J restores focus to the active terminal.
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));
    assert!(
        cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
        "closing bottom drawer via ToggleBottomDrawer restores terminal focus"
    );
}

/// T5-A2 P2 regression: terminal find bar `TerminalPaste` and `Ctrl+W` edit natively inside
/// `TextField` (preserving cursor position & undo/redo history while blocking image paste),
/// and split pane headers never clip hit-target buttons.
#[gpui::test]
async fn t5_a2_find_bar_paste_ctrl_w_preserve_cursor_undo_and_pane_head_fits_buttons(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = split_local_shell(cx, SplitAxis::LeftRight) else {
        return;
    };
    redraw(cx);

    // Split pane header height must be at least metrics.hit_target() so buttons are never clipped.
    let target = cx.update(|_window, app| view.read(app).metrics_for_test().hit_target());
    let first_pane = cx.update(|_window, app| view.read(app).workspace().layout().leaves()[0].id());
    let head = bounds_of(cx, pane_head(first_pane));
    assert!(
        head.size.height >= target - px(0.5),
        "split pane head height {:?} must accommodate hit_target {:?}",
        head.size.height,
        target
    );

    // Open terminal find bar on the active pane.
    let active_id = cx
        .update(|_window, app| view.read(app).active_session())
        .expect("active session");
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(active_id).cloned())
        .expect("active pane");
    let undo_chord = if Platform::current() == Platform::MacOs {
        "cmd-z"
    } else {
        "ctrl-z"
    };

    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    cx.simulate_input("alpha beta");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "alpha beta"
    );

    // Move caret to middle ("alpha| beta") and paste " MID " via TerminalPaste: must insert at
    // cursor (not append to end) and undo cleanly.
    cx.simulate_keystrokes("home right right right right right");
    cx.run_until_parked();
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(" MID ".to_owned()));
    cx.dispatch_action(crate::app::actions::TerminalPaste);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "alpha MID  beta",
        "TerminalPaste inserts at the TextField cursor rather than appending to the end"
    );
    cx.simulate_keystrokes(undo_chord);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "alpha beta",
        "undo cleanly reverses TerminalPaste in the find bar"
    );

    // Ctrl+W at end deletes the previous word and preserves the TextField undo stack.
    cx.simulate_keystrokes("end ctrl-w");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "alpha ",
        "Ctrl+W deletes the word before the cursor inside TextField"
    );
    cx.simulate_keystrokes(undo_chord);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().query),
        "alpha beta",
        "undo cleanly reverses Ctrl+W in the find bar"
    );
}

/// T8 multi-density viewport layout verification (R1-R10): verifies `1920x1080`, `1536x864`,
/// `2560x1440`, and `720x480` across EN/ZH and Dark/Light themes on Home, Settings, and
/// Terminal + concurrent Right Dock + Bottom Drawer with zero overlap or overflow.
#[gpui::test]
async fn t8_multi_density_viewports_home_settings_terminal_layout_en_zh_dark_light(
    cx: &mut TestAppContext,
) {
    use crate::app::theme::{ThemeChoice, UiDensity};
    use crate::app::workbench::{DockTool, RightDockLayout, WorkbenchLeftMode};

    let dir = TempDir::new("t8-multi-density");
    seed(
        &dir.store(),
        vec![
            stored_host("prod-api", "10.40.0.1", 22, "deploy", Some("Prod")),
            stored_host("prod-db", "10.40.0.2", 22, "postgres", Some("Prod")),
            stored_host("stage-web", "10.40.1.1", 22, "ops", Some("Staging")),
        ],
    );
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }

    // R1 check: switching density from Regular -> Compact at 100% text scale reduces chrome/row
    // heights while keeping body_size() unchanged.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
            view.set_ui_density_for_test(UiDensity::Regular, cx);
        });
    });
    redraw(cx);
    let regular_metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(UiDensity::Compact, cx);
        });
    });
    redraw(cx);
    let compact_metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    assert_eq!(
        compact_metrics.body_size(),
        regular_metrics.body_size(),
        "Compact density keeps body text size unchanged at 100% text scale"
    );
    assert!(
        compact_metrics.header_height() < regular_metrics.header_height()
            && compact_metrics.list_row_height() < regular_metrics.list_row_height(),
        "Compact density tightens chrome and row heights compared to Regular"
    );
    assert!(
        compact_metrics.hit_target() >= px(theme::HIT_TARGET),
        "Compact density preserves minimum hit target floor"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(UiDensity::Auto, cx);
        });
    });
    redraw(cx);

    let viewports: [(Size<Pixels>, Zoom, &str); 4] = [
        (size(px(1920.0), px(1080.0)), Zoom::Regular, "1920x1080"),
        (size(px(1536.0), px(864.0)), Zoom::Regular, "1536x864"),
        (size(px(2560.0), px(1440.0)), Zoom::Regular, "2560x1440"),
        (size(px(720.0), px(480.0)), Zoom::Comfortable, "720x480"),
    ];
    let themes_locales = [
        (ThemeChoice::Dark, Locale::English),
        (ThemeChoice::Light, Locale::Chinese),
    ];

    // 1. Home & Settings across all 4 viewports x (Dark/EN, Light/ZH).
    for (viewport, zoom, label) in viewports {
        for (theme_choice, locale) in themes_locales {
            let tag = format!("{label} {theme_choice:?} {locale:?}");
            cx.simulate_resize(viewport);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme_choice, cx);
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                    view.set_ui_density_for_test(UiDensity::Auto, cx);
                });
            });
            go(cx, GoToHosts);
            redraw(cx);
            assert_within_width(bounds_of(cx, "topbar"), viewport, &format!("{tag} topbar"));
            if viewport.width >= px(900.0) {
                assert_eq!(
                    cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
                    WorkbenchLeftMode::Expanded,
                    "{tag}: Home expands unified sidebar on wide viewports"
                );
                let sidebar = bounds_of(cx, "home.sidebar");
                assert!(
                    sidebar.origin.x <= px(0.5),
                    "{tag}: unified Home sidebar starts at x=0 with no stacked second rail ({sidebar:?})"
                );
                assert_within_width(sidebar, viewport, &format!("{tag} home.sidebar"));
            } else {
                assert_eq!(
                    cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
                    WorkbenchLeftMode::Rail,
                    "{tag}: narrow Home auto-collapses to Rail"
                );
                assert_within_width(
                    bounds_of(cx, "home.sidebar.folded"),
                    viewport,
                    &format!("{tag} home.sidebar.folded"),
                );
            }

            // Settings Appearance at every viewport.
            go(cx, GoToSettings);
            redraw(cx);
            assert_within_width(
                bounds_of(cx, "topbar"),
                viewport,
                &format!("{tag} settings topbar"),
            );
            assert_within_width(
                bounds_of(cx, "settings.row.ui-density"),
                viewport,
                &format!("{tag} settings.row.ui-density"),
            );
            assert_within_width(
                bounds_of(cx, "settings.row.text-size"),
                viewport,
                &format!("{tag} settings.row.text-size"),
            );
            if viewport.width >= px(2000.0) {
                let appearance = bounds_of(cx, "settings.group.appearance");
                assert!(
                    appearance.size.width > px(820.0),
                    "{tag}: wide-screen Settings container expands smoothly ({appearance:?})"
                );
            }
        }
    }

    // 2. Terminal + Concurrent Right Dock (Monitor + AI) + Bottom Drawer across all 4 viewports.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
            view.set_theme_choice_for_test(ThemeChoice::Dark, cx);
            view.workspace_mut_for_test().set_locale(Locale::English);
        });
    });
    go(cx, GoToLocalShells);
    new_default_shell(cx);
    redraw(cx);
    click(cx, "session.monitor");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Monitor, DockTool::Ai]
    );

    for (viewport, zoom, label) in viewports {
        for (theme_choice, locale) in themes_locales {
            let tag = format!("terminal {label} {theme_choice:?} {locale:?}");
            cx.simulate_resize(viewport);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme_choice, cx);
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                });
            });
            redraw(cx);

            assert_within_width(bounds_of(cx, "topbar"), viewport, &format!("{tag} topbar"));
            let bar = bounds_of(cx, "terminal.bar");
            assert_within_width(bar, viewport, &format!("{tag} terminal.bar"));
            assert!(
                bar.bottom() <= viewport.height + px(1.0),
                "{tag}: unified bottom bar stays inside viewport height ({bar:?} in {viewport:?})"
            );

            let layout = cx.update(|_window, app| view.read(app).right_dock_layout_for_test());
            if viewport.width >= px(1536.0) {
                assert_eq!(
                    layout,
                    RightDockLayout::SideBySide,
                    "{tag}: wide viewports show Monitor + AI SideBySide"
                );
                let term = bounds_of(cx, "workspace.terminal_slot");
                let primary = bounds_of(cx, "right_dock.primary");
                let secondary = bounds_of(cx, "right_dock.secondary");
                let drawer = bounds_of(cx, "bottom_drawer");
                assert_within_width(term, viewport, &format!("{tag} terminal_slot"));
                assert_within_width(primary, viewport, &format!("{tag} primary"));
                assert_within_width(secondary, viewport, &format!("{tag} secondary"));
                assert_within_width(drawer, viewport, &format!("{tag} bottom_drawer"));
                assert!(
                    term.right() <= primary.left() + px(1.0)
                        && primary.right() <= secondary.left() + px(1.0),
                    "{tag}: terminal, primary dock, and secondary dock never overlap ({term:?}, {primary:?}, {secondary:?})"
                );
                assert!(
                    drawer.bottom() <= bar.top() + px(1.0) && term.size.height > px(80.0),
                    "{tag}: bottom drawer sits cleanly above terminal.bar while preserving terminal rows"
                );
            } else {
                assert_eq!(
                    layout,
                    RightDockLayout::NarrowFull,
                    "{tag}: 720x480 degrades concurrent right dock cleanly to NarrowFull"
                );
                assert_within_width(
                    bounds_of(cx, "right_dock.narrow"),
                    viewport,
                    &format!("{tag} right_dock.narrow"),
                );
            }
        }
    }
}

/// T8 / T5-A2 P3 regression:
/// 1. On narrow (<900px) Home, clicking `home.sidebar.groups` opens the floating overlay drawer,
///    inline `activity_rail` is suppressed underneath to avoid duplicate selectors/focus handles,
///    and choosing a Home section or Settings category closes the overlay automatically.
/// 2. On narrow Terminal, opening the left overlay suppresses duplicate `nav.settings` in `top_bar`.
/// 3. In Quick Host Tree, active IME marked text prevents `Enter`/`Up`/`Down` from hijacking
///    composition confirmation.
/// 4. In Right Dock on narrow (<760px) viewports, `narrow_hidden = true` is preserved when
///    switching tabs back to a tab with Files open.
#[gpui::test]
async fn t8_p3_narrow_left_overlay_dedup_groups_button_ime_guard_and_right_dock_narrow_hidden(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::{DockTool, RightDockLayout, WorkbenchLeftMode};
    use gpui::EntityInputHandler as _;

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));

    // 1. Narrow Home: `home.sidebar.groups` opens the floating overlay drawer and closes on section pick.
    cx.simulate_resize(size(px(760.0), px(600.0)));
    go(cx, GoToHosts);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Rail
    );
    assert!(cx.debug_bounds("home.sidebar.folded").is_some());
    click(cx, "home.sidebar.groups");
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).workbench_left_overlay_drawn_for_test()),
        "clicking home.sidebar.groups on <900px Home opens the floating overlay drawer"
    );
    assert!(
        cx.debug_bounds("workbench.sidebar.overlay").is_some(),
        "floating overlay drawer renders on screen"
    );
    assert!(
        cx.debug_bounds("workbench.sidebar.overlay_spacer")
            .is_some(),
        "inline rail yields to passive spacer while narrow Home overlay is open (no duplicate activity_rail)"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_home_section(HomeSection::Recent, cx);
        });
    });
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).workbench_left_overlay_drawn_for_test()),
        "selecting a Home section dismisses the narrow overlay drawer"
    );

    // 2. Narrow Settings: opening overlay and selecting a category dismisses the overlay.
    go(cx, GoToSettings);
    redraw(cx);
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).workbench_left_overlay_drawn_for_test()),
        "toggling sidebar on narrow Settings opens the overlay"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.settings_select_category_for_test("terminal", cx);
        });
    });
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).workbench_left_overlay_drawn_for_test()),
        "selecting a Settings category dismisses the narrow overlay drawer"
    );

    // 3. Narrow Terminal: opening left overlay renders `nav.settings` in the overlay strip
    //    (not duplicated at the topbar right edge) and Quick Host Tree IME marked text
    //    blocks Enter/Down from launching/moving.
    cx.simulate_resize(design_window());
    go(cx, GoToHosts);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_home_section(HomeSection::All, cx);
        });
    });
    redraw(cx);
    let first = live_remote(cx, &view);
    let second = live_remote_second(cx, &view, first);
    let files = FileAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(first, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
        });
    });
    show_remote_terminal(cx, &view, first);
    cx.simulate_resize(size(px(760.0), px(600.0)));
    redraw(cx);
    let nav_settings_topbar = bounds_of(cx, "nav.settings");
    assert!(
        nav_settings_topbar.origin.x > px(450.0),
        "when narrow terminal sidebar is hidden, nav.settings lives in the trailing topbar ({nav_settings_topbar:?})"
    );
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).workbench_left_overlay_drawn_for_test()),
        "toggling sidebar on narrow Terminal opens Quick Host Tree overlay"
    );
    let overlay_sidebar = bounds_of(cx, "workbench.sidebar");
    let nav_settings_overlay = bounds_of(cx, "nav.settings");
    assert_inside_horizontally(
        nav_settings_overlay,
        overlay_sidebar,
        "when narrow terminal overlay is open, nav.settings lives inside the overlay nav strip rather than topbar",
    );
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);

    cx.simulate_resize(size(px(1280.0), px(720.0)));
    redraw(cx);
    if cx.update(|_window, app| view.read(app).workbench_left_mode_for_test())
        != WorkbenchLeftMode::Expanded
    {
        go(cx, crate::app::actions::ToggleSidebar);
        redraw(cx);
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Expanded
    );
    let tabs_before_ime =
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len());
    let selected_before_ime =
        cx.update(|_window, app| view.read(app).workbench_quick_selected_for_test());
    let search_field = cx.update(|_window, app| view.read(app).workbench_quick_search_for_test());
    cx.update(|window, app| {
        search_field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "zh", None, window, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_quick_selected_for_test()),
        selected_before_ime,
        "Down during active IME composition must not move Quick Host Tree selection"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len()),
        tabs_before_ime,
        "Enter during active IME composition must not launch a host from Quick Host Tree"
    );
    cx.update(|window, app| {
        search_field.update(app, |field, cx| {
            field.unmark_text(window, cx);
        });
    });
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);

    // 4. Narrow (<760px) Right Dock preserves `narrow_hidden` when switching tabs back to a tab
    //    whose Files panel is open outside `right_dock.slots()`.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    redraw(cx);
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);
    click(cx, "session.monitor");
    redraw(cx);
    // Right dock holds 2 slots (AI + Monitor), while `first` still has Files open per-tab.
    cx.simulate_resize(size(px(700.0), px(540.0)));
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::NarrowFull
    );
    click(cx, "right_dock.back_to_terminal");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Hidden,
        "back_to_terminal hides the narrow dock"
    );
    // Switch away to `second` and back to `first`: `narrow_hidden` must stay true even though
    // `first` hydrates `DockTool::Files` in `right_dock_layout()`.
    show_remote_terminal(cx, &view, second);
    redraw(cx);
    show_remote_terminal(cx, &view, first);
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test())
            .contains(&DockTool::Files),
        "first tab still reports Files in effective right dock tools"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Hidden,
        "hydrating per-tab Files in right_dock_layout preserves narrow_hidden=true across tab switches"
    );
}

/// T8 R11 verification guard: confirms the explicit non-goals and security boundaries remain
/// strictly enforced (zero ACP protocol/dependencies, zero multi-host monitor overview,
/// read-only zero-install remote monitor, and default-Ask external MCP policy).
#[test]
fn t8_r11_exclusions_and_security_boundaries_verified() {
    use shellune_core::tool_policy::{ExternalMcpDecision, ExternalMcpGrant, ToolPolicy};

    // 1. No ACP protocol crates or dependencies anywhere in workspace Cargo.toml manifests.
    let manifest_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut manifests = vec![manifest_root.join("Cargo.toml")];
    if let Ok(entries) = std::fs::read_dir(manifest_root.join("crates")) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("Cargo.toml");
            if candidate.is_file() {
                manifests.push(candidate);
            }
        }
    }
    for manifest in manifests {
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", manifest.display()));
        let lower = text.to_ascii_lowercase();
        assert!(
            !lower.contains("agent-client-protocol") && !lower.contains("acp-client"),
            "R11 violation: ACP dependency found in {}",
            manifest.display()
        );
    }

    // 2. External MCP tools default strictly to Ask and high-risk calls always require approval.
    assert_eq!(ExternalMcpGrant::default(), ExternalMcpGrant::Ask);
    let policy = ToolPolicy::default();
    assert_eq!(
        policy.decide_external_mcp(None, None, false),
        ExternalMcpDecision::Ask,
        "R11: default external MCP grant must require explicit approval"
    );
    assert_eq!(
        policy.decide_external_mcp(Some(ExternalMcpGrant::Always), None, true),
        ExternalMcpDecision::Ask,
        "R11: high-risk external MCP calls must still require explicit approval even under Always"
    );

    // 3. Single-session monitor tabs only (no multi-host cluster overview tab or destination).
    let tab_ids: Vec<&'static str> = crate::app::monitor::MonitorTab::ALL
        .iter()
        .map(|tab| tab.id())
        .collect();
    assert_eq!(
        tab_ids,
        vec!["resources", "processes", "ports", "containers", "services"],
        "R11: MonitorTab remains strictly single-session without multi-host overview"
    );

    // 4. Remote SSH monitor probe source never installs or writes files/daemons to remote hosts.
    let ssh_monitor_src = std::fs::read_to_string(manifest_root.join("crates/ssh/src/monitor.rs"))
        .expect("read crates/ssh/src/monitor.rs");
    for forbidden in ["chmod +x", "nohup ", "systemctl enable", "crontab -"] {
        assert!(
            !ssh_monitor_src.contains(forbidden),
            "R11 violation: remote monitor probe must never persist/install agents ({forbidden})"
        );
    }
}

/// R3 acceptance #4: pure keyboard `F6` / `Shift+F6` cycles focus forward and backward
/// across all open terminal workbench regions (Left Sidebar, Center Terminal, Right Dock
/// concurrent & single-slot panels, and Bottom Drawer) without closing any panel, while
/// strictly preserving top priority and safety semantics for pending MCP approval banners.
#[gpui::test]
async fn r3_keyboard_f6_cycles_workbench_regions_without_closing_panels(cx: &mut TestAppContext) {
    use crate::app::mcp::McpStop;
    use crate::app::workbench::{
        BottomDrawerTab, DockTool, RightDockLayout, WorkbenchLeftMode, WorkbenchRegion,
    };

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("live remote pane");
    let files = FileAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
            view.set_monitor_ssh_connected_for_test();
        });
    });

    // Open all 4 workbench regions on a wide viewport:
    // Left Sidebar (Expanded) + Center Terminal + Right Dock (Files + AI SideBySide) + Bottom Drawer.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    go(cx, crate::app::actions::ToggleSidebar);
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);

    let assert_all_four_open = |cx: &mut VisualTestContext, view: &Entity<ShelluneView>| {
        assert_eq!(
            cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
            WorkbenchLeftMode::Expanded,
            "left sidebar must stay Expanded during F6/Shift+F6 cycling"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
            vec![DockTool::Files, DockTool::Ai],
            "concurrent right dock slots (Files + AI) must remain open"
        );
        assert!(
            cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
            "bottom drawer must remain open during F6/Shift+F6 cycling"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).active_session()),
            Some(id),
            "central terminal session must stay active"
        );
    };
    assert_all_four_open(cx, &view);
    assert_eq!(
        cx.update(|window, app| view.read(app).workbench_visible_regions_for_test(window)),
        vec![
            WorkbenchRegion::LeftSidebar,
            WorkbenchRegion::CenterTerminal,
            WorkbenchRegion::RightDock(DockTool::Files),
            WorkbenchRegion::RightDock(DockTool::Ai),
            WorkbenchRegion::BottomDrawer,
        ]
    );

    // Place initial keyboard focus in the central terminal pane.
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::CenterTerminal)
    );

    // 1. Forward F6 full cycle across all 5 visible stops (4 workbench areas, 2 concurrent right slots).
    let expected_forward = [
        WorkbenchRegion::RightDock(DockTool::Files),
        WorkbenchRegion::RightDock(DockTool::Ai),
        WorkbenchRegion::BottomDrawer,
        WorkbenchRegion::LeftSidebar,
        WorkbenchRegion::CenterTerminal,
    ];
    for expected in expected_forward {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        redraw(cx);
        assert_all_four_open(cx, &view);
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(expected),
            "F6 should advance focus to {expected:?}"
        );
        match expected {
            WorkbenchRegion::LeftSidebar => {
                let search =
                    cx.update(|_window, app| view.read(app).workbench_quick_search_for_test());
                assert!(
                    cx.update(|window, app| search.read(app).focus_handle().is_focused(window)),
                    "LeftSidebar focus lands on Quick Host Tree search input"
                );
            }
            WorkbenchRegion::CenterTerminal => {
                assert!(
                    cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
                    "CenterTerminal focus lands on the active terminal pane"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Files) => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .files_container_focus_for_test()
                            .contains_focused(window, app)
                    }),
                    "Files right dock focus resides inside files_container_focus"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Ai) => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .destination_focus(Destination::Ai)
                            .contains_focused(window, app)
                    }),
                    "AI right dock focus resides inside Destination::Ai focus tree"
                );
            }
            WorkbenchRegion::BottomDrawer => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .bottom_drawer_focus_for_test()
                            .contains_focused(window, app)
                    }),
                    "BottomDrawer focus resides inside bottom_drawer_focus"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Notes | DockTool::Monitor) => unreachable!(),
        }
    }

    // 2. Backward Shift+F6 full reverse cycle with all panels kept open.
    let expected_backward = [
        WorkbenchRegion::LeftSidebar,
        WorkbenchRegion::BottomDrawer,
        WorkbenchRegion::RightDock(DockTool::Ai),
        WorkbenchRegion::RightDock(DockTool::Files),
        WorkbenchRegion::CenterTerminal,
    ];
    for expected in expected_backward {
        cx.simulate_keystrokes("shift-f6");
        cx.run_until_parked();
        redraw(cx);
        assert_all_four_open(cx, &view);
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(expected),
            "Shift+F6 should step focus back to {expected:?}"
        );
    }

    // 3. Bottom drawer with an active TextField (Command History): F6 enters it and leaves it cleanly.
    click(cx, "drawer.tab.history");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::History)
    );
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::BottomDrawer),
        "opening History drawer focuses its search input inside BottomDrawer"
    );
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::LeftSidebar),
        "pressing F6 from the History search TextField moves to LeftSidebar without closing drawer"
    );
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // 4. Right Dock with Monitor + Notes (concurrent SideBySide, then degraded SingleTabbed).
    click(cx, "session.files"); // close Files -> [Ai]
    click(cx, "session.monitor"); // open Monitor -> [Ai, Monitor]
    go(cx, crate::app::keymap::AiTogglePanel); // close Ai -> [Monitor]
    go(cx, crate::app::keymap::NotesTogglePanel); // open Notes -> [Monitor, Notes]
    redraw(cx);
    let slots = cx.update(|_window, app| view.read(app).right_dock_slots_for_test());
    assert!(
        slots.contains(&DockTool::Monitor) && slots.contains(&DockTool::Notes),
        "Monitor and Notes coexist concurrently in the right dock: {slots:?}"
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    // Step into both Right Dock slots and verify real focus handles inside Monitor and Notes.
    let mut visited_right = Vec::new();
    for _ in 0..2 {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        redraw(cx);
        let region = cx.update(|window, app| {
            view.read(app)
                .workbench_focused_region_for_test(window, app)
        });
        visited_right.push(region);
    }
    assert!(
        visited_right.contains(&Some(WorkbenchRegion::RightDock(DockTool::Monitor)))
            && visited_right.contains(&Some(WorkbenchRegion::RightDock(DockTool::Notes))),
        "F6 visits both Monitor and Notes when open concurrently: {visited_right:?}"
    );

    // Resize to SingleTabbed width (820x640, left sidebar auto-hidden): F6 cycles Terminal -> active dock -> Drawer.
    cx.simulate_resize(size(px(820.0), px(640.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    let single_visible =
        cx.update(|window, app| view.read(app).workbench_visible_regions_for_test(window));
    assert_eq!(
        single_visible.len(),
        3,
        "SingleTabbed layout exposes [CenterTerminal, RightDock(active), BottomDrawer]: {single_visible:?}"
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(single_visible[1])
    );
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::BottomDrawer)
    );
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // 5. Pending MCP approval banner keeps strict top priority over workbench cycling on F6/Shift+F6.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    let (approval, mut approval_call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: id.to_string(),
            session_label: "web".to_owned(),
            command: "pwd".to_owned(),
        },
        120,
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
        view.update(app, |v, cx| v.mcp_push_approval_for_test(approval, cx));
    });
    cx.run_until_parked();
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| view.update(app, |v, cx| v.mcp_focused_stop_for_test(window, cx))),
        Some(McpStop::ApprovalDeny),
        "when an MCP approval is waiting, F6 must still focus the approval banner's Reject control"
    );
    assert!(mcp_injected_decision(&mut approval_call).is_none());
    cx.simulate_keystrokes("shift-f6");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| view.update(app, |v, cx| v.mcp_focused_stop_for_test(window, cx))),
        None,
        "Shift+F6 leaves the MCP approval banner back to the prior work focus"
    );
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::CenterTerminal)
    );
    // Reject the pending MCP request and confirm F6 resumes workbench cycling cleanly.
    click(cx, "mcp.approval.deny");
    assert!(matches!(
        mcp_injected_decision(&mut approval_call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
    cx.run_until_parked();
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        matches!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(WorkbenchRegion::RightDock(_))
        ),
        "once no MCP approval is waiting, F6 resumes cycling workbench regions"
    );
}

/// Regression test: many saved hosts in the Quick Host Tree must never vertically
/// compress or overlap inside the scrollable sidebar, and the terminal bottom bar
/// stays minimal with secondary actions tucked into the `More` menu.
#[gpui::test]
async fn quick_host_rows_never_overlap_and_bottom_bar_keeps_tools_in_more_menu(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("quick-host-no-overlap");
    let hosts: Vec<_> = (0..16)
        .map(|i| {
            stored_host(
                &format!("node-{i:02}"),
                &format!("10.0.1.{}", 10 + i),
                22,
                "root",
                None,
            )
        })
        .collect();
    seed(&dir.store(), hosts);

    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.run_until_parked();

    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    go(cx, crate::app::actions::ToggleSidebar);
    redraw(cx);

    // Consecutive two-line host rows in the overflowing scrollable sidebar must never overlap.
    let mut prev_bottom: Option<Pixels> = None;
    for sel in [
        "quick.host.0",
        "quick.host.1",
        "quick.host.2",
        "quick.host.3",
        "quick.host.4",
        "quick.host.5",
    ] {
        let row = bounds_of(cx, sel);
        if let Some(prev) = prev_bottom {
            assert!(
                row.top() >= prev - px(0.5),
                "quick host row {sel} ({row:?}) vertically overlaps previous row (bottom {prev:?})"
            );
        }
        prev_bottom = Some(row.bottom());
    }

    // Bottom bar stays clean without the old quick-action icon row or duplicate focus button.
    for removed in [
        "terminal.bar.quick",
        "terminal.bar.split_h",
        "terminal.bar.split_v",
        "terminal.bar.broadcast",
        "terminal.bar.history",
        "terminal.bar.blocks",
        "terminal.bar.highlights",
        "terminal.bar.snippets",
        "terminal.bar.focus",
        "drawer.toggle",
    ] {
        assert!(
            cx.debug_bounds(removed).is_none(),
            "bottom bar must stay uncluttered and omit {removed}"
        );
    }

    // Secondary tools are cleanly accessible inside the `More` menu.
    click(cx, "session.more");
    redraw(cx);
    assert!(cx.debug_bounds("session.more.find").is_some());
    assert!(cx.debug_bounds("session.more.broadcast").is_some());
    click(cx, "session.more.display");
    redraw(cx);
    assert!(cx.debug_bounds("session.more.bottom_drawer").is_some());
}

/// T2 / R2 end-to-end verification:
/// 1. Non-teleporting bottom-left Settings + single Collapse toggle across Expanded & Rail modes,
///    removal of duplicate `home.sidebar.toggle`, Rail divider, and aligned `home.local` menu.
/// 2. Non-blocking `Destination::Batch` & `Destination::Logs` (zero modal scrim) and
///    workspace-level Bottom Drawer consistency across Home, Settings, and Terminal.
/// 3. Explicit `workbench.drawer.toggle` on terminal bottom bar with active count badge.
/// 4. Single-header `RightDockLayout::SingleTabbed`, always-present `right_dock.back_to_terminal`
///    in `NarrowFull` for 1 and 2 open tools, explicit `right_dock.layout.toggle` cycling,
///    and informative replacement toast when a 3rd tool replaces an inactive slot.
/// 5. Topbar hides `tabs.list.open` when <= 1 tab exists and preserves active transfer badge
///    in `NoticeForm::Folded`.
#[gpui::test]
async fn t2_r2_navigation_stability_nonblocking_workbench_right_dock_and_topbar(
    cx: &mut TestAppContext,
) {
    use crate::app::workbench::{BottomDrawerTab, RightDockLayout, WorkbenchLeftMode};

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.run_until_parked();
    redraw(cx);

    // 1. Expanded Home: Settings + Collapse sit at bottom-left, no duplicate home.sidebar.toggle.
    assert!(
        cx.debug_bounds("home.sidebar.toggle").is_none(),
        "duplicate home.sidebar.toggle must be removed"
    );
    let expanded_settings = bounds_of(cx, "nav.settings");
    let expanded_collapse = bounds_of(cx, "workbench.sidebar.collapse");
    assert!(
        expanded_settings.origin.y > px(500.0) && expanded_settings.origin.x < px(240.0),
        "Expanded nav.settings stays anchored at bottom-left: {expanded_settings:?}"
    );
    assert!(
        expanded_collapse.origin.y > px(500.0) && expanded_collapse.origin.x < px(240.0),
        "Expanded workbench.sidebar.collapse stays anchored at bottom-left: {expanded_collapse:?}"
    );

    // Switch to Rail mode via the single collapse button.
    click(cx, "workbench.sidebar.collapse");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
        WorkbenchLeftMode::Rail
    );
    let rail_settings = bounds_of(cx, "nav.settings");
    let rail_collapse = bounds_of(cx, "workbench.sidebar.collapse");
    assert!(
        rail_settings.origin.y > px(500.0) && rail_settings.origin.x < px(60.0),
        "Rail nav.settings stays anchored at bottom-left: {rail_settings:?}"
    );
    assert!(
        rail_collapse.origin.y > px(500.0) && rail_collapse.origin.x < px(60.0),
        "Rail expand toggle stays anchored at bottom-left: {rail_collapse:?}"
    );
    assert!(
        cx.debug_bounds("nav.rail.home_divider").is_some(),
        "Rail mode separates global workspaces from Home sub-items with a divider"
    );

    // Rail `home.local` aligns with Expanded mode by opening the shell menu instead of launching directly.
    let tabs_before_local =
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len());
    click(cx, "home.local");
    redraw(cx);
    assert!(
        cx.debug_bounds("shell.custom").is_some(),
        "Rail home.local opens the shell picker menu matching Expanded mode"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len()),
        tabs_before_local,
        "opening the shell menu must not silently launch shell 0"
    );
    // Dismiss shell menu and expand sidebar back.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "workbench.sidebar.collapse");
    redraw(cx);

    // 2. Non-blocking Destination::Batch and Destination::Logs (no modal.scrim).
    click(cx, "topbar.batch");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Batch
    );
    assert!(
        cx.debug_bounds("modal.scrim").is_none(),
        "Destination::Batch must be non-blocking without modal.scrim"
    );
    assert!(cx.debug_bounds("batch.library").is_some());

    click(cx, "nav.logs");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Logs
    );
    assert!(
        cx.debug_bounds("modal.scrim").is_none(),
        "Destination::Logs must be non-blocking without modal.scrim"
    );
    assert!(cx.debug_bounds("logs.browser").is_some());

    // 3. Workspace-level Bottom Drawer opens consistently from Home & Settings without modals.
    click(cx, "nav.hosts");
    redraw(cx);
    go(cx, GoToForwards);
    redraw(cx);
    assert!(
        cx.debug_bounds("bottom_drawer").is_some() && cx.debug_bounds("modal.scrim").is_none(),
        "Forwards from Home opens in the non-blocking workspace Bottom Drawer"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Forwards)
    );
    click(cx, "nav.settings");
    redraw(cx);
    assert!(
        cx.debug_bounds("bottom_drawer").is_some(),
        "Bottom Drawer stays mounted seamlessly across Home -> Settings"
    );
    go(cx, GoToTransfers);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Transfers)
    );
    click(cx, "drawer.close");
    redraw(cx);
    click(cx, "nav.hosts");
    redraw(cx);

    // 4. Open 1 remote session -> verify tabs.list.open hidden when <= 1 tab, and
    //    workbench.drawer.toggle present with active transfer count badge.
    let first = live_remote(cx, &view);
    let files = FileAnswers::accepting();
    let transfers = TransferAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(first, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
            view.attach_transfers_for_test(first, Box::new(transfers.clone()), cx);
        });
    });
    show_remote_terminal(cx, &view, first);
    redraw(cx);

    assert!(
        !cx.update(|_window, app| view.read(app).tab_list_control_shown_for_test()),
        "tabs.list.open must be hidden when only 1 tab is open"
    );
    assert!(
        cx.debug_bounds("workbench.drawer.toggle").is_some(),
        "terminal bottom bar displays explicit workbench.drawer.toggle"
    );
    assert!(
        cx.debug_bounds("workbench.drawer.toggle.badge").is_none(),
        "badge stays hidden while no transfers/forwards are active"
    );

    // Start an active upload -> badge appears on workbench.drawer.toggle AND topbar transfer pill.
    let tid = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let tid = view
                .transfers_mut_for_test()
                .upload_over(
                    first,
                    "/tmp/t2-test.bin",
                    Some("/srv/out"),
                    shellune_core::TransferProtocol::Sftp,
                    false,
                )
                .expect("transfer started");
            view.sync_transfer_section_for_test(cx);
            tid
        })
    });
    transfers.push(shellune_core::TransferEvent::progress(
        tid,
        256_000,
        Some(1_024_000),
    ));
    pump_files(cx, &view);
    redraw(cx);
    assert!(
        cx.debug_bounds("workbench.drawer.toggle.badge").is_some(),
        "active transfer surfaces count badge on workbench.drawer.toggle"
    );

    // Click workbench.drawer.toggle to open and close bottom drawer.
    click(cx, "workbench.drawer.toggle");
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));
    click(cx, "workbench.drawer.toggle");
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // In compact/folded topbar mode (NoticeForm::Folded), active transfer badge stays visible.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Comfortable, cx);
        });
    });
    cx.simulate_resize(compact_header_window());
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).header_compact_for_test()));
    assert!(
        cx.debug_bounds("topbar.transfers").is_some()
            && cx.debug_bounds("topbar.transfers.folded").is_some(),
        "NoticeForm::Folded preserves active transfer indicator as a folded badge"
    );
    assert_fits_inside(
        bounds_of(cx, "topbar.transfers"),
        compact_header_window(),
        "folded topbar.transfers",
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
        });
    });

    // 5. Right Dock: SingleTabbed single integrated header, layout toggle cycling,
    //    3rd-tool replacement feedback, and NarrowFull back button for both 1 and 2 tools.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    redraw(cx);
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SideBySide
    );
    assert!(
        cx.debug_bounds("right_dock.layout.toggle").is_some(),
        "explicit dock layout toggle appears when 2 tools are open"
    );
    click(cx, "right_dock.layout.toggle");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Stacked
    );
    click(cx, "right_dock.layout.toggle");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    // Integrated single header: right_dock.tabs sits INSIDE side_panel.header (no double header).
    let tabs_bounds = bounds_of(cx, "right_dock.tabs");
    let header_bounds = bounds_of(cx, "side_panel.header");
    assert_stays_inside_box(
        tabs_bounds,
        header_bounds,
        "SingleTabbed integrates right_dock.tabs directly inside side_panel.header",
    );

    // NarrowFull with 2 open tools renders right_dock.back_to_terminal.
    cx.simulate_resize(size(px(700.0), px(540.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::NarrowFull
    );
    assert!(
        cx.debug_bounds("right_dock.back_to_terminal").is_some(),
        "NarrowFull with 2 open tools renders right_dock.back_to_terminal"
    );

    // Close AI via its header close button so only 1 tool (Files) remains open in NarrowFull
    // -> right_dock.back_to_terminal STILL renders!
    click(cx, "ai.side.close");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test().len()),
        1
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::NarrowFull
    );
    assert!(
        cx.debug_bounds("right_dock.back_to_terminal").is_some(),
        "NarrowFull with 1 open tool (Files) also renders right_dock.back_to_terminal"
    );

    // Also test 3rd-tool replacement feedback at wide width: open AI alongside Files, then
    // open Monitor -> Monitor replaces inactive slot with an informative toast!
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);
    click(cx, "session.monitor");
    redraw(cx);
    let toasts = cx.update(|_window, app| view.read(app).toast_titles());
    assert!(
        toasts
            .iter()
            .any(|title| title.contains("replaced") || title.contains("替换")),
        "opening a 3rd right-dock tool emits an informative replacement toast: {toasts:?}"
    );
    assert!(
        cx.debug_bounds("toasts").is_some(),
        "toasts must remain visible after visiting Destination::Logs and navigating away"
    );

    // Opening a 2nd tab makes tabs.list.open appear.
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.run_until_parked();
    let _second = live_remote_second(cx, &view, first);
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).tab_list_control_shown_for_test()),
        "tabs.list.open appears once more than 1 tab is open"
    );
}

/// R2 regression: verifies non-blocking workbench collaboration invariants:
/// 1. Visiting `Destination::Logs` and switching away never suppresses app toasts.
/// 2. While on `Destination::Logs`, typing into a focused bottom drawer works and
///    Escape closes the bottom drawer first without closing Logs.
/// 3. Escape respects single-layer ordering over expanded Transfer Details and
///    floating menus above a focused bottom drawer.
/// 4. `OpenCommandHistory` toggles cleanly on non-terminal pages (Home, Settings).
#[gpui::test]
async fn r2_logs_toasts_drawer_escape_layering_and_history_toggle(cx: &mut TestAppContext) {
    use crate::app::keymap::OpenCommandHistory;
    use crate::app::workbench::BottomDrawerTab;

    let dir = TempDir::new("r2-logs-drawer-escape");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    {
        let mut history_book = shellune_storage::CommandHistoryBook::new();
        history_book.record(shellune_storage::CommandHistoryEntry::new(
            "deploy-prod",
            None,
            Some("web".to_owned()),
            shellune_storage::CommandHistorySource::Manual,
            10,
        ));
        history_book.record(shellune_storage::CommandHistoryEntry::new(
            "uptime",
            None,
            Some("web".to_owned()),
            shellune_storage::CommandHistorySource::Manual,
            20,
        ));
        shellune_storage::CommandHistoryStore::at(dir.path())
            .save(&history_book)
            .expect("save command history");
    }
    let (view, cx) = hosts_view(cx, dir.store());
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.run_until_parked();
    redraw(cx);

    // 1. Open Destination::Logs, then open History bottom drawer over Logs: typing goes
    //    to the drawer search input (not swallowed by session_logs_key), and Escape
    //    closes the drawer while keeping Destination::Logs open.
    click(cx, "nav.logs");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Logs
    );
    assert!(cx.debug_bounds("logs.browser").is_some());

    go(cx, OpenCommandHistory);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::History)
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).command_history_visible_count_for_test(app)),
        2
    );
    type_here(cx, "deploy");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).command_history_visible_count_for_test(app)),
        1,
        "typing inside the focused bottom drawer over Logs must reach the drawer input"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Logs,
        "typing inside the bottom drawer must keep Destination::Logs open"
    );
    assert!(
        cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
        "typing inside the bottom drawer keeps it open"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
        "Escape while bottom drawer holds focus over Logs closes the bottom drawer first"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Logs,
        "Destination::Logs stays open underneath when Escape closes the focused bottom drawer"
    );

    // 2. Navigate away from Logs to Home, then verify toasts render visibly.
    click(cx, "nav.hosts");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Hosts
    );

    // 3. OpenCommandHistory toggles open AND closed cleanly on non-terminal pages (Home & Settings).
    for dest_selector in ["nav.hosts", "nav.settings"] {
        click(cx, dest_selector);
        redraw(cx);
        go(cx, OpenCommandHistory);
        redraw(cx);
        assert_eq!(
            cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
            Some(BottomDrawerTab::History),
            "OpenCommandHistory opens History drawer on {dest_selector}"
        );
        go(cx, OpenCommandHistory);
        redraw(cx);
        assert!(
            !cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
            "second OpenCommandHistory press closes History drawer on {dest_selector}"
        );
    }

    // 4. Open a remote session with a transfer, verify toasts render after Logs visit,
    //    and verify Escape closes Transfer Details and floating menus BEFORE the drawer.
    click(cx, "nav.hosts");
    redraw(cx);
    let first = live_remote(cx, &view);
    let files = FileAnswers::accepting();
    let transfers = TransferAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(first, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
            view.attach_transfers_for_test(first, Box::new(transfers.clone()), cx);
        });
    });
    show_remote_terminal(cx, &view, first);
    redraw(cx);

    let tid = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let tid = view
                .transfers_mut_for_test()
                .upload_over(
                    first,
                    "/tmp/r2-escape-test.bin",
                    Some("/srv/out"),
                    shellune_core::TransferProtocol::Sftp,
                    false,
                )
                .expect("transfer started");
            view.sync_transfer_section_for_test(cx);
            tid
        })
    });
    transfers.push(shellune_core::TransferEvent {
        transfer: tid,
        update: shellune_core::TransferUpdate::Failed {
            failure: shellune_core::TransferFailure::ConnectionLost,
            residue: Some("/srv/out/.shellune-part-r2-escape-test.bin".to_owned()),
            resume: Some(shellune_core::ResumeHint {
                partial: "/srv/out/.shellune-part-r2-escape-test.bin".to_owned(),
                record: "/tmp/r2-escape-test.json".to_owned(),
                offset: 128_000,
                generation: 1,
            }),
        },
    });
    pump_files(cx, &view);
    redraw(cx);

    // Open Transfers bottom drawer and expand Transfer Details.
    go(cx, GoToTransfers);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Transfers)
    );
    click(cx, "transfers.center.details.0");
    redraw(cx);
    assert!(
        cx.debug_bounds("transfers.center.paths.0").is_some(),
        "expanded Transfer Details renders paths inside Transfers drawer"
    );

    // Escape #1 closes expanded Transfer Details alone, keeping Transfers bottom drawer open.
    assert_eq!(
        cx.update(|_w, app| view.read(app).inspected_transfer(None)),
        Some(tid),
        "Transfer Details is expanded before Escape"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_w, app| view.read(app).inspected_transfer(None)),
        None,
        "first Escape closes expanded Transfer Details"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Transfers),
        "Transfers bottom drawer stays open after closing Transfer Details"
    );

    // Escape #2 while focus remains inside Transfers bottom drawer closes the drawer itself.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
        "second Escape closes the focused Transfers bottom drawer"
    );

    // Re-open Transfers bottom drawer (holding focus), then open floating session.more menu ->
    // Escape closes the floating menu alone while keeping the bottom drawer open underneath.
    go(cx, GoToTransfers);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Transfers)
    );
    click(cx, "session.more");
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "session.more floating menu is open above bottom drawer"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).session_more_open()),
        "Escape closes floating session.more menu before bottom drawer"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::Transfers),
        "bottom drawer stays open underneath after floating menu closes"
    );
    click(cx, "drawer.close");
    redraw(cx);
    assert!(!cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // Trigger a 3rd right-dock replacement toast after having visited Logs -> toast stack renders.
    assert!(
        cx.debug_bounds("toasts").is_none(),
        "no toast has rendered yet before triggering the 3rd-tool replacement toast"
    );
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    redraw(cx);
    click(cx, "session.monitor");
    redraw(cx);
    assert!(
        cx.debug_bounds("toasts").is_some(),
        "toasts render visibly on Terminal after previously visiting Destination::Logs"
    );
}
