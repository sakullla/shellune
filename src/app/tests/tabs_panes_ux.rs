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

    for viewport in [design_window(), wide_representative_window()] {
        cx.simulate_resize(viewport);
        cx.run_until_parked();
        let metrics = cx.update(|_, app| view.read(app).workspace().metrics());
        assert!(!cx.update(|_, app| view.read(app).header_compact_for_test()));
        let min = cx.update(|_window, app| view.read(app).tab_min_width_for_test());
        assert_hosts_tab_whole(cx, viewport);
        // The pinned hosts tab is its icon alone at every width; its name is in the
        // tooltip, and the sidebar of the page it opens names the list.
        assert!(
            cx.debug_bounds("nav.hosts.title").is_none(),
            "the hosts tab draws no word ({viewport:?})"
        );
        // R11: The lightweight tab overview button stays always reachable whenever tabs exist.
        let listed = cx.update(|_window, app| view.read(app).tab_list_control_shown_for_test());
        assert!(
            listed,
            "the tab overview control stays reachable whenever tabs exist ({viewport:?})"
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
        scroll_tab_strip_to_start(cx, &view);
        assert_tab_in_view(cx, "session.tab.0");
        assert_tab_holds_its_parts(cx, 0, min, metrics);
        let title = bounds_of(cx, "session.tab.title.0");
        let close = bounds_of(cx, "session.tab.close.0");
        assert!(
            title.right() <= close.left() + px(0.5),
            "the long title stops before its close button: {title:?} then {close:?}"
        );
        assert!(
            cx.debug_bounds("session.tab.dot.0.pulse").is_none(),
            "a live tab's dot is still"
        );
    }
}

#[gpui::test]
async fn tab_overview_preserves_notification_marks_and_focusing_clears_them(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let background = cx.update(|_window, app| view.read(app).open_tabs())[0];
    let viewport = design_window();
    cx.simulate_resize(viewport);
    focus_root(&view, cx);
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
            "{selector} keeps its notification mark readable: {mark:?}"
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

/// Consolidated scenario covering: a_split_keeps_its_pane_head_buttons_inside_the_pane, start_all_starts_every_waiting_local_pane.
#[gpui::test]
async fn split_pane_header_bounds_and_start_all_waiting_panes(cx: &mut TestAppContext) {
    // --- a_split_keeps_its_pane_head_buttons_inside_the_pane ---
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

    for appearance in [theme::Appearance::Dark, theme::Appearance::Light] {
        theme::set_appearance(appearance);
        for win_size in [design_window(), wide_representative_window()] {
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

    // Keyboard-focusing the split divider reveals an in-band grip (never overflowing onto
    // adjacent terminal content/scrollbars) and nudges cleanly with arrow keys (R4).
    assert!(split_cx.debug_bounds("pane.divider.grip").is_none());
    split_cx.update(|window, app| {
        split_view.update(app, |v, cx| {
            v.focus_first_split_divider_for_test(window, cx)
        });
    });
    split_cx.run_until_parked();
    let divider_box = bounds_of(split_cx, "pane.divider");
    let grip_box = bounds_of(split_cx, "pane.divider.grip");
    assert_inside_box(grip_box, divider_box, "pane.divider.grip stays in-band");
    assert!(
        split_cx.debug_bounds("pane.resize.less").is_none()
            && split_cx.debug_bounds("pane.resize.more").is_none(),
        "overflowing 24x24 divider chevrons are removed"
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

    // Inactive pane (left_pane_id) stays calm at rest and reveals Zoom/Detach/Close on hover (R4).
    let inactive_zoom_sel: &'static str =
        Box::leak(format!("pane.zoom.{left_pane_id}").into_boxed_str());
    assert!(
        split_cx.debug_bounds(inactive_zoom_sel).is_none(),
        "inactive pane header hides action buttons at rest"
    );
    let head_sel_hover: &'static str =
        Box::leak(format!("pane.head.{left_pane_id}").into_boxed_str());
    let inactive_head = bounds_of(split_cx, head_sel_hover);
    split_cx.simulate_mouse_move(inactive_head.center(), None, Modifiers::default());
    split_cx.run_until_parked();
    let zbounds = split_cx
        .debug_bounds(inactive_zoom_sel)
        .expect("hovering inactive split pane header reveals one-click zoom button");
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
    cx.simulate_resize(design_window());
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

/// Three local shells in three tabs, the last one on screen.
fn three_shells(cx: &mut TestAppContext) -> Option<(Entity<ShelluneView>, &mut VisualTestContext)> {
    let (view, cx) = two_shells(cx)?;
    new_default_shell(cx);
    (cx.update(|_window, app| view.read(app).open_tabs().len()) == 3).then_some((view, cx))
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

    // Pane count and close must not overlap the title in either language.
    cx.simulate_resize(design_window());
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
    assert!(!detach.trim().is_empty());

    let mut read = Vec::new();
    for selector in [
        "nav.hosts",
        "topbar.vault",
        "session.reconnect",
        "session.sidebar.ai",
        "session.sidebar.notes",
        "session.monitor",
        "workbench.drawer.toggle",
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
    assert!(
        cx.debug_bounds("view.focus").is_none(),
        "focus mode is in the session's menu and the palette (R3)"
    );
    for selector in ["nav.hosts", "palette.open", "nav.settings"] {
        assert!(
            read.contains(&selector),
            "{selector} is on the terminal's top bar: {read:?}"
        );
    }
}

/// The focus ring stays inside its tab in both palettes and disappears on Escape.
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
    for window_size in [design_window(), wide_representative_window()] {
        for appearance in [theme::Appearance::Dark, theme::Appearance::Light] {
            let what = format!("{window_size:?} {appearance:?}");
            cx.simulate_resize(window_size);
            theme::set_appearance(appearance);
            cx.run_until_parked();
            redraw(cx);
            cx.run_until_parked();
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

/// Dragging another tab over the terminal edge drop zone previews the split target and
/// losslessly merges both sessions into one split tab without disconnecting (R4).
#[gpui::test]
async fn drag_tab_onto_terminal_edge_drop_zone_previews_and_merges_without_disconnect(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    assert_eq!(tabs.len(), 2);
    // Show tab 0 so dragging tab 1 onto the right edge merges tab 1 into tab 0.
    show_remote_terminal(cx, &view, tabs[0]);
    redraw(cx);

    let tab1 = bounds_of(cx, "session.tab.1");
    let viewport = bounds_of(cx, "terminal.viewport");
    let right_drop = point(
        viewport.origin.x + viewport.size.width * 0.88,
        viewport.origin.y + viewport.size.height * 0.5,
    );

    cx.simulate_mouse_down(tab1.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_move(right_drop, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.debug_bounds("tab.drag.split_preview.right").is_some(),
        "dragging tab 1 onto the right edge of tab 0 previews a Right split"
    );

    cx.simulate_mouse_up(right_drop, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    redraw(cx);

    assert!(
        !cx.update(|_window, app| view.read(app).tab_drag_active_for_test()),
        "releasing mouse finishes the tab drag"
    );
    let (tab_count, pane_count, both_live) = cx.update(|_window, app| {
        let v = view.read(app);
        let tab_count = v.workspace().layout().tabs().len();
        let pane_count = v
            .workspace()
            .layout()
            .active_tab()
            .map_or(0, |t| t.pane_count());
        let both_live = tabs.iter().all(|id| {
            v.pane_of(*id)
                .is_some_and(|p| p.read(app).state().accepts_input())
        });
        (tab_count, pane_count, both_live)
    });
    assert_eq!(tab_count, 1, "merged into one split tab");
    assert_eq!(pane_count, 2, "both panes live side-by-side");
    assert!(
        both_live,
        "neither session disconnected during drag-to-split"
    );

    // Regression (T4-A1 P2): after a 2-to-1 drag-to-split leaves a single tab,
    // tab_drag_suppress_click must not swallow the next click on the sole tab.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.select_for_test(Destination::Hosts, window, cx)
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Hosts
    );
    click(cx, "session.tab.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::LocalShells,
        "first click on the sole remaining merged tab activates it immediately"
    );
}

/// Broadcast spans multiple open tabs via a non-blocking inline bar + popover, marks
/// every participating tab and pane, supports pause/resume, and auto-prunes closed tabs (R4).
#[gpui::test]
async fn cross_tab_non_blocking_broadcast_bar_badges_pause_and_auto_prune(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let s1 = live_remote(cx, &view);
    let s2 = live_remote_second(cx, &view, s1);
    show_remote_terminal(cx, &view, s1);
    redraw(cx);

    let p1 = cx.update(|_window, app| view.read(app).pane_of(s1).unwrap().clone());
    let p2 = cx.update(|_window, app| view.read(app).pane_of(s2).unwrap().clone());
    cx.update(|window, app| window.focus(p1.read(app).focus_handle()));
    cx.run_until_parked();

    // Start cross-tab broadcast from tab 0 (single pane in tab 0, second live terminal in tab 1).
    let key = Keymap::defaults(Platform::current())
        .keystroke("broadcast.toggle")
        .expect("broadcast.toggle default")
        .to_owned();
    cx.simulate_keystrokes(&key);
    cx.run_until_parked();
    redraw(cx);

    assert!(
        cx.debug_bounds("broadcast.bar").is_some(),
        "inline non-blocking broadcast bar appears above the terminal"
    );
    assert!(
        cx.debug_bounds("broadcast.picker").is_some(),
        "non-blocking target popover opens"
    );
    assert!(
        !cx.update(|_window, app| view.read(app).has_blocking_modal_for_test(app)),
        "broadcast target popover must be non-blocking"
    );
    assert!(
        cx.debug_bounds("session.tab.broadcast.0").is_some()
            && cx.debug_bounds("session.tab.broadcast.1").is_some(),
        "both participating tabs display broadcast badges"
    );

    // Dismiss popover and type in tab 0 -> reaches tab 1 across tabs!
    press_key(cx, "escape");
    assert!(
        !cx.update(|_window, app| view.read(app).broadcast_picker_open_for_test()),
        "Escape closes the non-blocking broadcast target popover"
    );
    cx.update(|window, app| window.focus(p1.read(app).focus_handle()));
    cx.run_until_parked();
    cx.simulate_input("uptime");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| String::from_utf8_lossy(p1.read(app).sent()).contains("uptime"))
            && cx.update(|_window, app| {
                String::from_utf8_lossy(p2.read(app).sent()).contains("uptime")
            }),
        "cross-tab broadcast forwards input from tab 0 to tab 1"
    );

    // Pause stops forwarding without dropping the target set; resume restores it.
    click(cx, "broadcast.bar.pause");
    cx.update(|window, app| window.focus(p1.read(app).focus_handle()));
    cx.run_until_parked();
    cx.simulate_input("only1");
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| String::from_utf8_lossy(p2.read(app).sent()).contains("only1")),
        "paused broadcast does not forward to other tabs"
    );
    click(cx, "broadcast.bar.pause");
    cx.update(|window, app| window.focus(p1.read(app).focus_handle()));
    cx.run_until_parked();
    cx.simulate_input("resumed");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| String::from_utf8_lossy(p2.read(app).sent()).contains("resumed")),
        "resuming broadcast restores cross-tab forwarding"
    );

    // Closing tab 1 auto-prunes its session and cleanly ends the group (<2 left).
    let tab2 = cx.update(|_window, app| view.read(app).workspace().tab_of_session(s2).unwrap());
    cx.update(|_window, app| view.update(app, |v, cx| v.close_tab_for_test(tab2, cx)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).broadcast_group_count_for_test()),
        0
    );
}

/// Cross-tab broadcast invariants (T4-A1 P1 regression):
/// 1. Removing all panes of `anchor_tab` in a 3-tab broadcast clears badges & bar on that
///    tab and re-anchors the remaining 2-tab group cleanly.
/// 2. `Select all live` in `All open tabs` scope strips sessions from other active groups
///    so no session ever belongs to two groups simultaneously.
#[gpui::test]
async fn cross_tab_broadcast_reanchors_on_anchor_removal_and_select_all_strips_other_groups(
    cx: &mut TestAppContext,
) {
    let connect_new =
        |cx: &mut VisualTestContext, view: &Entity<ShelluneView>, known: &[SessionId]| {
            click(cx, "nav.hosts");
            click(cx, "hosts.more.0");
            click(cx, "host.menu.connect");
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.script_remote_attempt(
                        vec![
                            shellune_ssh::RemoteEvent::Connected,
                            shellune_ssh::RemoteEvent::Data(b"ready\r\n$ ".to_vec()),
                        ],
                        cx,
                    );
                });
            });
            cx.run_until_parked();
            cx.update(|_window, app| {
                view.update(app, |view, cx| view.pump_remote_once(cx));
            });
            cx.run_until_parked();
            cx.update(|_window, app| {
                view.read(app)
                    .workspace()
                    .sessions()
                    .items()
                    .iter()
                    .find(|session| {
                        !known.contains(&session.id())
                            && session.kind().is_remote()
                            && matches!(session.state(), SessionState::Connected)
                    })
                    .map(|session| session.id())
            })
            .expect("new remote session connected")
        };

    // Part 1: 3-tab broadcast; unchecking anchor_tab's sole pane removes tab 0 cleanly.
    {
        let (view, vcx) = remote_view(cx);
        vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        let s1 = live_remote(vcx, &view);
        let s2 = connect_new(vcx, &view, &[s1]);
        let s3 = connect_new(vcx, &view, &[s1, s2]);
        show_remote_terminal(vcx, &view, s1);
        redraw(vcx);

        let (t1, t2, t3) = vcx.update(|_window, app| {
            let ws = view.read(app).workspace();
            (
                ws.tab_of_session(s1).unwrap(),
                ws.tab_of_session(s2).unwrap(),
                ws.tab_of_session(s3).unwrap(),
            )
        });

        let key = Keymap::defaults(Platform::current())
            .keystroke("broadcast.toggle")
            .expect("broadcast.toggle default")
            .to_owned();
        vcx.simulate_keystrokes(&key);
        vcx.run_until_parked();
        redraw(vcx);

        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_members_for_test(t1)),
            vec![s1, s2, s3]
        );
        // Uncheck tab 0's pane (row 0 in AllTabs picker).
        click(vcx, "broadcast.picker.row.0");
        redraw(vcx);

        assert!(
            vcx.update(|_window, app| view.read(app).broadcast_members_for_test(t1).is_empty()),
            "removed anchor tab must no longer match any broadcast group"
        );
        assert!(
            !vcx.update(|_window, app| view.read(app).tab_in_broadcast_for_test(t1)),
            "removed anchor tab must not participate in broadcast (no tab badge or broadcast bar)"
        );
        assert!(
            vcx.update(|_window, app| {
                view.read(app).tab_in_broadcast_for_test(t2)
                    && view.read(app).tab_in_broadcast_for_test(t3)
            }),
            "remaining participating tabs stay marked as broadcasting"
        );
        assert!(
            vcx.debug_bounds("session.tab.broadcast.1").is_some()
                && vcx.debug_bounds("session.tab.broadcast.2").is_some(),
            "remaining participating tabs keep their broadcast badges"
        );
        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_members_for_test(t2)),
            vec![s2, s3]
        );
        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_members_for_test(t3)),
            vec![s2, s3]
        );

        // Input on s1 must NOT reach s2/s3; input on s2 MUST reach s3 only.
        let p1 = vcx.update(|_window, app| view.read(app).pane_of(s1).unwrap().clone());
        let p2 = vcx.update(|_window, app| view.read(app).pane_of(s2).unwrap().clone());
        let p3 = vcx.update(|_window, app| view.read(app).pane_of(s3).unwrap().clone());
        vcx.update(|window, app| window.focus(p1.read(app).focus_handle()));
        vcx.run_until_parked();
        vcx.simulate_input("solo1");
        vcx.run_until_parked();
        assert!(
            !vcx.update(
                |_window, app| String::from_utf8_lossy(p2.read(app).sent()).contains("solo1")
            ),
            "unparticipating anchor tab must not broadcast"
        );
        show_remote_terminal(vcx, &view, s2);
        vcx.update(|window, app| window.focus(p2.read(app).focus_handle()));
        vcx.run_until_parked();
        vcx.simulate_input("pair23");
        vcx.run_until_parked();
        assert!(
            vcx.update(
                |_window, app| String::from_utf8_lossy(p3.read(app).sent()).contains("pair23")
            ) && !vcx.update(|_window, app| {
                String::from_utf8_lossy(p1.read(app).sent()).contains("pair23")
            }),
            "re-anchored group forwards between tab 1 and tab 2 only"
        );
    }
    close_test_windows(cx);

    // Part 2: Two separate split-tab broadcast groups; `Select all live` in AllTabs scope
    // strips sessions from the other group so input routes symmetrically.
    {
        let (view, vcx) = remote_view(cx);
        vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        let a1 = live_remote(vcx, &view);
        let a2 = connect_new(vcx, &view, &[a1]);
        let b1 = connect_new(vcx, &view, &[a1, a2]);
        let b2 = connect_new(vcx, &view, &[a1, a2, b1]);

        // Merge a2 into a1's tab and b2 into b1's tab so we have two 2-pane split tabs.
        show_remote_terminal(vcx, &view, a1);
        let tab_a2 =
            vcx.update(|_window, app| view.read(app).workspace().tab_of_session(a2).unwrap());
        vcx.update(|window, app| {
            view.update(app, |v, cx| {
                v.merge_tab_into_active_split(
                    tab_a2,
                    shellune_core::SplitAxis::LeftRight,
                    window,
                    cx,
                )
            })
        });
        vcx.run_until_parked();

        show_remote_terminal(vcx, &view, b1);
        let tab_b2 =
            vcx.update(|_window, app| view.read(app).workspace().tab_of_session(b2).unwrap());
        vcx.update(|window, app| {
            view.update(app, |v, cx| {
                v.merge_tab_into_active_split(
                    tab_b2,
                    shellune_core::SplitAxis::LeftRight,
                    window,
                    cx,
                )
            })
        });
        vcx.run_until_parked();

        let (tab_a, tab_b) = vcx.update(|_window, app| {
            let ws = view.read(app).workspace();
            (
                ws.tab_of_session(a1).unwrap(),
                ws.tab_of_session(b1).unwrap(),
            )
        });
        assert_ne!(tab_a, tab_b);

        let key = Keymap::defaults(Platform::current())
            .keystroke("broadcast.toggle")
            .expect("broadcast.toggle default")
            .to_owned();

        // Start group 0 in tab_a ([a1, a2]).
        click(vcx, "session.tab.0");
        redraw(vcx);
        vcx.simulate_keystrokes(&key);
        vcx.run_until_parked();
        press_key(vcx, "escape");

        // Start group 1 in tab_b ([b1, b2]).
        click(vcx, "session.tab.1");
        redraw(vcx);
        vcx.simulate_keystrokes(&key);
        vcx.run_until_parked();
        redraw(vcx);

        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_group_count_for_test()),
            2,
            "two disjoint split-tab broadcast groups exist"
        );

        // Switch picker to AllTabs and click Select all live -> strips group 0 cleanly.
        click(vcx, "broadcast.picker.scope.all");
        redraw(vcx);
        click(vcx, "broadcast.picker.select_all");
        redraw(vcx);

        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_group_count_for_test()),
            1,
            "Select all live must strip stolen sessions from other groups"
        );
        assert_eq!(
            vcx.update(|_window, app| view.read(app).broadcast_members_for_test(tab_b)),
            vec![a1, a2, b1, b2]
        );

        // Typing in stolen pane a1 must now broadcast symmetrically to b1 and b2.
        press_key(vcx, "escape");
        click(vcx, "session.tab.0");
        redraw(vcx);
        let pa1 = vcx.update(|_window, app| view.read(app).pane_of(a1).unwrap().clone());
        let pb1 = vcx.update(|_window, app| view.read(app).pane_of(b1).unwrap().clone());
        let pb2 = vcx.update(|_window, app| view.read(app).pane_of(b2).unwrap().clone());
        vcx.update(|window, app| window.focus(pa1.read(app).focus_handle()));
        vcx.run_until_parked();
        vcx.simulate_input("all4sync");
        vcx.run_until_parked();
        assert!(
            vcx.update(
                |_window, app| String::from_utf8_lossy(pb1.read(app).sent()).contains("all4sync")
            ) && vcx.update(|_window, app| {
                String::from_utf8_lossy(pb2.read(app).sent()).contains("all4sync")
            }),
            "typing in stolen pane a1 must reach b1 and b2 symmetrically"
        );
    }
    close_test_windows(cx);
}

/// Workspace-grade Command Blocks drawer filters by status, inspects multi-line output,
/// jumps to scrollback, saves snippet/runbook, and keeps Terminal Find Bar standalone (R4).
#[gpui::test]
async fn workspace_command_blocks_drawer_filters_inspects_jumps_and_saves(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);

    // Feed two OSC 133 shell-integration command blocks: one succeeded, one failed with multi-line output.
    feed_session(
        cx,
        &view,
        id,
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C\x07line-one\r\nline-two\r\n\x1b]133;D;0\x07\
          \x1b]133;A\x07$ \x1b]133;B\x07false-cmd\r\n\x1b]133;C\x07err line 1\r\nerr line 2\r\n\x1b]133;D;1\x07",
    );
    redraw(cx);

    // Open Command Blocks in bottom workbench drawer via palette / drawer tab.
    cx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.open_bottom_drawer_tab_for_test(crate::app::workbench::BottomDrawerTab::Blocks, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);

    assert!(cx.debug_bounds("drawer.blocks.filters").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.output").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.jump").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.rerun").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.copy_cmd").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.copy_out").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.copy_both").is_some());
    assert!(
        cx.debug_bounds("drawer.blocks.detail.save_snippet")
            .is_some()
    );
    assert!(
        cx.debug_bounds("drawer.blocks.detail.save_runbook")
            .is_some()
    );

    // Filter down to Failed blocks only -> multi-line output lines render in detail pane.
    assert_eq!(
        cx.update(|_window, app| view.read(app).drawer_blocks_filtered_count_for_test(app)),
        2
    );
    click(cx, "drawer.blocks.filter.failed");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).drawer_blocks_filtered_count_for_test(app)),
        1,
        "Failed filter narrows list to only the non-zero exit command block"
    );
    assert!(cx.debug_bounds("drawer.block.0").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.line.0").is_some());
    assert!(cx.debug_bounds("drawer.blocks.detail.line.1").is_some());

    // Jump to scrollback succeeds without error.
    click(cx, "drawer.blocks.detail.jump");

    // Save as Snippet and Save as Runbook both wire cleanly.
    click(cx, "drawer.blocks.detail.save_runbook");
    redraw(cx);

    // Terminal Find Bar opens standalone without legacy cramped block list inside it.
    let pane = cx.update(|_window, app| view.read(app).pane_of(id).unwrap().clone());
    cx.update(|window, app| {
        pane.update(app, |p, cx| p.toggle_search(window, cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.debug_bounds("terminal.search.query").is_some());
    assert!(
        cx.debug_bounds("terminal.blocks.filter.all").is_none(),
        "Terminal Find Bar stays cleanly standalone"
    );
}

/// Command Palette binds Ctrl+K in OutsideTerminal on Windows/Linux (leaving terminal Ctrl+K
/// untouched per R10), supports >, @, # mode prefixes with an active-mode chip, and labels
/// Destination::LocalShells as Workspace (R5).
#[gpui::test]
async fn command_palette_ctrl_k_outside_terminal_prefixes_and_workspace_label(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        Destination::LocalShells.label(Locale::English.strings()),
        "Workspace"
    );
    assert_eq!(
        Destination::LocalShells.label(Locale::Chinese.strings()),
        "活动工作区"
    );

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);

    // On Home (OutsideTerminal), Ctrl+K (or Cmd+K on macOS) opens Command Palette.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.select_for_test(Destination::Hosts, window, cx)
        });
    });
    cx.run_until_parked();
    let quick_key = if Platform::current() == Platform::MacOs {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    cx.simulate_keystrokes(quick_key);
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).palette_open()),
        "{quick_key} opens Command Palette outside a terminal"
    );

    // Test >, @, # mode prefixes and active-mode chip.
    for prefix in [">", "@", "#"] {
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.simulate_keystrokes(quick_key);
        cx.run_until_parked();
        cx.simulate_input(prefix);
        cx.run_until_parked();
        redraw(cx);
        assert!(
            cx.debug_bounds("palette.mode_chip").is_some(),
            "prefix `{prefix}` shows active-mode chip"
        );
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Inside a terminal on Windows/Linux, Ctrl+K MUST NOT open Command Palette (R10)!
    if Platform::current() != Platform::MacOs {
        show_remote_terminal(cx, &view, id);
        let pane = cx.update(|_window, app| view.read(app).pane_of(id).unwrap().clone());
        cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-k");
        cx.run_until_parked();
        assert!(
            !cx.update(|_window, app| view.read(app).palette_open()),
            "Ctrl+K inside a terminal must not hijack shell Ctrl+K on Linux/Windows (R10)"
        );
        assert!(
            cx.update(|_window, app| pane.read(app).sent().contains(&0x0b)),
            "Ctrl+K reaches the terminal PTY as 0x0b"
        );
    }
}

#[gpui::test]
async fn palette_scope_and_empty_state_keep_the_query_and_return_focus(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    go(cx, crate::app::actions::OpenPalette);
    let field = cx.update(|_, app| view.read(app).palette_field().unwrap().clone());
    cx.simulate_input("10.0.0.5");
    cx.run_until_parked();
    let check = |cx: &mut VisualTestContext, expected: &str, first: Option<&str>| {
        cx.update(|window, app| {
            assert!(field.read(app).focus_handle().is_focused(window));
            assert_eq!(field.read(app).text(), expected);
            assert_eq!(view.read(app).palette_selected_title().as_deref(), first);
        });
    };
    check(cx, "10.0.0.5", Some("web"));
    click(cx, "palette.connections");
    check(cx, "@ 10.0.0.5", Some("web"));
    click(cx, "palette.library");
    check(cx, "# 10.0.0.5", None);
    assert!(cx.debug_bounds("palette.empty").is_some());
    press_key(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).palette_open()));
    click(cx, "palette.reset");
    check(cx, "10.0.0.5", Some("web"));
    assert!(cx.debug_bounds("palette.empty").is_none());
    click(cx, "palette.commands");
    check(cx, "> 10.0.0.5", None);
    click(cx, "palette.all");
    check(cx, "10.0.0.5", Some("web"));
    cx.simulate_input("unmatchedquery");
    cx.run_until_parked();
    click(cx, "palette.reset");
    cx.update(|window, app| {
        assert!(field.read(app).focus_handle().is_focused(window));
        assert!(field.read(app).text().is_empty());
        assert!(!view.read(app).palette_titles().is_empty());
    });
}

#[gpui::test]
async fn palette_selection_stays_visible_through_group_boundaries_and_reopening(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    go(cx, crate::app::actions::OpenPalette);
    let titles = cx.update(|_, app| view.read(app).palette_titles());
    let verify = |cx: &mut VisualTestContext, index: usize| {
        redraw(cx);
        let list = bounds_of(cx, "palette.list");
        let selected = cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.palette_selected_title().as_ref(), Some(&titles[index]));
            v.palette_selection_bounds().unwrap()
        });
        assert_inside_bounds(selected, list, &format!("result {index}"));
    };
    verify(cx, 0);
    hover(cx, "palette.item.0");
    for index in 1..titles.len() {
        press_key(cx, "down");
        verify(cx, index);
    }
    press_key(cx, "down");
    verify(cx, 0);
    press_key(cx, "up");
    verify(cx, titles.len() - 1);
    press_key(cx, "home");
    verify(cx, 0);
    press_key(cx, "pagedown");
    verify(cx, 8);
    press_key(cx, "end");
    verify(cx, titles.len() - 1);
    press_key(cx, "escape");
    go(cx, crate::app::actions::OpenPalette);
    verify(cx, 0);
}

#[gpui::test]
async fn palette_never_runs_or_moves_a_result_while_choosing_an_ime_candidate(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let (view, cx) = remote_view(cx);
    go(cx, crate::app::actions::OpenPalette);
    let first = cx.update(|_, app| view.read(app).palette_selected_title());
    assert!(first.is_some());
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "web", None, window, cx);
        });
    });
    cx.run_until_parked();
    // Marked text is rendered by the field but only enters the search
    // model after the platform commits the candidate.
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title()),
        first
    );
    for key in ["down", "up", "tab", "enter", "shift-enter", "escape"] {
        press_key(cx, key);
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.palette_open(), "{key} belongs to the input method");
            assert_eq!(v.palette_selected_title(), first);
            assert!(v.open_tabs().is_empty());
        });
    }
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_text_in_range(None, "web", window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .as_deref(),
        Some("web")
    );
}

// All windows here use display-only terminal surfaces.
fn switcher_fixture<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    Vec<SessionId>,
) {
    let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let ids = cx.update(|window, app| {
        view.update(app, |view, cx| {
            names
                .iter()
                .map(|name| {
                    view.attach_local_shell_for_test(
                        LocalShell::new(*name, *name),
                        b"$ ",
                        Some(window),
                        cx,
                    )
                })
                .collect()
        })
    });
    cx.run_until_parked();
    (view, cx, ids)
}

#[gpui::test]
async fn tab_switcher_filters_in_place_and_forward_delete_belongs_to_the_query(
    cx: &mut TestAppContext,
) {
    let (view, cx, ids) = switcher_fixture(cx, &["web-01", "api-02", "api-03", "db-04"]);
    click(cx, "tabs.list.open");
    let search = bounds_of(cx, "tabs.list.search");
    cx.simulate_input("api");
    assert!(cx.debug_bounds("tabs.list.row.0").is_none());
    assert!(cx.debug_bounds("tabs.list.row.1").is_some());
    assert!(cx.debug_bounds("tabs.list.row.2").is_some());
    assert_eq!(bounds_of(cx, "tabs.list.search"), search);
    cx.simulate_keystrokes("delete");
    assert!(cx.update(|_, app| view.read(app).tab_list_open()));
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), ids);
    cx.simulate_input("absent");
    assert!(cx.debug_bounds("tabs.list.empty").is_some());
    assert_eq!(bounds_of(cx, "tabs.list.search"), search);
    click(cx, "tabs.list.reset");
    assert!(cx.debug_bounds("tabs.list.row.3").is_some());
    assert!(cx.debug_bounds("tabs.list.clear").is_none());
    cx.simulate_input("api");
    cx.simulate_keystrokes("down enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(ids[2])
    );
    assert!(!cx.update(|_, app| view.read(app).tab_list_open()));
}

#[gpui::test]
async fn tab_switcher_opens_the_matching_split_even_when_it_is_not_the_tab_anchor(
    cx: &mut TestAppContext,
) {
    let (view, cx, ids) = switcher_fixture(cx, &["pipeline", "console"]);
    let matched = cx.update(|window, app| {
        view.update(app, |view, cx| {
            assert!(
                view.workspace_mut_for_test()
                    .arm_split(SplitAxis::LeftRight)
            );
            let id = view.attach_local_shell_for_test(
                LocalShell::new("job-watch", "watch"),
                b"$ ",
                Some(window),
                cx,
            );
            view.activate(ids[1], cx);
            view.activate(ids[0], cx);
            id
        })
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), ids);
    click(cx, "tabs.list.open");
    cx.simulate_input("job-watch");
    assert!(cx.debug_bounds("tabs.list.row.1").is_some());
    assert!(cx.debug_bounds("tabs.list.panes.1").is_some());
    assert!(cx.debug_bounds("tabs.list.row.0").is_none());
    cx.simulate_keystrokes("enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(matched)
    );
    assert!(cx.update(|window, app| {
        view.read(app)
            .pane_of(matched)
            .unwrap()
            .read(app)
            .focus_handle()
            .is_focused(window)
    }));
}

#[gpui::test]
async fn tab_rename_cancel_preserves_the_colour_and_search_and_save_applies_both_changes(
    cx: &mut TestAppContext,
) {
    let (view, cx, ids) = switcher_fixture(cx, &["gateway", "worker"]);
    name_tabs(cx, &view, &["gateway-dev", "worker-prod"]);
    let tab = cx.update(|_, app| view.read(app).workspace().tab_of_session(ids[0]).unwrap());
    let name = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .workspace()
                .tab_custom_title(tab)
                .map(str::to_owned)
        })
    };
    let accent =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).workspace().tab_accent(tab));
    click(cx, "tabs.list.open");
    cx.simulate_input("gateway");
    cx.simulate_keystrokes("f2");
    assert!(cx.debug_bounds("tab.rename.dialog").is_some());
    cx.simulate_input("unwanted");
    click(cx, "tab.rename.accent.teal");
    assert!(cx.debug_bounds("tab.rename.accent.chosen").is_some());
    assert_eq!(name(cx).as_deref(), Some("gateway-dev"));
    assert_eq!(accent(cx), None);
    click(cx, "tab.rename.cancel");
    assert!(cx.debug_bounds("tabs.list.row.0").is_some());
    assert!(cx.debug_bounds("tabs.list.row.1").is_none());
    assert_eq!(accent(cx), None);
    cx.simulate_keystrokes("f2");
    cx.simulate_input("gateway-main");
    click(cx, "tab.rename.accent.iris");
    click(cx, "tab.rename.save");
    assert_eq!(name(cx).as_deref(), Some("gateway-main"));
    assert_eq!(accent(cx), Some(TabAccent::Iris));
    assert!(cx.debug_bounds("tabs.list.accent.0").is_some());
    click(cx, "tabs.list.rename.0");
    click(cx, "tab.rename.auto");
    assert_eq!(name(cx).as_deref(), Some("gateway-main"));
    cx.simulate_keystrokes("enter");
    assert_eq!(name(cx), None);
    assert_eq!(accent(cx), Some(TabAccent::Iris));
    assert!(cx.debug_bounds("tabs.list.clear").is_some());
    cx.simulate_keystrokes("escape");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(ids[1])
    );
}

#[gpui::test]
async fn long_tab_names_are_preserved_until_the_user_explicitly_shortens_and_saves(
    cx: &mut TestAppContext,
) {
    let (view, cx, ids) = switcher_fixture(cx, &["source", "build"]);
    click(cx, "tabs.list.open");
    click(cx, "tabs.list.rename.0");
    let long = "a".repeat(shellune_core::MAX_TAB_NAME_CHARS + 3);
    cx.simulate_input(&long);
    let name =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).tab_label_for_test(ids[0]));
    assert!(cx.debug_bounds("tab.rename.limit").is_some());
    cx.simulate_keystrokes("enter");
    click(cx, "tab.rename.save");
    assert_eq!(name(cx), "source");
    click(cx, "tab.rename.trim");
    assert!(cx.debug_bounds("tab.rename.limit").is_none());
    let undo = if Platform::current() == Platform::MacOs {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    cx.simulate_keystrokes(undo);
    assert!(cx.debug_bounds("tab.rename.limit").is_some());
    click(cx, "tab.rename.trim");
    cx.simulate_keystrokes("enter");
    assert_eq!(name(cx), "a".repeat(shellune_core::MAX_TAB_NAME_CHARS));
    assert!(cx.debug_bounds("tabs.list.search").is_some());
}

fn drawer_transcript(prefix: &str, count: usize) -> Vec<u8> {
    let mut transcript = String::new();
    for index in 0..count {
        transcript.push_str(&format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07{prefix}-{index:03}\r\n\x1b]133;C\x07result-{index:03}\r\n\x1b]133;D;{}\x07",
            index % 2,
        ));
    }
    transcript.into_bytes()
}

fn copy_drawer_command(cx: &mut VisualTestContext) -> String {
    click(cx, "drawer.blocks.detail.copy_cmd");
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap()
}

#[gpui::test]
async fn drawer_blocks_searches_retained_output_and_pages_past_sixty_without_running(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    feed_session(cx, &view, id, &drawer_transcript("inspect", 96));
    let pane = cx.update(|_, app| view.read(app).pane_of(id).unwrap().clone());
    let before = typed(cx, &pane);
    go(cx, crate::app::actions::ToggleBottomDrawer);
    click(cx, "drawer.tab.blocks");
    redraw(cx);
    let count = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).drawer_blocks_filtered_count_for_test(app))
    };
    assert_eq!(count(cx), 96);
    assert!(cx.debug_bounds("drawer.block.75").is_none());
    click(cx, "drawer.blocks.search");
    for _ in 0..26 {
        press_key(cx, "pagedown");
    }
    assert_inside_bounds(
        bounds_of(cx, "drawer.block.95"),
        bounds_of(cx, "drawer.blocks.list"),
        "oldest retained block",
    );
    assert_eq!(copy_drawer_command(cx), "inspect-000");
    feed_session(cx, &view, id, &drawer_transcript("newer", 1));
    redraw(cx);
    assert_eq!(copy_drawer_command(cx), "inspect-000");
    type_into(cx, "drawer.blocks.search", "result-003");
    redraw(cx);
    assert_eq!(count(cx), 1);
    assert_eq!(copy_drawer_command(cx), "inspect-003");
    click(cx, "drawer.blocks.filter.succeeded");
    redraw(cx);
    assert_eq!(count(cx), 0);
    assert!(cx.debug_bounds("drawer.blocks.detail.rerun").is_none());
    click(cx, "drawer.blocks.reset");
    redraw(cx);
    assert_eq!(count(cx), 97);
    assert_eq!(copy_drawer_command(cx), "newer-000");
    click(cx, "drawer.blocks.search");
    press_key(cx, "down enter");
    assert_eq!(typed(cx, &pane), before);
    click(cx, "drawer.blocks.detail.rerun");
    redraw(cx);
    assert_eq!(
        typed(cx, &pane),
        before,
        "a second, explicit confirmation is required"
    );
    cx.update(|_, app| {
        let pane = pane.read(app);
        assert_eq!(pane.pending_paste_text(), Some("inspect-095"));
        assert!(pane.pending_paste_runs());
        assert!(!pane.pending_paste_broadcasts());
    });
}

#[gpui::test]
async fn drawer_blocks_switching_sessions_forgets_query_and_same_numbered_selection(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let a = live_remote(cx, &view);
    let b = live_remote_second(cx, &view, a);
    feed_session(cx, &view, a, &drawer_transcript("first", 3));
    feed_session(cx, &view, b, &drawer_transcript("second", 3));
    show_remote_terminal(cx, &view, a);
    go(cx, crate::app::actions::ToggleBottomDrawer);
    click(cx, "drawer.tab.blocks");
    type_into(cx, "drawer.blocks.search", "first");
    click(cx, "drawer.block.2");
    assert_eq!(copy_drawer_command(cx), "first-000");
    show_remote_terminal(cx, &view, b);
    redraw(cx);
    assert_eq!(copy_drawer_command(cx), "second-002");
    click(cx, "drawer.blocks.detail.edit");
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).block_draft_for_test(app))
            .as_deref(),
        Some("second-002")
    );
}

#[gpui::test]
async fn drawer_blocks_reveals_matching_output_and_keeps_keyboard_input_in_the_search(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    let mut transcript = String::from("\x1b]133;A\x07$ \x1b]133;B\x07show logs\r\n\x1b]133;C\x07");
    for i in 0..80 {
        transcript.push_str(&format!("检查 line {i:02}\r\n"));
    }
    transcript.push_str("\x1b]133;D;1\x07");
    feed_session(cx, &view, id, transcript.as_bytes());
    go(cx, crate::app::actions::ToggleBottomDrawer);
    click(cx, "drawer.tab.blocks");
    type_into(cx, "drawer.blocks.search", "检查 LINE 69");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "drawer.blocks.detail.line.69"),
        bounds_of(cx, "drawer.blocks.detail.output"),
        "match in the retained output",
    );
    press_key(cx, "escape");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "drawer.blocks.detail.command"),
        bounds_of(cx, "drawer.blocks.detail.output"),
        "clearing search restores the command",
    );
    type_here(cx, "unfinished");
    assert!(cx.debug_bounds("drawer.blocks.reset").is_some());
    tap(cx, "shift-tab");
    tap(cx, "enter");
    redraw(cx);
    assert!(cx.debug_bounds("drawer.blocks.search").is_some());
    assert!(cx.debug_bounds("drawer.blocks.reset").is_none());
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("drawer.blocks").is_none());
}
