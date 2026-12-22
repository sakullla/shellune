//! Terminal workspace chrome: the split pane focus frame, the session bar's controls
//! and frame, the side panel's divider, the "more" menu's shortcuts and the
//! terminal's place while a side panel opens and closes (R5).

use super::*;

/// The selector of the head of split pane `pane`, for the length of the test run.
fn pane_head(pane: shellune_core::PaneId) -> &'static str {
    Box::leak(format!("pane.head.{pane}").into_boxed_str())
}

/// Moving the keys between split panes only recolours their frames: both frames are
/// the same width, so neither pane's content moves when it gains or loses focus.
#[gpui::test]
async fn split_panes_keep_their_content_in_place_when_focus_moves(cx: &mut TestAppContext) {
    let Some((view, cx)) = split_local_shell(cx, SplitAxis::LeftRight) else {
        return;
    };
    let (left, right) = cx.update(|_window, app| {
        let leaves = view.read(app).workspace().layout().leaves();
        (leaves[0].id(), leaves[1].id())
    });
    redraw(cx);
    // After the split the new right pane has the keys.
    let left_idle = bounds_of(cx, pane_head(left));
    let right_active = bounds_of(cx, pane_head(right));
    let idle_frame = bounds_of(cx, "pane.idle");

    cx.simulate_click(idle_frame.center(), Modifiers::default());
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().active_pane()),
        Some(left),
        "clicking the idle pane gives it the keys"
    );
    let left_active = bounds_of(cx, pane_head(left));
    let right_idle = bounds_of(cx, pane_head(right));
    assert_eq!(
        left_idle, left_active,
        "the pane that gained the keys keeps its content where it was"
    );
    assert_eq!(
        right_active, right_idle,
        "the pane that lost the keys keeps its content where it was"
    );
    assert_eq!(
        bounds_of(cx, "pane.active"),
        idle_frame,
        "the frame itself stays the same size; only its colour changes"
    );
}

/// Every control on the session bar - its status, the sidebar toggle and the menu -
/// stands at the pointer target's height, at every text size (R5).
#[gpui::test]
async fn the_session_bar_controls_share_one_height(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }
    new_default_shell(cx);
    for zoom in Zoom::ALL {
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
}

/// The quick connection's "Save host" stands at the same height as the bar's other
/// controls, not a smaller card action (R5).
#[gpui::test]
async fn save_host_on_the_session_bar_matches_its_neighbours(cx: &mut TestAppContext) {
    let dir = TempDir::new("workspace-polish-save-host");
    seed(&dir.store(), Vec::new());
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    click(cx, "header.primary");
    click(cx, "menu.quick");
    type_into(cx, "quick.address", "203.0.113.10");
    type_into(cx, "quick.user", "ada");
    type_into(cx, "quick.password", "s3cret-quick");
    assert!(
        cx.update(|_window, app| view.update(app, |view, cx| view.prepare_quick_connection(cx)))
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"$ ".to_vec()),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    redraw(cx);

    let target = cx.update(|_window, app| view.read(app).metrics_for_test().hit_target());
    let save = bounds_of(cx, "session.save_host");
    assert!(
        (save.size.height - target).abs() < px(0.5),
        "Save host is {:?} high, not the bar's {target:?}",
        save.size.height
    );
    assert!(
        (bounds_of(cx, "session.more").size.height - save.size.height).abs() < px(0.5),
        "Save host and the menu stand at one height"
    );
}

/// The bar drawn on its own - here under a side panel that takes the whole page of
/// a narrow window - has the same frame as the bar under a terminal: both come from
/// one style (R5).
#[gpui::test]
async fn the_standalone_session_bar_matches_the_terminal_bar(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let _id = live_remote(cx, &view);
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    redraw(cx);
    let terminal_bar = bounds_of(cx, "terminal.bar");

    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);
    assert!(
        !cx.update(|_window, app| view.read(app).side_panel_dock_capable_for_test()),
        "the panel takes the terminal's place at 720px"
    );
    let standalone = bounds_of(cx, "session.bar");
    assert_eq!(
        standalone.size.height, terminal_bar.size.height,
        "the bar on its own is as tall as the bar under the terminal"
    );
    assert_eq!(standalone.size.width, terminal_bar.size.width);
    assert_eq!(standalone.bottom(), terminal_bar.bottom());
}

/// The side panel's divider is drawn at the text size's scale, and the widest the
/// panel can be dragged leaves the terminal its scaled minimum beside that divider.
#[gpui::test]
async fn the_side_panel_divider_and_its_bounds_scale_with_the_text(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let _id = live_remote(cx, &view);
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
    assert!(
        (divider.size.width - metrics.scale(6.0)).abs() < px(0.5),
        "the divider is {:?} wide at 115%",
        divider.size.width
    );

    // Drag as far as it goes: the terminal keeps its scaled minimum.
    let start = divider.center();
    let end = gpui::point(px(0.0), start.y);
    cx.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(gpui::MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, gpui::MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    redraw(cx);
    let slot = bounds_of(cx, "workspace.terminal_slot");
    assert!(
        slot.size.width >= metrics.scale(420.0) - px(1.0),
        "the terminal keeps {:?}, less than its scaled minimum",
        slot.size.width
    );
    let window = cx.update(|window, _app| window.viewport_size());
    assert!(
        bounds_of(cx, "side_panel.divider").right()
            + cx.update(|_window, app| view.read(app).side_panel_width_for_test())
            <= window.width + px(1.0),
        "the panel and its divider fit in the window"
    );
}

/// The session's "more" menu and the right-click menu's Split submenu name the bound
/// shortcut beside a command (R5).
#[gpui::test]
async fn the_session_more_menu_shows_bound_shortcuts(cx: &mut TestAppContext) {
    let Some((view, cx)) = split_local_shell(cx, SplitAxis::LeftRight) else {
        return;
    };
    click(cx, "session.more");
    let close_key = cx.update(|_window, app| {
        view.read(app)
            .session_more_shortcut_for_test("session.more.close")
    });
    assert_eq!(
        close_key,
        cx.update(|_window, app| view.read(app).keymap().label("tab.close")),
        "the menu names the binding in force"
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
        history_key.is_some(),
        "the row draws a shortcut exactly when one is bound"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    right_click(cx, "terminal.viewport");
    click(cx, "terminal.menu.split");
    let split_key = cx.update(|_window, app| view.read(app).keymap().label("pane.split-right"));
    assert!(split_key.is_some(), "splitting right has a default binding");
    assert_stays_inside_box(
        bounds_of(cx, "terminal.menu.split_right.shortcut"),
        bounds_of(cx, "terminal.menu.split_right"),
        "the split shortcut",
    );
    assert!(
        cx.debug_bounds("terminal.menu.split_right_with.shortcut")
            .is_none(),
        "a command with no binding draws no shortcut"
    );
}

/// Opening and closing the side panel keeps the terminal in the same slot: its left
/// edge and its bar stay put, and the terminal's last line and bar stay on screen.
#[gpui::test]
async fn the_terminal_keeps_its_slot_when_the_side_panel_opens_and_closes(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    for (width, height) in [(1120.0, 720.0), (1280.0, 800.0)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        redraw(cx);
        let pane = cx
            .update(|_window, app| view.read(app).pane_of(id).cloned())
            .expect("the session has a terminal");
        let closed = bounds_of(cx, "workspace.terminal_slot");
        let bar = bounds_of(cx, "terminal.bar");
        assert_stays_inside_box(bar, closed, "the terminal bar");

        cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
        cx.run_until_parked();
        redraw(cx);
        let open = bounds_of(cx, "workspace.terminal_slot");
        assert_eq!(
            open.origin, closed.origin,
            "the terminal starts where it did"
        );
        assert_eq!(open.size.height, closed.size.height);
        assert!(open.size.width < closed.size.width, "the panel takes room");
        let bar_open = bounds_of(cx, "terminal.bar");
        assert_eq!(
            bar_open.bottom(),
            bar.bottom(),
            "the bar stays at the bottom"
        );
        assert_stays_inside_box(bar_open, open, "the terminal bar beside the panel");
        assert_eq!(
            cx.update(|_window, app| view.read(app).pane_of(id).cloned()),
            Some(pane.clone()),
            "the same terminal is shown"
        );

        click(cx, "session.sidebar");
        redraw(cx);
        assert!(
            !cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()),
            "the sidebar toggle closes the panel"
        );
        assert_eq!(bounds_of(cx, "workspace.terminal_slot"), closed);
        assert_eq!(bounds_of(cx, "terminal.bar"), bar);
    }
}
