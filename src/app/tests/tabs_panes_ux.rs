//! Tab strip and split pane head tests.

use super::*;
use crate::app::copy::tabs_panes_ux::tabs_panes_ux_for;
use crate::app::icons::Icon;

/// Rests the pointer on `selector` until its tooltip is drawn, and returns the words
/// the tooltip says.
fn tooltip_of(cx: &mut VisualTestContext, selector: &'static str) -> Option<String> {
    hover(cx, selector);
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    crate::app::components::take_shown_tooltip()
}

#[gpui::test]
async fn a_bell_in_a_background_tab_marks_it_without_taking_the_screen(cx: &mut TestAppContext) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    let (background, foreground) = (tabs[0], tabs[1]);
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(foreground),
        "the newest shell is the one on screen"
    );

    feed_session(cx, &view, background, b"\x07");

    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(foreground),
        "a bell in another tab must not switch the tab or move the keyboard"
    );
    assert!(
        unread_of(cx, &view, background).bell,
        "the tab the bell rang in is marked"
    );
    assert!(
        !unread_of(cx, &view, background).finished,
        "a ring is not a command end"
    );
    assert!(
        unread_of(cx, &view, foreground).is_empty(),
        "the tab on screen is not marked for another tab's bell"
    );
    // R2: the mark is a small dot after the title, not a word that takes the title's
    // room, and hovering it says what happened and how the mark clears.
    let mark = bounds_of(cx, "session.tab.mark.bell.0");
    assert!(
        mark.size.width <= px(16.0) && mark.size.height <= px(16.0),
        "the bell mark is a small dot, not a word: {mark:?}"
    );
    assert_stays_inside_box(mark, bounds_of(cx, "session.tab.0"), "the bell dot");
    assert_eq!(
        tooltip_of(cx, "session.tab.mark.bell.0").as_deref(),
        Some(tabs_panes_ux_for(Locale::English).tab_mark_bell_tip),
        "hovering the dot says a bell rang there and that opening the tab clears it"
    );
    assert!(
        cx.debug_bounds("session.tab.mark.bell.1").is_none(),
        "the tab on screen carries no mark"
    );
    assert!(
        cx.update(|_window, app| view.read(app).toast_titles())
            .is_empty(),
        "a background bell is not a toast that disappears on its own"
    );

    // Choosing the mark is choosing that tab: it shows the tab and the pane that rang,
    // which is what clears the mark.
    click(cx, "session.tab.mark.bell.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(background)
    );
    assert!(
        unread_of(cx, &view, background).is_empty(),
        "viewing the tab cleared its mark"
    );
    // The strip draws from exactly this state, so a cleared tab has nothing to draw.
    // (The test window keeps a selector's last bounds, so absence is read from the
    // model the strip renders rather than from a selector that once existed.)
    assert!(cx.debug_bounds("session.tab.mark.bell.1").is_none());
}

#[gpui::test]
async fn a_tab_keeps_its_dot_title_and_close_inside_itself_at_any_width(cx: &mut TestAppContext) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    let (long, connecting) = (tabs[0], tabs[1]);
    let long_name = "production-database-primary-eu-west-1 replica and log watcher";
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let workspace = view.workspace_mut_for_test();
            let tab = workspace
                .tab_of_session(long)
                .expect("the first session has a tab");
            assert!(workspace.rename_tab(tab, Some(long_name.to_owned())));
            // The second session is connecting again, the state whose word used to
            // widen the tab past the strip's room.
            assert!(workspace.session_failed(connecting, SessionFailure::ConnectionLost));
            assert!(workspace.session_reconnecting(connecting));
            cx.notify();
        });
    });
    cx.run_until_parked();
    wait_for_loading_card(cx);
    assert_eq!(
        session_state(cx, &view, connecting),
        Some(SessionState::Connecting),
        "the second tab is connecting"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).tab_label_for_test(long)),
        long_name,
        "the whole name is the tab's title; the strip only cuts what it draws"
    );

    // In a narrow window at 115% text the full row does not always fit, so the row
    // draws its compact form: the hosts tab as its icon and the current session tab
    // alone, whole, with the list of every tab beside it to reach the other one.
    for (viewport, zoom) in [
        (design_window(), Zoom::Regular),
        (narrow_window(), Zoom::Regular),
        (design_window(), Zoom::Comfortable),
        (compact_header_window(), Zoom::Comfortable),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_zoom(zoom);
                cx.notify();
            });
        });
        cx.simulate_resize(viewport);
        cx.run_until_parked();
        let metrics = Metrics::new(zoom);
        let compact = cx.update(|_window, app| view.read(app).header_compact_for_test());
        assert_eq!(
            compact,
            viewport == compact_header_window() && zoom == Zoom::Comfortable,
            "only a window narrower than the full row needs the compact form ({viewport:?}, {zoom:?})"
        );
        let min = cx.update(|_window, app| view.read(app).tab_min_width_for_test());
        assert_hosts_tab_whole(cx, viewport);
        // The pinned hosts tab is its icon alone at every width; its name is in the
        // tooltip, and the sidebar of the page it opens names the list.
        assert!(
            cx.debug_bounds("nav.hosts.title").is_none(),
            "the hosts tab draws no word ({viewport:?}, {zoom:?})"
        );
        // R11: The lightweight tab overview button stays always reachable whenever tabs exist.
        let listed = cx.update(|_window, app| view.read(app).tab_list_control_shown_for_test());
        assert!(
            listed,
            "the tab overview control stays reachable whenever tabs exist ({viewport:?}, {zoom:?})"
        );
        // Nothing beside the strip is pushed out of the window.
        let mut beside = vec!["header.primary", "palette.open", "nav.settings"];
        if listed {
            beside.push("tabs.list.open");
        }
        for selector in beside {
            assert_fits_inside(bounds_of(cx, selector), viewport, selector);
            assert_pointer_target(cx, selector);
        }
        if Platform::current() == Platform::Windows {
            for selector in ["window.minimize", "window.maximize", "window.close"] {
                assert_fits_inside(bounds_of(cx, selector), viewport, selector);
                assert_pointer_target(cx, selector);
            }
        }
        // The current tab is in view, connecting and whole.
        assert_tab_in_view(cx, "session.tab.1");
        assert_tab_holds_its_parts(cx, 1, min, metrics);
        // The connecting tab breathes when motion is allowed and is still otherwise.
        let breathing = cx.debug_bounds("session.tab.dot.1.pulse").is_some();
        assert_eq!(
            breathing,
            cx.update(|_window, _app| theme::motion_allowed()),
            "the connecting tab's dot breathes exactly when motion is allowed"
        );
        // The other one is reached with the strip's own scroll button when the window
        // is too narrow for both, and from the list of every tab in a compact row.
        if compact {
            click(cx, "tabs.list.open");
            click(cx, "tabs.list.row.0");
            assert_eq!(
                cx.update(|_window, app| view.read(app).active_session()),
                Some(long),
                "the list reaches the tab the compact row does not show"
            );
        } else {
            scroll_tab_strip_to_start(cx, &view);
        }
        assert_tab_in_view(cx, "session.tab.0");
        assert_tab_holds_its_parts(cx, 0, min, metrics);
        // The long name is cut inside its own tab: the title ends before the close
        // button starts. In a compact row the close floats over the end of the title
        // and shows under the pointer, so the title has that room (T9); both still
        // stay inside the tab.
        let title = bounds_of(cx, "session.tab.title.0");
        let close = bounds_of(cx, "session.tab.close.0");
        if compact {
            let tab = bounds_of(cx, "session.tab.0");
            assert!(
                title.right() <= tab.right() + px(0.5) && close.right() <= tab.right() + px(0.5),
                "the title and the close stay inside the tab at {zoom:?}: {title:?} {close:?} in {tab:?}"
            );
        } else {
            assert!(
                title.origin.x + title.size.width <= close.origin.x + px(0.5),
                "the long title stops before its close button at {zoom:?}: {title:?} then {close:?}"
            );
        }
        assert!(
            cx.debug_bounds("session.tab.dot.0.pulse").is_none(),
            "a live tab's dot is still"
        );
    }
}

#[gpui::test]
async fn the_tab_list_keeps_the_marks_readable_in_the_smallest_window_at_large_text(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let background = cx.update(|_window, app| view.read(app).open_tabs())[0];
    let viewport = compact_header_window();
    // The marks are first read on the strip of the design window, the narrowest that
    // still draws every tab at this size.
    cx.simulate_resize(design_window());
    focus_root(&view, cx);
    for _ in 0..Zoom::ALL.len() {
        if cx.update(|_window, app| view.read(app).workspace().zoom()) == Zoom::Comfortable {
            break;
        }
        cx.dispatch_action(CycleTextSize);
        cx.run_until_parked();
    }
    feed_session(cx, &view, background, b"\x07");
    feed_session(cx, &view, background, REPORTED_COMMAND);

    // The marks stay inside the tab's own box rather than sliding over the
    // neighbouring tab.
    let tab = bounds_of(cx, "session.tab.0");
    for selector in [
        "session.tab.mark.bell.0",
        "session.tab.mark.finished.0",
        "session.tab.close.0",
    ] {
        assert_stays_inside_box(bounds_of(cx, selector), tab, selector);
    }
    assert_pointer_target(cx, "session.tab.close.0");

    // R2: the marks are dots large enough to see and to rest the pointer on at this
    // size, and each says what it is when hovered.
    for selector in ["session.tab.mark.bell.0", "session.tab.mark.finished.0"] {
        let mark = bounds_of(cx, selector);
        assert!(
            mark.size.width >= px(10.0) && mark.size.height >= px(10.0),
            "{selector} stays readable at large text: {mark:?}"
        );
    }
    assert_eq!(
        tooltip_of(cx, "session.tab.mark.finished.0").as_deref(),
        Some(tabs_panes_ux_for(Locale::English).tab_mark_finished_tip)
    );

    // The same holds in Chinese, where the tooltips are in Chinese.
    cx.dispatch_action(ToggleLanguage);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().locale()),
        Locale::Chinese,
        "the marks are measured in Chinese too"
    );
    let tab = bounds_of(cx, "session.tab.0");
    for selector in [
        "session.tab.mark.bell.0",
        "session.tab.mark.finished.0",
        "session.tab.close.0",
    ] {
        assert_stays_inside_box(bounds_of(cx, selector), tab, selector);
    }
    assert_eq!(
        tooltip_of(cx, "session.tab.mark.bell.0").as_deref(),
        Some(tabs_panes_ux_for(Locale::Chinese).tab_mark_bell_tip)
    );

    // In the smallest window the compact row shows the current tab alone, so the list
    // of every tab is the way to read the marks there: it fits the window and writes
    // each mark out in full.
    cx.simulate_resize(viewport);
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).header_compact_for_test()));
    assert_fits_inside(
        bounds_of(cx, "tabs.list.open"),
        viewport,
        "the all-tabs control",
    );
    assert_pointer_target(cx, "tabs.list.open");
    click(cx, "tabs.list.open");
    assert_fits_inside(bounds_of(cx, "tabs.list.dialog"), viewport, "the tab list");
    let row = bounds_of(cx, "tabs.list.row.0");
    assert_fits_inside(row, viewport, "the row of the marked tab");
    for selector in ["tabs.list.mark.bell.0", "tabs.list.mark.finished.0"] {
        assert_stays_inside_box(bounds_of(cx, selector), row, selector);
        assert_fits_inside(bounds_of(cx, selector), viewport, selector);
    }
    assert_pointer_target(cx, "tabs.list.rename.0");

    // Choosing the row shows that tab and clears what it was carrying (R7).
    click(cx, "tabs.list.row.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(background)
    );
    assert!(
        unread_of(cx, &view, background).is_empty(),
        "looking at the tab cleared the marks the list showed"
    );
}

/// Session tabs stand in the middle of the head, 28 high, after the terminal workspace-return
/// button, while workspace navigation (`nav.hosts`) lives on the left activity rail on Hosts (R1, R2).
#[gpui::test]
async fn the_tabs_are_pills_in_the_middle_of_the_head(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert_eq!(theme::Metrics::default().tab_height(), px(28.0));
    let rail = bounds_of(cx, "nav.rail");
    let rail_home = bounds_of(cx, "nav.hosts");
    assert_inside_box(rail_home, rail, "nav.hosts in left activity rail");
    if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }
    new_default_shell(cx);
    redraw(cx);
    assert!(
        bounds_of(cx, "content").left() <= px(1.0),
        "activity rail auto-hides in terminal views for 100% terminal width"
    );
    let head = bounds_of(cx, "topbar");
    let home = bounds_of(cx, "nav.hosts");
    assert_inside_box(home, head, "terminal workspace-return button in topbar");
    let tab = bounds_of(cx, "session.tab.0");
    assert!(
        (tab.size.height - px(28.0)).abs() <= px(0.5),
        "a session tab is 28 high: {tab:?}"
    );
    assert!(
        tab.top() > head.top() + px(1.0)
            && tab.bottom() < head.bottom() - px(1.0)
            && (tab.center().y - head.center().y).abs() <= px(1.0),
        "the session tab stands in the middle of the head, clear of its edges: {tab:?} in {head:?}"
    );
    assert!(
        (tab.center().y - home.center().y).abs() <= px(1.0),
        "a session tab stands on the same row as the workspace-return button: {tab:?} beside {home:?}"
    );
    assert!(tab.left() >= home.right(), "{tab:?} after {home:?}");
}

/// The one tab of a compact row - 720x480 at 115% text - shows at least four letters of
/// its name: its close button gives the title its room and shows under the pointer
/// (T9, R2).
#[gpui::test]
async fn the_one_compact_tab_shows_four_letters_of_its_name(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Comfortable);
            cx.notify();
        });
    });
    cx.simulate_resize(compact_header_window());
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).header_compact_for_test()));
    let title = cx.update(|_window, app| view.read(app).tab_title_for_test(id));
    let index = cx
        .update(|_window, app| view.read(app).open_tabs())
        .iter()
        .position(|open| *open == id)
        .expect("the session has a tab");
    assert_eq!(index, 0, "the session's tab is the first");
    let four: String = title.chars().take(4).chain(['\u{2026}']).collect();
    let need = cx.update(|window, app| {
        let metrics = view.read(app).workspace().metrics();
        crate::app::view::tab_title_width(window, &four, metrics)
    });
    let label = bounds_of(cx, "session.tab.title.0");
    let tab = bounds_of(cx, "session.tab.0");
    assert!(
        label.size.width + px(2.0) >= need,
        "the title {title:?} shows less than {four:?} ({need:?}): {label:?} in {tab:?}"
    );
    assert!(
        label.right() <= tab.right() + px(0.5),
        "the title stays inside its tab"
    );
    // The close is still the tab's own target under the pointer.
    let close = bounds_of(cx, "session.tab.close.0");
    assert!(
        close.left() >= tab.left() && close.right() <= tab.right() + px(0.5),
        "{close:?} in {tab:?}"
    );
    assert!(close.size.width >= px(theme::HIT_TARGET) - px(0.5));
}

/// Consolidated scenario covering: a_narrow_split_keeps_its_pane_heads_buttons_inside_the_pane, start_all_starts_every_waiting_local_pane.
#[gpui::test]
async fn split_pane_header_bounds_and_start_all_waiting_panes(cx: &mut TestAppContext) {
    // --- a_narrow_split_keeps_its_pane_heads_buttons_inside_the_pane ---
    async fn step_0(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
        cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        cx.simulate_resize(design_window());
        cx.run_until_parked();
        if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
            return;
        }
        new_default_shell(cx);
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.split_active_for_test(SplitAxis::LeftRight, window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_resize(narrow_window());
        focus_root(&view, cx);
        cx.dispatch_action(CycleTextSize);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, app| view.read(app).workspace().zoom()),
            Zoom::Comfortable
        );

        // At 720x480 and 115% text a side-by-side pane is narrower than its head: the
        // name gives way, and zoom and close stay whole in the pane.
        let pane = bounds_of(cx, "pane.active");
        for control in ["pane.zoom", "pane.close"] {
            let button = bounds_of(cx, control);
            assert!(
                button.left() >= pane.left() && button.right() <= pane.right() + px(0.5),
                "{control} {button:?} is cut by the edge of its pane {pane:?}"
            );
            assert!(
                button.size.width >= px(theme::HIT_TARGET) - px(0.5),
                "{control} keeps its pointer target, {button:?}"
            );
        }
    }
    step_0(cx).await;
    close_test_windows(cx);
    // --- start_all_starts_every_waiting_local_pane ---
    async fn step_1(cx: &mut TestAppContext) {
        let dir = TempDir::new("start-all");
        seed(&dir.store(), Vec::new());
        let root = PaneNode::split(
            SplitAxis::LeftRight,
            5000,
            PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic),
            PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic),
        )
        .expect("split");
        let tab = WorkspaceTab::new("Work", root).expect("title");
        let snapshot =
            WorkspaceSnapshot::new(vec![tab], PanelConfig::new(false, PanelSection::None))
                .expect("snapshot");
        WorkspaceStore::at(dir.path())
            .save(&snapshot)
            .expect("snapshot saves");

        let workspace = Workspace::new();
        let store = HostStore::at(dir.path());
        let trust = TrustStore::at(dir.path());
        let (view, cx) = cx.add_window_view(move |_window, cx| {
            ShelluneView::with_store_and_trust(cx, workspace, store, trust)
        });
        cx.simulate_resize(design_window());
        cx.run_until_parked();
        if cx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
            return;
        }
        assert_eq!(
            cx.update(|_window, app| view.read(app).pending_pane_count_for_test()),
            2
        );
        click(cx, "pane.connect_all");
        assert_eq!(
            cx.update(|_window, app| view.read(app).pending_pane_count_for_test()),
            0,
            "both panes started"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).open_sessions().len()),
            2
        );
    }
    step_1(cx).await;
}

#[gpui::test]
async fn pending_tab_menu_ssh_duplicate_menu_alignment_split_zoom_and_background_banner(
    cx: &mut TestAppContext,
) {
    // 1. Restored pending tabs answer right-click with tab.menu (connect, duplicate, rename, accents, move, close).
    let dir = TempDir::new("pending-tab-and-ssh-dup");
    seed(
        &dir.store(),
        vec![stored_host("prod-ssh", "10.0.0.42", 22, "ops", None)],
    );
    let host_id = dir.store().load().expect("hosts").hosts()[0].id();
    let pending_tabs = vec![
        WorkspaceTab::new(
            "pending-one",
            PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
        )
        .expect("tab 1"),
        WorkspaceTab::new(
            "pending-two",
            PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
        )
        .expect("tab 2"),
    ];
    let first_tab_id = pending_tabs[0].id();
    let snapshot = WorkspaceSnapshot::new(pending_tabs, PanelConfig::default()).expect("snapshot");
    WorkspaceStore::at(dir.path())
        .save(&snapshot)
        .expect("save workspace");

    let (view, vcx) = cx.add_window_view(|_window, cx| {
        ShelluneView::with_store_and_trust(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            TrustStore::at(dir.path()),
        )
    });
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();

    right_click(vcx, "session.tab.0");
    assert!(
        vcx.debug_bounds("tab.menu").is_some(),
        "right-clicking a restored pending tab opens tab.menu"
    );
    for selector in [
        "tab.menu.connect",
        "tab.menu.duplicate",
        "tab.menu.rename",
        "tab.menu.forwards",
        "tab.menu.accents",
        "tab.menu.move_right",
        "tab.menu.close",
        "tab.menu.close_others",
        "tab.menu.close_right",
    ] {
        assert!(
            vcx.debug_bounds(selector).is_some(),
            "pending tab right-click menu offers {selector}"
        );
    }
    click(vcx, "tab.menu.move_right");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).workspace().layout().tabs()[1].id()),
        first_tab_id,
        "Move Right reorders a pending tab cleanly"
    );

    // 2. SSH duplicate_session stays in Destination::LocalShells and opens/switches to a new tab
    //    instead of jumping back to Destination::Hosts; tab.menu holds the tab's commands.
    let (ssh_view, ssh_cx) = remote_view(cx);
    ssh_cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    ssh_cx.simulate_resize(design_window());
    let ssh_one = live_remote(ssh_cx, &ssh_view);
    show_remote_terminal(ssh_cx, &ssh_view, ssh_one);

    // Check tab.menu when >1 tabs exist after duplicating.
    right_click(ssh_cx, "session.tab.0");
    for selector in [
        "tab.menu.duplicate",
        "tab.menu.rename",
        "tab.menu.forwards",
        "tab.menu.accents",
        "tab.menu.close",
    ] {
        assert!(
            ssh_cx.debug_bounds(selector).is_some(),
            "tab.menu missing {selector}"
        );
    }
    click(ssh_cx, "tab.menu.duplicate");
    ssh_cx.run_until_parked();
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).workspace().destination()),
        Destination::LocalShells,
        "duplicating an SSH tab must stay in the terminal workspace instead of jumping to Hosts"
    );
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).workspace().layout().tabs().len()),
        2,
        "duplicating an SSH tab immediately creates a second session tab"
    );
    let duplicated_active = ssh_cx.update(|_window, app| ssh_view.read(app).active_session());
    assert!(
        duplicated_active.is_some() && duplicated_active != Some(ssh_one),
        "duplicated SSH tab becomes the active session immediately"
    );
    assert!(
        ssh_cx.update(|_window, app| ssh_view.read(app).connection_inline_for_test()),
        "duplicated interactive-auth SSH tab renders its inline connection form"
    );
    assert!(
        ssh_cx.debug_bounds("remote.hide").is_none(),
        "idle pre-dial duplicated SSH form must not offer remote.hide"
    );

    // Type a password in the duplicated tab's form, switch back to live ssh_one tab,
    // then switch back to the duplicated tab via click, select_tab, and Command Palette:
    // the inline password form, its typed secret, and password field focus all survive.
    type_into(ssh_cx, "remote.password", "dup-secret-pw");
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).remote_password_text_for_test(app)),
        "dup-secret-pw"
    );
    click(ssh_cx, "session.tab.0");
    assert!(
        !ssh_cx.update(|_window, app| ssh_view.read(app).connection_inline_for_test()),
        "switching to live tab hides the inline connection form"
    );
    click(ssh_cx, "session.tab.1");
    assert!(
        ssh_cx.update(|_window, app| ssh_view.read(app).connection_inline_for_test()),
        "clicking back to duplicated SSH tab restores its inline password form instead of a stuck spinner"
    );
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).remote_password_text_for_test(app)),
        "dup-secret-pw",
        "typed password survives switching tabs away and back"
    );
    assert!(
        ssh_cx.update(|window, app| {
            ssh_view
                .read(app)
                .remote_password_focus_for_test(app)
                .is_focused(window)
        }),
        "clicking back to duplicated SSH tab focuses its password input"
    );

    // Also verify select_tab(0) -> select_tab(1) preserves the inline form.
    ssh_cx.update(|window, app| ssh_view.update(app, |v, cx| v.select_tab(0, window, cx)));
    ssh_cx.run_until_parked();
    ssh_cx.update(|window, app| ssh_view.update(app, |v, cx| v.select_tab(1, window, cx)));
    ssh_cx.run_until_parked();
    assert!(
        ssh_cx.update(|_window, app| ssh_view.read(app).connection_inline_for_test()),
        "select_tab(1) restores the duplicated SSH tab's inline password form"
    );

    // Once the duplicated SSH tab actually starts dialling (in_flight), remote.hide appears
    // and clicking it steps back to the live terminal tab inside LocalShells rather than Hosts.
    ssh_cx.update(|_window, app| {
        ssh_view.update(app, |v, cx| v.script_remote_attempt(Vec::new(), cx));
    });
    wait_for_loading_card(ssh_cx);
    assert!(
        ssh_cx.debug_bounds("remote.hide").is_some(),
        "once in_flight, remote.hide is offered"
    );
    click(ssh_cx, "remote.hide");
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).workspace().destination()),
        Destination::LocalShells,
        "hiding an in-flight duplicated SSH connection in a multi-tab workspace stays in LocalShells"
    );
    assert_eq!(
        ssh_cx.update(|_window, app| ssh_view.read(app).active_session()),
        Some(ssh_one),
        "hiding the duplicated attempt activates the live terminal tab"
    );

    // The tab's commands are in the tab's own menu; the session's forwards and its close
    // are in the session's (ADR-1).
    click(ssh_cx, "session.tab.0");
    right_click(ssh_cx, "session.tab.0");
    for selector in [
        "tab.menu.duplicate",
        "tab.menu.rename",
        "tab.menu.accents",
        "tab.menu.close_others",
        "tab.menu.close_right",
    ] {
        assert!(
            ssh_cx.debug_bounds(selector).is_some(),
            "tab.menu missing {selector}"
        );
    }
    ssh_cx.simulate_keystrokes("escape");
    ssh_cx.run_until_parked();
    click(ssh_cx, "session.more");
    assert!(ssh_cx.debug_bounds("session.more.close").is_some());
    click(ssh_cx, "session.more.transfers_menu");
    assert!(ssh_cx.debug_bounds("session.more.forwards").is_some());
    ssh_cx.simulate_keystrokes("escape");
    ssh_cx.simulate_keystrokes("escape");
    ssh_cx.run_until_parked();

    // Narrow/short window layout guard across 720x480, 520x480, 440x480 and Dark/Light themes.
    for appearance in [theme::Appearance::Dark, theme::Appearance::Light] {
        theme::set_appearance(appearance);
        for win_size in [
            size(px(720.0), px(480.0)),
            size(px(520.0), px(480.0)),
            size(px(440.0), px(480.0)),
        ] {
            ssh_cx.simulate_resize(win_size);
            ssh_cx.run_until_parked();
            let vp = ssh_cx.update(|w, _| w.viewport_size());
            assert_fits_inside(bounds_of(ssh_cx, "terminal.bar"), vp, "terminal.bar");
            ssh_cx.dispatch_action(crate::app::keymap::ToggleFocusMode);
            ssh_cx.run_until_parked();
            assert_fits_inside(bounds_of(ssh_cx, "focus.mode.exit"), vp, "focus.mode.exit");
            ssh_cx.dispatch_action(crate::app::keymap::ToggleFocusMode);
            ssh_cx.run_until_parked();
        }
    }
    theme::set_appearance(theme::Appearance::Dark);

    // 3. Split divider keyboard focus, inactive pane 1-click zoom + header double-click zoom,
    //    and background inactive split pane disconnect banner + 1-click reconnect.
    let Some((split_view, split_cx, left_id, right_id)) = split_tab(cx) else {
        return;
    };
    let (left_pane_id, _right_pane_id) = split_cx.update(|_window, app| {
        let leaves = split_view.read(app).workspace().layout().leaves();
        (leaves[0].id(), leaves[1].id())
    });

    // Keyboard-focusing the split divider reveals nudge buttons and nudges with arrow keys.
    assert!(split_cx.debug_bounds("pane.resize.more").is_none());
    split_cx.update(|window, app| {
        split_view.update(app, |v, cx| {
            v.focus_first_split_divider_for_test(window, cx)
        });
    });
    split_cx.run_until_parked();
    assert!(
        split_cx.debug_bounds("pane.resize.less").is_some()
            && split_cx.debug_bounds("pane.resize.more").is_some(),
        "focusing the split divider reveals the 24x24 nudge buttons"
    );
    let ratio_before =
        split_cx.update(|_window, app| split_view.read(app).layout_ratios_for_test()[0].1);
    split_cx.simulate_keystrokes("right escape");
    split_cx.run_until_parked();
    let ratio_after =
        split_cx.update(|_window, app| split_view.read(app).layout_ratios_for_test()[0].1);
    assert!(
        ratio_after > ratio_before,
        "Right arrow nudges focused LeftRight divider"
    );

    // Inactive pane (left_pane_id) offers 1-click Zoom button without pre-activating.
    let inactive_zoom_sel: &'static str =
        Box::leak(format!("pane.zoom.{left_pane_id}").into_boxed_str());
    let zbounds = split_cx
        .debug_bounds(inactive_zoom_sel)
        .expect("inactive split pane header exposes one-click zoom button");
    assert!(zbounds.size.width >= px(24.0) && zbounds.size.height >= px(24.0));
    split_cx.simulate_click(zbounds.center(), Modifiers::default());
    split_cx.run_until_parked();
    assert_eq!(
        split_cx.update(|_window, app| split_view.read(app).active_session()),
        Some(left_id),
        "clicking zoom on an inactive pane focuses it"
    );
    assert!(
        split_cx.update(|_window, app| {
            split_view
                .read(app)
                .workspace()
                .layout()
                .active_tab()
                .and_then(|t| t.zoomed())
                == Some(left_pane_id)
        }),
        "clicking zoom on an inactive pane zooms it in one click"
    );

    // Double-clicking the pane header toggles zoom back off, and focus returns cleanly.
    let head_sel: &'static str = Box::leak(format!("pane.head.{left_pane_id}").into_boxed_str());
    let head_bounds = split_cx.debug_bounds(head_sel).expect("pane header");
    let head_point = point(head_bounds.origin.x + px(24.0), head_bounds.center().y);
    split_cx.simulate_event(gpui::MouseDownEvent {
        position: head_point,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    split_cx.simulate_event(gpui::MouseUpEvent {
        position: head_point,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    split_cx.run_until_parked();
    assert!(
        split_cx.update(|_window, app| {
            split_view
                .read(app)
                .workspace()
                .layout()
                .active_tab()
                .and_then(|t| t.zoomed())
                .is_none()
        }),
        "double-clicking a split pane header toggles zoom"
    );

    // Focus right_id again so left_id is an INACTIVE background split pane, then drop left_id's connection:
    // top disconnect banner + Reconnect button must appear on left_id immediately BEFORE activation!
    let right_bounds = bounds_of(split_cx, "pane.idle");
    split_cx.simulate_click(right_bounds.center(), Modifiers::default());
    split_cx.run_until_parked();
    assert_eq!(
        split_cx.update(|_window, app| split_view.read(app).active_session()),
        Some(right_id)
    );
    split_cx.update(|_window, app| {
        if let Some(left_pane) = split_view.read(app).pane_of(left_id).cloned() {
            let tag = left_pane.read(app).tag();
            left_pane.update(app, |p, cx| {
                p.adopt_events(
                    tag,
                    vec![SourceEvent::Lost("background channel dropped".to_owned())],
                    cx,
                );
            });
        }
        split_view.update(app, |v, cx| {
            let _ = v
                .workspace_mut_for_test()
                .session_failed(left_id, shellune_core::SessionFailure::ConnectionLost);
            cx.notify();
        });
    });
    split_cx.run_until_parked();
    assert_eq!(
        split_cx.update(|_window, app| split_view.read(app).active_session()),
        Some(right_id),
        "right pane is still the active pane"
    );
    assert!(
        split_cx.debug_bounds("terminal.failure").is_some()
            && split_cx.debug_bounds("terminal.failure.next").is_some(),
        "inactive background split pane immediately displays its top disconnect banner and Reconnect button"
    );
}

/// The default keystroke of the action that puts the keyboard on the tab strip.
fn strip_chord() -> String {
    crate::app::keymap::Keymap::defaults(Platform::current())
        .keystroke("tabs.focus_strip")
        .expect("the tab strip action has a default chord")
        .to_owned()
}

/// Which tab of the strip holds the keyboard.
fn keyboard_tab(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<usize> {
    cx.update(|window, app| view.read(app).tab_keyboard_index_for_test(window))
}

/// A keyboard user reaches the strip with its own chord - Tab stays with the
/// terminal - walks it with the arrows, sees a background tab's close button there,
/// closes that tab alone with Delete and goes back to the pane with Escape (R2).
#[gpui::test]
async fn the_strip_chord_and_arrows_reach_a_background_tab_and_delete_closes_only_it(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = three_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    let terminal_focused = |cx: &mut VisualTestContext, id: SessionId| {
        cx.update(|window, app| {
            view.read(app)
                .pane_of(id)
                .is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
        })
    };
    assert!(
        terminal_focused(cx, tabs[2]),
        "the newest terminal starts with the keyboard"
    );
    assert_eq!(keyboard_tab(cx, &view), None);

    // Tab is the terminal's: it does not move the keyboard onto the strip.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(keyboard_tab(cx, &view), None, "Tab stays in the terminal");

    cx.simulate_keystrokes(&strip_chord());
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        keyboard_tab(cx, &view),
        Some(2),
        "the chord puts the keyboard on the current tab"
    );
    assert!(
        !terminal_focused(cx, tabs[2]),
        "the terminal let the keyboard go"
    );

    cx.simulate_keystrokes("left left");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        keyboard_tab(cx, &view),
        Some(0),
        "the arrows walk the strip"
    );
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert_eq!(keyboard_tab(cx, &view), Some(0), "the first tab is the end");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(keyboard_tab(cx, &view), Some(1));
    assert!(
        cx.update(|window, app| view.read(app).tab_close_shown_for_test(1, window)),
        "the background tab the keyboard is on shows its close"
    );
    assert!(
        !cx.update(|window, app| view.read(app).tab_close_shown_for_test(0, window)),
        "a background tab at rest keeps its close hidden"
    );
    assert_stays_inside_box(
        bounds_of(cx, "session.tab.close.1"),
        bounds_of(cx, "session.tab.1"),
        "the keyboard tab's close",
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[2]),
        "walking the strip does not switch the tab on screen"
    );

    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![tabs[0], tabs[2]],
        "Delete closed the tab the keyboard was on and nothing else"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[2]),
        "the tab on screen stayed on screen"
    );
    assert_eq!(
        keyboard_tab(cx, &view),
        Some(1),
        "the keyboard stays on the strip, on the closed tab's neighbour"
    );

    // Escape hands the keyboard back to the pane on screen.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(keyboard_tab(cx, &view), None, "Escape left the strip");
    assert!(
        terminal_focused(cx, tabs[2]),
        "Escape gave the keyboard back to the active pane"
    );

    // Enter shows the tab the keyboard is on.
    cx.simulate_keystrokes(&strip_chord());
    cx.run_until_parked();
    cx.simulate_keystrokes("left enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[0]),
        "Enter shows the tab the keyboard is on"
    );
}

/// Walks Down in the open tab menu until the row `selector` is marked, and returns every
/// row passed on the way.
fn walk_tab_menu(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    selector: &str,
) -> Vec<&'static str> {
    let mut passed = Vec::new();
    for _ in 0..30 {
        let at = cx.update(|_window, app| view.read(app).tab_menu_keys_for_test().0);
        passed.extend(at);
        if at == Some(selector) {
            return passed;
        }
        press_key(cx, "down");
    }
    panic!("Down reaches {selector}: {passed:?}");
}

/// The menu of a tab opens from the strip with the menu key or Shift+F10 and is worked
/// with the arrows, Home, End, Enter and Escape: what cannot run is skipped, the marked
/// row is scrolled into view, and the strip has the keyboard again after it (R1, R9).
#[gpui::test]
async fn the_tab_menu_is_opened_walked_and_run_from_the_keyboard(cx: &mut TestAppContext) {
    let Some((view, cx)) = three_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    let menu_open =
        |cx: &mut VisualTestContext| cx.update(|_window, app| view.read(app).tab_menu_open());
    let marked = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).tab_menu_keys_for_test().0)
    };
    // The smallest window at the largest text: the menu is taller than the window.
    cx.simulate_resize(narrow_window());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Comfortable);
            cx.notify();
        });
    });
    cx.run_until_parked();

    press_key(cx, &strip_chord());
    for chord in ["menu", "shift-f10"] {
        press_key(cx, chord);
        redraw(cx);
        assert!(menu_open(cx), "{chord} opens the tab's menu");
        assert_eq!(marked(cx), Some("tab.menu.duplicate"));
        press_key(cx, "escape");
        assert!(!menu_open(cx));
        assert_eq!(keyboard_tab(cx, &view), Some(2), "the strip has the keys");
    }

    // The last tab has nothing to its right: that row and "move right" are passed over.
    press_key(cx, "shift-f10");
    press_key(cx, "end");
    assert_eq!(marked(cx), Some("tab.menu.close_others"));
    redraw(cx);
    redraw(cx);
    let menu = bounds_of(cx, "tab.menu");
    assert_inside_box(
        bounds_of(cx, "tab.menu.close_others"),
        menu,
        "the marked row is scrolled into view",
    );
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert_fits_inside(menu, viewport, "tab.menu");
    press_key(cx, "down");
    assert_eq!(marked(cx), Some("tab.menu.duplicate"), "Down wraps");
    press_key(cx, "up");
    assert_eq!(marked(cx), Some("tab.menu.close_others"), "Up wraps");
    press_key(cx, "home");
    let passed = walk_tab_menu(cx, &view, "tab.menu.close_others");
    assert!(passed.contains(&"tab.menu.move_left"));
    for disabled in ["tab.menu.move_right", "tab.menu.close_right"] {
        assert!(!passed.contains(&disabled), "{disabled} cannot run");
    }

    // The colours are one row: Left and Right choose, Enter sets, the menu stays.
    press_key(cx, "home");
    walk_tab_menu(cx, &view, "tab.menu.accents");
    press_key(cx, "right");
    let swatch = cx.update(|_window, app| view.read(app).tab_menu_keys_for_test().1);
    assert_eq!(swatch, Some(TabAccent::ALL[0]));
    press_key(cx, "enter");
    let accent = cx.update(|_window, app| {
        let workspace = view.read(app).workspace();
        workspace.tab_accent(workspace.layout().tabs()[2].id())
    });
    assert_eq!(accent, swatch);
    assert!(menu_open(cx));
    press_key(cx, "escape");

    // From the middle tab, "close to the right" closes the last one only.
    press_key(cx, "left");
    press_key(cx, "shift-f10");
    walk_tab_menu(cx, &view, "tab.menu.close_right");
    press_key(cx, "enter");
    assert!(!menu_open(cx));
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        tabs[..2].to_vec()
    );

    // Duplicate the first tab, which is behind the one on screen.
    press_key(cx, &strip_chord());
    press_key(cx, "left");
    press_key(cx, "menu");
    walk_tab_menu(cx, &view, "tab.menu.duplicate");
    press_key(cx, "enter");
    let after = cx.update(|_window, app| view.read(app).open_tabs());
    assert_eq!(after.len(), 3, "Enter duplicated the tab");

    // Close from the menu leaves the keyboard on a neighbour, as Delete does.
    press_key(cx, &strip_chord());
    let at = keyboard_tab(cx, &view).expect("a tab has the keyboard");
    press_key(cx, "shift-f10");
    walk_tab_menu(cx, &view, "tab.menu.close");
    press_key(cx, "enter");
    let mut left = after.clone();
    left.remove(at);
    assert_eq!(cx.update(|_window, app| view.read(app).open_tabs()), left);
    assert_eq!(keyboard_tab(cx, &view), Some(at.min(left.len() - 1)));

    // Close others keeps the tab the menu is of.
    let at = keyboard_tab(cx, &view).expect("a tab has the keyboard");
    press_key(cx, "shift-f10");
    walk_tab_menu(cx, &view, "tab.menu.close_others");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        [left[at]]
    );
}

/// A pane is detached into its own tab from the keyboard, through the menu of its tab
/// (R1, R9).
#[gpui::test]
async fn a_pane_is_detached_from_the_tab_menu_with_the_keyboard(cx: &mut TestAppContext) {
    let Some((view, cx, _left, right)) = split_tab(cx) else {
        return;
    };
    let tab_count = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).workspace().layout().tabs().len())
    };
    assert_eq!(tab_count(cx), 1);
    cx.update(|_window, app| view.update(app, |view, cx| view.activate(right, cx)));
    cx.run_until_parked();
    press_key(cx, &strip_chord());
    press_key(cx, "shift-f10");
    walk_tab_menu(cx, &view, "tab.menu.detach_pane");
    press_key(cx, "enter");
    assert_eq!(tab_count(cx), 2);
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(right),
        "the pane with the keyboard is the one that left"
    );
}

/// Three local shells in three tabs, the last one on screen.
fn three_shells(cx: &mut TestAppContext) -> Option<(Entity<ShelluneView>, &mut VisualTestContext)> {
    let (view, cx) = two_shells(cx)?;
    new_default_shell(cx);
    (cx.update(|_window, app| view.read(app).open_tabs().len()) == 3).then_some((view, cx))
}

/// A background tab the keyboard is on shows its close button as one under the
/// pointer does, and that button closes that tab alone; a background tab at rest keeps
/// it hidden until the pointer or the keyboard reaches it (R2).
#[gpui::test]
async fn a_background_tab_the_keyboard_is_on_shows_its_close_and_closes_only_itself(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    let shown = |cx: &mut VisualTestContext, index: usize| {
        cx.update(|window, app| view.read(app).tab_close_shown_for_test(index, window))
    };
    assert!(
        !shown(cx, 0),
        "a background tab at rest keeps its close hidden until it is reached"
    );
    assert!(shown(cx, 1), "the current tab shows its close");

    // Only real keys: the strip's chord, then the arrow to the background tab.
    cx.simulate_keystrokes(&strip_chord());
    cx.run_until_parked();
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        shown(cx, 0),
        "the background tab the keyboard is on shows its close"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[1]),
        "reaching a tab with the keyboard does not switch to it"
    );

    // Left and Right move the keyboard along the strip; the close follows it.
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(!shown(cx, 0), "the keyboard left the background tab");
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(shown(cx, 0), "the keyboard is back on the background tab");

    // Its close is a whole pointer target inside the tab and closes only that tab.
    assert_stays_inside_box(
        bounds_of(cx, "session.tab.close.0"),
        bounds_of(cx, "session.tab.0"),
        "the keyboard tab's close",
    );
    assert_pointer_target(cx, "session.tab.close.0");
    click(cx, "session.tab.close.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![tabs[1]],
        "the close of the tab the keyboard was on closed that tab alone"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[1]),
        "the tab on screen stayed on screen"
    );
}

/// A split tab is named by the pane the keys are in, never with a "+N"; how many
/// panes it holds is a count beside the name, whose tooltip names every pane (R2).
#[gpui::test]
async fn a_split_tab_is_named_by_its_current_pane_beside_a_pane_count(cx: &mut TestAppContext) {
    let Some((view, cx, left, right)) = split_tab(cx) else {
        return;
    };
    let title_of = |cx: &mut VisualTestContext, id: SessionId| {
        cx.update(|_window, app| {
            view.read(app)
                .workspace()
                .session(id)
                .map(|session| session.title().to_owned())
                .expect("the pane's session is open")
        })
    };
    // A shell may name its own window (bash on Linux writes `user@host: dir`), and the
    // tab then shows the program's title: the pane's name is that title when it has one.
    let name_of = |cx: &mut VisualTestContext, id: SessionId| {
        let program = cx.update(|_window, app| {
            view.read(app)
                .workspace()
                .program_title(id)
                .map(str::to_owned)
        });
        program.unwrap_or_else(|| title_of(cx, id))
    };
    let (left_title, right_title) = (title_of(cx, left), title_of(cx, right));
    let label = cx.update(|_window, app| view.read(app).tab_label_for_test(right));
    assert_eq!(
        label,
        name_of(cx, right),
        "the split tab is named by the pane the keys are in"
    );
    assert!(!label.contains(" +"), "no \"+N\" in the title: {label:?}");

    let tab = bounds_of(cx, "session.tab.0");
    let count = bounds_of(cx, "session.tab.0.panes");
    let title = bounds_of(cx, "session.tab.title.0");
    assert_stays_inside_box(count, tab, "the pane count");
    assert!(
        title.right() <= count.left() + px(0.5),
        "the count stands after the title: {title:?} then {count:?}"
    );
    assert_eq!(
        tooltip_of(cx, "session.tab.0.panes"),
        Some(format!("2 panes: {left_title}, {right_title}")),
        "the count's tooltip names every pane in order"
    );

    // Moving the keys to the other pane renames the tab after it.
    let idle = bounds_of(cx, "pane.idle");
    cx.simulate_click(idle.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(left)
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![left],
        "the tab is now known by the left pane"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).tab_label_for_test(left)),
        name_of(cx, left)
    );
    assert!(cx.debug_bounds("session.tab.0.panes").is_some());

    // At 720x480 and 115% text, in both languages, the count and the close stay inside
    // the tab and the tab inside the strip.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Comfortable);
            cx.notify();
        });
    });
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    for _ in 0..2 {
        redraw(cx);
        let tab = bounds_of(cx, "session.tab.0");
        for selector in ["session.tab.0.panes", "session.tab.close.0"] {
            assert_stays_inside_box(bounds_of(cx, selector), tab, selector);
        }
        assert_tab_in_view(cx, "session.tab.0");
        cx.dispatch_action(ToggleLanguage);
        cx.run_until_parked();
    }

    // A tab of one pane carries no count. (The test window keeps a selector's last
    // bounds, so absence is read from the rule the strip draws by.)
    assert!(cx.update(|window, app| view.read(app).tab_pane_count_for_test(0, window)) == Some(2));
    click(cx, "pane.close");
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().layout().tabs()[0].pane_count()),
        1
    );
    assert_eq!(
        cx.update(|window, app| view.read(app).tab_pane_count_for_test(0, window)),
        None,
        "a tab of one pane draws no count"
    );
}

/// A restored split tab that is still waiting is named as a live one: its own title,
/// without a "+N", beside the count of its panes (R2).
#[gpui::test]
async fn a_waiting_split_tab_carries_a_pane_count_instead_of_a_suffix(cx: &mut TestAppContext) {
    let dir = TempDir::new("pending-split-count");
    seed(
        &dir.store(),
        vec![stored_host("prod-ssh", "10.0.0.42", 22, "ops", None)],
    );
    let host_id = dir.store().load().expect("hosts").hosts()[0].id();
    // Two different targets: the shape that used to read "Work +1".
    let root = PaneNode::split(
        SplitAxis::LeftRight,
        5000,
        PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
        PaneNode::leaf(PaneTarget::local(None), TerminalMode::Classic),
    )
    .expect("split");
    let tab = WorkspaceTab::new("Work", root).expect("title");
    let snapshot = WorkspaceSnapshot::new(vec![tab], PanelConfig::default()).expect("snapshot");
    WorkspaceStore::at(dir.path())
        .save(&snapshot)
        .expect("snapshot saves");
    let (view, cx) = cx.add_window_view(|_window, cx| {
        ShelluneView::with_store_and_trust(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            TrustStore::at(dir.path()),
        )
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_tab_title_for_test(0)),
        "Work",
        "the waiting split tab keeps its own title, without a \"+N\""
    );
    let count = bounds_of(cx, "session.tab.0.panes");
    assert_stays_inside_box(count, bounds_of(cx, "session.tab.0"), "the pane count");
    let tip = tooltip_of(cx, "session.tab.0.panes").expect("the count has a tooltip");
    assert!(
        tip.starts_with("2 panes: prod-ssh, "),
        "the count's tooltip names both waiting panes: {tip:?}"
    );
}

/// The pane with the keys is marked by its accent frame, not by an "Active" word; a
/// zoomed pane says "Zoomed", the one state the frame cannot show (R3).
#[gpui::test]
async fn the_active_pane_is_marked_by_its_frame_and_a_zoomed_pane_says_so(cx: &mut TestAppContext) {
    let Some((view, cx, left, right)) = split_tab(cx) else {
        return;
    };
    let (left_pane, right_pane) = cx.update(|_window, app| {
        let leaves = view.read(app).workspace().layout().leaves();
        (leaves[0].id(), leaves[1].id())
    });
    let head = |pane: shellune_core::PaneId| -> &'static str {
        Box::leak(format!("pane.head.{pane}").into_boxed_str())
    };
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(right)
    );
    let frame = bounds_of(cx, "pane.active");
    assert_stays_inside_box(
        bounds_of(cx, head(right_pane)),
        frame,
        "the active pane's head",
    );
    assert_stays_inside_box(
        bounds_of(cx, "pane.active.mark"),
        bounds_of(cx, head(right_pane)),
        "the accent bar",
    );
    assert!(
        cx.debug_bounds("pane.zoomed").is_none(),
        "an unzoomed pane carries no chip"
    );

    // The frame follows the keys to the other pane.
    let idle = bounds_of(cx, "pane.idle");
    cx.simulate_click(idle.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(left)
    );
    let frame = bounds_of(cx, "pane.active");
    assert_stays_inside_box(
        bounds_of(cx, head(left_pane)),
        frame,
        "the newly active pane's head",
    );
    assert!(
        !frame.intersects(&bounds_of(cx, head(right_pane))),
        "the frame left the pane that lost the keys"
    );

    // Zoomed, the pane says so in one word: no "Active" before it.
    click(cx, "pane.zoom");
    redraw(cx);
    assert!(cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .layout()
            .active_tab()
            .and_then(|tab| tab.zoomed())
            == Some(left_pane)
    }));
    let chip = bounds_of(cx, "pane.zoomed");
    assert_stays_inside_box(chip, bounds_of(cx, head(left_pane)), "the zoomed chip");
    let both = cx.update(|window, app| {
        let metrics = view.read(app).workspace().metrics();
        crate::app::view::tab_title_width(
            window,
            &format!("{} · {}", ENGLISH.pane_active, copy::ux().pane_zoomed),
            metrics,
        )
    });
    assert!(
        chip.size.width < both,
        "the chip says \"Zoomed\" alone, not \"Active · Zoomed\": {chip:?} against {both:?}"
    );
    // Unzoomed again: the chip is drawn from exactly this state. (The test window keeps
    // a selector's last bounds, so absence is read from the model the head renders.)
    click(cx, "pane.zoom");
    assert!(cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .layout()
            .active_tab()
            .and_then(|tab| tab.zoomed())
            .is_none()
    }));
}

/// The pane head's "detach to a tab" and the top bar's focus mode are two different
/// things and look and read differently; every icon button of the top bar says what
/// it does when hovered (R2, R3).
#[gpui::test]
async fn the_detach_and_focus_buttons_differ_and_every_top_bar_icon_has_a_tooltip(
    cx: &mut TestAppContext,
) {
    let Some((_view, cx, _left, _right)) = split_tab(cx) else {
        return;
    };
    for (one, other) in [
        (Icon::PopOut, Icon::Focus),
        (Icon::PopOut, Icon::Maximize),
        (Icon::Focus, Icon::Maximize),
    ] {
        assert_ne!(one.path(), other.path(), "{one:?} and {other:?}");
        assert_ne!(
            one.svg_source(),
            other.svg_source(),
            "{one:?} and {other:?}"
        );
    }
    let detach = tooltip_of(cx, "pane.detach").expect("the detach button has a tooltip");
    let focus = tooltip_of(cx, "view.focus").expect("the focus mode button has a tooltip");
    assert!(!detach.trim().is_empty() && !focus.trim().is_empty());
    assert_ne!(detach, focus, "the two buttons say different things");

    let mut read = Vec::new();
    for selector in [
        "nav.hosts",
        "view.focus",
        "topbar.vault",
        "session.reconnect",
        "session.sidebar",
        "session.more",
        "palette.open",
        "nav.settings",
    ] {
        if cx.debug_bounds(selector).is_none() {
            continue;
        }
        let tip = tooltip_of(cx, selector);
        assert!(
            tip.as_deref().is_some_and(|tip| !tip.trim().is_empty()),
            "the top bar's {selector} says what it does when hovered: {tip:?}"
        );
        read.push(selector);
    }
    for selector in ["nav.hosts", "view.focus", "palette.open", "nav.settings"] {
        assert!(
            read.contains(&selector),
            "{selector} is on the terminal's top bar: {read:?}"
        );
    }
}

/// The list of every tab names a split tab as the strip does - by its pane - and says
/// how many panes it holds beside the name, since the title no longer carries "+N"
/// (R2, review P3).
#[gpui::test]
async fn the_tab_list_says_how_many_panes_a_split_tab_holds(cx: &mut TestAppContext) {
    let Some((_view, cx, _left, _right)) = split_tab(cx) else {
        return;
    };
    assert!(
        cx.debug_bounds("tabs.list.panes.0").is_none(),
        "nothing is listed before the list opens"
    );
    go(cx, crate::app::keymap::OpenTabsOverview);
    redraw(cx);
    let count = bounds_of(cx, "tabs.list.panes.0");
    assert_stays_inside_box(count, bounds_of(cx, "tabs.list.row.0"), "the pane count");
    for locale in [Locale::English, Locale::Chinese] {
        let words = tabs_panes_ux_for(locale)
            .tab_list_panes
            .replace("{count}", "2");
        assert!(words.contains('2') && !words.contains('+'), "{words}");
    }
}

/// A compact row draws the current tab alone, so the arrows on the strip show the
/// neighbouring tab as they reach it; the keyboard stays on the strip (R2).
#[gpui::test]
async fn in_a_compact_row_the_strip_arrows_show_the_tab_they_reach(cx: &mut TestAppContext) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    // The compact row is the smallest window at the large text size; at the regular
    // size a platform without window buttons in the row still fits the full one.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Comfortable);
            cx.notify();
        });
    });
    cx.simulate_resize(compact_header_window());
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).header_compact_for_test()),
        "the small window draws the compact row"
    );
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    cx.simulate_keystrokes(&strip_chord());
    cx.run_until_parked();
    assert_eq!(keyboard_tab(cx, &view), Some(1));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(tabs[0]),
        "the one drawn tab follows the keyboard"
    );
    assert_eq!(
        keyboard_tab(cx, &view),
        Some(0),
        "the keyboard stays on the strip"
    );
}

/// The current tab the keyboard is on wears the focus ring - its close button shows
/// anyway, so the ring is what says where the keys are - in both palettes, in the
/// regular, narrow and compact rows, without the tab changing its width; Escape takes
/// the ring away with the keyboard (R2).
#[gpui::test]
async fn the_tab_the_keyboard_is_on_wears_the_focus_ring_without_moving(cx: &mut TestAppContext) {
    for layer in [palette::SEGMENT_THUMB, palette::CHROME] {
        let ring = theme::contrast::worst(palette::FOCUS_RING, layer);
        assert!(
            ring >= GRAPHIC_CONTRAST_FLOOR,
            "the tab's focus ring is {ring:.2}:1 against {layer:?}"
        );
    }
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let rows = [
        (design_window(), Zoom::Regular, "regular"),
        (narrow_window(), Zoom::Comfortable, "narrow 115%"),
        (compact_header_window(), Zoom::Comfortable, "compact 115%"),
    ];
    for (window_size, zoom, row) in rows {
        for appearance in [theme::Appearance::Dark, theme::Appearance::Light] {
            let what = format!("{row} {appearance:?}");
            cx.simulate_resize(window_size);
            theme::set_appearance(appearance);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_zoom(zoom);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            redraw(cx);
            cx.run_until_parked();
            // The vendored GPUI keeps a selector's last bounds after the element stops
            // being drawn, so the ring's absence is read from where the keyboard is: the
            // ring is drawn exactly when the tab holds the keyboard.
            assert_eq!(
                keyboard_tab(cx, &view),
                None,
                "{what}: no tab holds the keyboard, so none is ringed"
            );
            let tab_before = bounds_of(cx, "session.tab.1");
            let title_before = bounds_of(cx, "session.tab.title.1");

            cx.simulate_keystrokes(&strip_chord());
            cx.run_until_parked();
            redraw(cx);
            assert_eq!(
                keyboard_tab(cx, &view),
                Some(1),
                "{what}: the chord puts the keyboard on the current tab"
            );
            let ring = cx
                .debug_bounds("session.tab.focus.1")
                .unwrap_or_else(|| panic!("{what}: the current tab draws no focus ring"));
            let tab = bounds_of(cx, "session.tab.1");
            assert_stays_inside_box(ring, tab, &format!("{what}: the focus ring"));
            assert!(
                ring.size.width >= tab.size.width - px(2.5)
                    && ring.size.height >= tab.size.height - px(2.5),
                "{what}: the ring runs round the whole tab ({ring:?} in {tab:?})"
            );
            assert_eq!(
                tab.size.width, tab_before.size.width,
                "{what}: the ring does not change the tab's width"
            );
            assert_eq!(
                bounds_of(cx, "session.tab.title.1"),
                title_before,
                "{what}: the ring does not move the tab's title"
            );
            assert!(
                cx.debug_bounds("session.tab.focus.0").is_none(),
                "{what}: only the tab the keyboard is on is ringed"
            );

            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            redraw(cx);
            assert_eq!(
                keyboard_tab(cx, &view),
                None,
                "{what}: Escape takes the keyboard, and with it the ring, off the strip"
            );
            assert_eq!(
                bounds_of(cx, "session.tab.1").size.width,
                tab_before.size.width,
                "{what}: the tab keeps its width when the ring goes"
            );
        }
    }
    theme::set_appearance(theme::Appearance::Dark);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Regular);
            cx.notify();
        });
    });
    cx.run_until_parked();
}

/// A restored tab that is still waiting is a keyboard stop like a live one, so the
/// current waiting tab the strip chord lands on wears the same focus ring - its close
/// button shows anyway - and Escape takes the keyboard back off it (R2).
#[gpui::test]
async fn the_current_waiting_tab_the_chord_reaches_wears_the_focus_ring(cx: &mut TestAppContext) {
    let dir = TempDir::new("pending-tab-focus-ring");
    seed(
        &dir.store(),
        vec![stored_host("prod-ssh", "10.0.0.42", 22, "ops", None)],
    );
    let host_id = dir.store().load().expect("hosts").hosts()[0].id();
    let pending_tabs = vec![
        WorkspaceTab::new(
            "waiting-one",
            PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
        )
        .expect("tab 1"),
        WorkspaceTab::new(
            "waiting-two",
            PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
        )
        .expect("tab 2"),
    ];
    let snapshot = WorkspaceSnapshot::new(pending_tabs, PanelConfig::default()).expect("snapshot");
    WorkspaceStore::at(dir.path())
        .save(&snapshot)
        .expect("save workspace");
    let (view, cx) = cx.add_window_view(|_window, cx| {
        ShelluneView::with_store_and_trust(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            TrustStore::at(dir.path()),
        )
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).pending_pane_count_for_test()) > 0,
        "the restored tabs are still waiting"
    );
    let current = cx.update(|_window, app| {
        let layout = view.read(app).workspace().layout();
        let active = layout.active_tab_id();
        layout
            .tabs()
            .iter()
            .position(|tab| Some(tab.id()) == active)
            .expect("a restored tab is current")
    });
    let tab_selector = format!("session.tab.{current}");
    let tab_before = cx
        .debug_bounds(Box::leak(tab_selector.clone().into_boxed_str()))
        .expect("the current waiting tab is drawn");
    assert_eq!(
        keyboard_tab(cx, &view),
        None,
        "no tab holds the keyboard yet"
    );

    cx.simulate_keystrokes(&strip_chord());
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        keyboard_tab(cx, &view),
        Some(current),
        "the chord puts the keyboard on the current waiting tab"
    );
    let ring_selector: &'static str =
        Box::leak(format!("session.tab.focus.{current}").into_boxed_str());
    let ring = cx
        .debug_bounds(ring_selector)
        .expect("the current waiting tab draws the focus ring");
    let tab = cx
        .debug_bounds(Box::leak(tab_selector.into_boxed_str()))
        .expect("the current waiting tab is drawn");
    assert_stays_inside_box(ring, tab, "the waiting tab's focus ring");
    assert_eq!(
        tab.size.width, tab_before.size.width,
        "the ring does not change the waiting tab's width"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        keyboard_tab(cx, &view),
        None,
        "Escape takes the keyboard, and with it the ring, off the waiting tab"
    );
}

/// Closing a tab lets go of its terminal: with a real shell behind it, and after every
/// panel, menu and dialog that works on a terminal was opened over it, nothing holds the
/// pane once the tab is closed, round after round (R6).
#[gpui::test]
async fn a_closed_tab_lets_go_of_its_terminal(cx: &mut TestAppContext) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let kept = cx.update(|_window, app| view.read(app).open_tabs());
    let press = |cx: &mut VisualTestContext, key: &str| {
        press_key(cx, key);
        redraw(cx);
    };
    let mut closed = Vec::new();
    for round in 0..3 {
        new_default_shell(cx);
        redraw(cx);
        let id = cx
            .update(|_window, app| view.read(app).active_session())
            .expect("a new shell");
        assert!(!kept.contains(&id));
        let pane = cx.update(|_window, app| {
            let pane = view.read(app).pane_of(id).expect("its terminal");
            pane.downgrade()
        });
        feed_session(cx, &view, id, REPORTED_COMMAND);
        feed_session(
            cx,
            &view,
            id,
            "a line of output\r\n".repeat(2000).as_bytes(),
        );

        // Each panel beside the terminal, and the ones that fill the window.
        cx.dispatch_action(crate::app::keymap::NotesTogglePanel);
        cx.run_until_parked();
        redraw(cx);
        cx.dispatch_action(crate::app::keymap::AiTogglePanel);
        cx.run_until_parked();
        redraw(cx);
        click(cx, "session.monitor");
        redraw(cx);
        click(cx, "monitor.side.expand");
        redraw(cx);
        press(cx, "escape");
        assert_eq!(destination_of(&view, cx), Destination::LocalShells);
        click(cx, "session.monitor");
        redraw(cx);

        // The menus and the dialogs over it.
        right_click(cx, "terminal.viewport");
        redraw(cx);
        press(cx, "escape");
        click(cx, "session.more");
        redraw(cx);
        press(cx, "escape");
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.open_command_history_for_test(cx));
        });
        cx.run_until_parked();
        redraw(cx);
        press(cx, "escape");
        cx.simulate_keystrokes(palette_keystroke());
        cx.run_until_parked();
        redraw(cx);
        press(cx, "escape");

        assert_eq!(
            cx.update(|_window, app| view.read(app).active_session()),
            Some(id),
            "round {round}: the tab is still the one on screen"
        );
        assert!(pane.upgrade().is_some());
        cx.update(|_window, app| view.update(app, |view, cx| view.close_session(id, cx)));
        cx.run_until_parked();
        redraw(cx);
        closed.push(pane);
        assert_eq!(cx.update(|_window, app| view.read(app).open_tabs()), kept);
    }
    // The reader of a real shell ends on its own thread.
    let gone = wait_for(|| {
        cx.run_until_parked();
        closed.iter().all(|pane| pane.upgrade().is_none())
    });
    assert!(
        gone,
        "still held: {:?}",
        closed
            .iter()
            .map(|pane| pane.upgrade().is_some())
            .collect::<Vec<_>>()
    );
    for id in kept {
        let pane = cx.update(|_window, app| {
            let pane = view.read(app).pane_of(id).expect("its terminal");
            pane.downgrade()
        });
        cx.update(|_window, app| view.update(app, |view, cx| view.close_session(id, cx)));
        cx.run_until_parked();
        redraw(cx);
        assert!(
            wait_for(|| {
                cx.run_until_parked();
                pane.upgrade().is_none()
            }),
            "the last tabs are let go too"
        );
    }
}
