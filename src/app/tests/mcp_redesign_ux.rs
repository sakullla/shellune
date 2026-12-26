//! MCP tests of the redesign: the settings page's order, the fixed port, grouped clients and the approval card (ADR-3, ADR-4).
//!
//! The task that owns this surface adds its tests here.

use super::*;

use crate::app::components::Variant;
use crate::app::mcp::McpStop;

/// The window's copy chord on this platform.
fn copy_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    }
}

/// Lets the toasts in the corner fade: in the design window they sit over the far
/// end of the settings rows a test presses next.
fn expire_toasts(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();
}

/// The MCP stop that holds the keyboard.
fn mcp_focus(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<McpStop> {
    cx.update(|window, app| view.update(app, |view, cx| view.mcp_focused_stop_for_test(window, cx)))
}

/// A settings window at the size the product is designed for, on the workspace
/// category, with the MCP server running on an automatic port.
fn running_mcp_settings<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    click(cx, "settings.category.mcp-server");
    cx.update(|_window, app| view.update(app, |view, cx| view.mcp_use_auto_port(cx)));
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.enabled");
    click(cx, "settings.mcp.enabled");
    assert!(cx.update(|_window, app| view.read(app).mcp_running()));
    (view, cx)
}

#[gpui::test]
fn set_fixed_port_keeps_the_listening_port_and_custom_brings_the_port_field_into_view(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-redesign-fixed-port");
    let (view, cx) = running_mcp_settings(cx, &dir);
    let bound = cx
        .update(|_window, app| view.read(app).mcp_bound_port_for_test())
        .expect("the listener is bound");
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_saved_port_for_test()),
        0
    );
    let warning = bounds_of(cx, "settings.mcp.port_ephemeral_warning");
    let header_before = bounds_of(cx, "settings.mcp.header");
    assert!(header_before.contains(&warning.center()));

    // One press fixes the port the listener holds: clients keep their configuration.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.port_ephemeral.fix");
    click(cx, "settings.mcp.port_ephemeral.fix");
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_saved_port_for_test()),
        bound,
        "the listening port is saved as the fixed port"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_bound_port_for_test()),
        Some(bound),
        "the listener is not moved"
    );
    assert!(cx.update(|_window, app| view.read(app).mcp_running()));
    // The harness keeps the bounds of what an earlier frame drew, so the warning's
    // going is read from the header it was part of.
    let header = bounds_of(cx, "settings.mcp.header");
    assert!(
        header.size.height + px(1.0) < header_before.size.height
            && warning.bottom() > header.bottom(),
        "the warning goes once the port is fixed: {header:?} was {header_before:?}"
    );
    redraw(cx);
    let notice = bounds_of(cx, "settings.mcp.port_fixed_notice");
    assert!(
        header.contains(&notice.center()),
        "the header says which port was fixed: {notice:?} in {header:?}"
    );
    let toasts = cx.update(|_window, app| view.read(app).toast_entries());
    assert!(
        toasts.is_empty(),
        "no toast covers the settings rows: {toasts:?}"
    );

    // Back on an automatic port, "Custom…" opens Advanced, gives the port field the
    // keyboard and scrolls the page so the field is on screen. It is pressed at once:
    // nothing drawn over the page is in its way.
    cx.update(|_window, app| view.update(app, |view, cx| view.mcp_use_auto_port(cx)));
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).toast_entries())
            .is_empty(),
        "going back to an automatic port shows no toast"
    );
    scroll_wholly_into_view(cx, "settings.scroll", "settings.mcp.port_ephemeral.custom");
    assert!(!cx.update(|_window, app| view.read(app).mcp_advanced_shown_for_test(app)));
    click(cx, "settings.mcp.port_ephemeral.custom");
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).mcp_advanced_shown_for_test(app)));
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Port));
    let viewport = bounds_of(cx, "settings.scroll");
    let port = bounds_of(cx, "settings.mcp.port");
    assert!(
        port.top() >= viewport.top() - px(0.5) && port.bottom() <= viewport.bottom() + px(0.5),
        "the port field is inside the settings viewport: {port:?} in {viewport:?}"
    );
}

#[gpui::test]
fn five_sessions_of_one_client_are_one_group_that_unfolds_and_revokes(cx: &mut TestAppContext) {
    let dir = TempDir::new("mcp-redesign-client-groups");
    let (view, cx) = running_mcp_settings(cx, &dir);
    let (port, token) = cx.update(|_window, app| {
        let view = view.read(app);
        (
            view.mcp_bound_port_for_test().expect("port"),
            view.mcp_token_for_test().expect("token"),
        )
    });
    for _ in 0..4 {
        mcp_initialize_session(cx, port, &token);
    }
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();

    // A fifth session arrives between pressing and releasing Revoke all.
    // The new group must not inherit the press from the old group.
    let action = "settings.mcp.clients.group.0.revoke_all";
    scroll_fully_into_view(cx, "settings.scroll", action);
    let at = bounds_of(cx, action).center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    mcp_initialize_session(cx, port, &token);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert!(bounds_of(cx, action).contains(&at));
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_active_session_count_for_test()),
        5
    );

    // One row for the client, "×5", and none of the sessions until it is unfolded.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.clients.group.0");
    assert!(
        cx.debug_bounds("settings.mcp.clients.group.0.count")
            .is_some()
    );
    assert!(cx.debug_bounds("settings.mcp.clients.group.1").is_none());
    assert!(cx.debug_bounds("settings.mcp.clients.row.0").is_none());

    click(cx, "settings.mcp.clients.group.0.toggle");
    for idx in 0..5 {
        let row: &'static str =
            Box::leak(format!("settings.mcp.clients.row.{idx}").into_boxed_str());
        let revoke: &'static str =
            Box::leak(format!("settings.mcp.clients.revoke.{idx}").into_boxed_str());
        assert!(cx.debug_bounds(row).is_some(), "session {idx} has a row");
        assert!(
            cx.debug_bounds(revoke).is_some(),
            "session {idx} can be revoked"
        );
    }

    // One session alone, then the rest of the group at once.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.clients.revoke.0");
    click(cx, "settings.mcp.clients.revoke.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_active_session_count_for_test()),
        4
    );
    expire_toasts(cx);
    scroll_fully_into_view(
        cx,
        "settings.scroll",
        "settings.mcp.clients.group.0.revoke_all",
    );
    click(cx, "settings.mcp.clients.group.0.revoke_all");
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_active_session_count_for_test()),
        0
    );
    assert!(cx.debug_bounds("settings.mcp.clients.empty").is_some());
}

#[gpui::test]
fn changing_client_membership_retires_the_focused_revoke_all_and_preserves_single_targets(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-client-keys");
    let (view, cx) = running_mcp_settings(cx, &dir);
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().unwrap(),
            v.mcp_token_for_test().unwrap(),
        )
    });
    let connect = |cx: &mut VisualTestContext| {
        mcp_initialize_session(cx, port, &token);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
    };
    for _ in 0..5 {
        connect(cx);
    }
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.mcp_focus_stop_for_test(McpStop::TestEndpoint, window, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Clients));
    let outer = bounds_of(cx, "settings.scroll");
    assert!(outer.contains(&bounds_of(cx, "settings.mcp.clients.group.0.toggle").center()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.clients.row.4").is_some());
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Clients));
    connect(cx);
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Advanced));
    assert_eq!(
        cx.update(|_, app| view.read(app).mcp_active_session_count_for_test()),
        6
    );

    // Shift+Tab reaches the last visible action, scrolling both the client
    // list and the settings viewport before the user confirms it.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Clients));
    let list = bounds_of(cx, "settings.mcp.clients.list");
    let last = bounds_of(cx, "settings.mcp.clients.revoke.5");
    assert!(outer.contains(&last.center()) && list.contains(&last.center()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).mcp_active_session_count_for_test()),
        5
    );
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Advanced));
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(false, cx)));
}

/// Asserts the client drop-down and the segmented controls beside it share one line.
fn assert_client_row_is_one_line(
    cx: &mut VisualTestContext,
    segments: &[&'static str],
    what: &str,
) {
    let row = bounds_of(cx, "settings.mcp.client_picker.row");
    let picker = bounds_of(cx, "settings.mcp.client_picker");
    assert!(
        row.size.height <= picker.size.height + px(8.0),
        "{what}: the client row is one line: {row:?} vs {picker:?}"
    );
    for selector in segments {
        let segment = bounds_of(cx, selector);
        assert!(
            segment.top() < picker.bottom() && segment.bottom() > picker.top(),
            "{what}: {selector} sits beside the drop-down: {segment:?} vs {picker:?}"
        );
        assert!(segment.right() <= row.right() + px(0.5));
    }
}

#[gpui::test]
fn the_client_row_is_one_line_at_1120_and_the_preview_copies_what_is_selected(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-redesign-client-row");
    let (view, cx) = running_mcp_settings(cx, &dir);
    let token = cx.update(|_window, app| view.read(app).mcp_token_for_test().expect("token"));
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.client_picker.row");
    assert_client_row_is_one_line(cx, &["settings.mcp.preset.token_mode"], "English");

    // The drop-down picks a client from the keyboard, too.
    click(cx, "settings.mcp.client_picker");
    assert!(cx.debug_bounds("settings.mcp.client_picker.list").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.client_picker.list").is_none());
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ClientPicker));
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_client_preset_for_test()),
        shellune_mcp::McpClientPreset::Cursor,
        "Down opens the list on the client in force, Down moves, Enter picks"
    );

    // The generic configuration adds its transport on the same line, in both languages.
    pick_mcp_client(cx, 8);
    assert_client_row_is_one_line(
        cx,
        &[
            "settings.mcp.preset.generic.transport",
            "settings.mcp.preset.token_mode",
        ],
        "English, generic",
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::Chinese);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert_client_row_is_one_line(
        cx,
        &[
            "settings.mcp.preset.generic.transport",
            "settings.mcp.preset.token_mode",
        ],
        "Chinese, generic",
    );
    pick_mcp_client(cx, 0);

    // A drag in the preview selects what is seen, masked token and all, and the
    // copy chord copies exactly that.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.preset.preview");
    let preview = cx
        .update(|_window, app| {
            view.read(app)
                .mcp_preset_preview_for_test(shellune_mcp::McpClientPreset::ClaudeCode)
        })
        .expect("a running server has a preview");
    let text = bounds_of(cx, "settings.mcp.preset.preview.text");
    assert_inside_bounds(
        text,
        bounds_of(cx, "settings.mcp.preset.preview"),
        "the entire config, including its closing braces",
    );
    let from = point(text.left() + px(1.0), text.top() + px(4.0));
    let to = point(text.right() - px(8.0), text.top() + px(40.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the preview");
    assert!(
        preview.contains(&selected) && !selected.is_empty(),
        "the selection is text of the preview: {selected:?}"
    );
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(selected),
        "the copy chord copies the selected part of the preview"
    );

    // With the token inline, "Copy config" and the preview's own copy button copy the
    // real token, which the preview masks.
    expire_toasts(cx);
    scroll_fully_into_view(
        cx,
        "settings.scroll",
        "settings.mcp.preset.token_mode.inline",
    );
    click(cx, "settings.mcp.preset.token_mode.inline");
    let preview = cx
        .update(|_window, app| {
            view.read(app)
                .mcp_preset_preview_for_test(shellune_mcp::McpClientPreset::ClaudeCode)
        })
        .expect("a running server has a preview");
    assert!(!preview.contains(&token), "the preview masks the token");
    for button in [
        "settings.mcp.preset.copy",
        "settings.mcp.preset.preview.copy",
    ] {
        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
        expire_toasts(cx);
        scroll_fully_into_view(cx, "settings.scroll", button);
        click(cx, button);
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("a configuration was copied");
        assert!(copied.contains(&token), "{button} copies the real token");
    }
}

#[gpui::test]
fn the_approval_card_is_neutral_hides_the_reason_and_rejects_from_its_menu(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let session = live_remote(cx, &view);
    let exec = |command: &str| shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
        session_id: session.to_string(),
        session_label: "web".to_owned(),
        command: command.to_owned(),
    };
    let (first, mut first_call) = mcp_injected_approval(exec("sudo rm -rf /tmp/old"), 120);
    let (second, mut second_call) = mcp_injected_approval(exec("echo second"), 120);
    let (third, mut third_call) = mcp_injected_approval(exec("echo third"), 120);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.mcp_push_approval_for_test(first, cx);
            view.mcp_push_approval_for_test(second, cx);
            view.mcp_push_approval_for_test(third, cx);
        });
    });
    cx.run_until_parked();

    // A calm card: its own surface, the risk in a bar, Approve always primary.
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_approval_style_for_test()),
        Some((palette::RAISED, Variant::Primary)),
        "no tint floods the card and a risky Approve is still the primary button"
    );
    let banner = bounds_of(cx, "mcp.approval.banner");
    let bar = bounds_of(cx, "mcp.approval.bar");
    assert!(bar.left() >= banner.left() && bar.size.width <= px(4.0));
    assert!(cx.debug_bounds("mcp.approval.high_risk").is_some());
    assert!(
        cx.debug_bounds("mcp.approval.deny_reason").is_none(),
        "the reason field waits to be asked for"
    );

    // The keyboard: F6 lands on Reject; Tab reaches the menu, then Approve.
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDeny));
    cx.simulate_keystrokes("tab");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDenyMenu));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).mcp_deny_menu_open_for_test()));
    assert!(cx.debug_bounds("mcp.approval.deny_menu.option.0").is_some());
    assert!(
        cx.debug_bounds("mcp.approval.deny_menu.option.1").is_some(),
        "with three waiting, the menu offers Reject all"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).mcp_deny_menu_open_for_test()));
    assert_eq!(
        mcp_focus(&view, cx),
        Some(McpStop::ApprovalDenyMenu),
        "Escape closes the menu and leaves the keyboard on its \u{25be}"
    );

    // "Reject with a reason…" shows the field and gives it the keyboard; Reject sends it.
    cx.simulate_keystrokes("enter enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp.approval.deny_reason").is_some());
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDenyReason));
    cx.simulate_input("use a dry run");
    cx.run_until_parked();
    click(cx, "mcp.approval.deny");
    match mcp_injected_decision(&mut first_call) {
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { reason })) => {
            assert_eq!(reason.as_deref(), Some("use a dry run"));
        }
        other => panic!("the first request was not rejected with the reason: {other:?}"),
    }
    assert!(
        !cx.update(|_window, app| view.read(app).mcp_deny_reason_shown_for_test()),
        "the next request starts with the reason hidden again"
    );

    // Reject all from the pointer answers the rest.
    click(cx, "mcp.approval.deny_menu");
    click(cx, "mcp.approval.deny_menu.option.1");
    for call in [&mut second_call, &mut third_call] {
        assert!(matches!(
            mcp_injected_decision(call),
            Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
        ));
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        0
    );

    // Minimizing a review returns focus to the terminal without accidentally approving on Enter,
    // and F6 restores keyboard focus onto the approval card's Reject control (R3).
    let (fourth, mut fourth_call) = mcp_injected_approval(exec("pwd"), 120);
    cx.update(|window, app| {
        let handle = view
            .read(app)
            .pane_for_test(session)
            .unwrap()
            .read(app)
            .focus_handle()
            .clone();
        window.focus(&handle);
        view.update(app, |v, cx| v.mcp_push_approval_for_test(fourth, cx));
    });
    cx.run_until_parked();
    click(cx, "mcp.approval.toggle");
    assert!(cx.update(|_, app| view.read(app).mcp_review_minimized_for_test()));
    assert!(cx.debug_bounds("mcp.approval.countdown").is_some());
    assert!(cx.update(|window, app| {
        view.read(app)
            .pane_for_test(session)
            .unwrap()
            .read(app)
            .focus_handle()
            .is_focused(window)
    }));
    cx.simulate_keystrokes("x enter");
    assert!(mcp_injected_decision(&mut fourth_call).is_none());
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDeny));
    assert!(mcp_injected_decision(&mut fourth_call).is_none());
    click(cx, "mcp.approval.deny");
    assert!(matches!(
        mcp_injected_decision(&mut fourth_call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
}

#[gpui::test]
fn while_off_the_page_is_the_status_card_with_folded_advanced_and_activity(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-redesign-off-state");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    click(cx, "settings.category.mcp-server");
    assert!(!cx.update(|_window, app| view.read(app).mcp_enabled()));

    // Off: the status card and its note, then Advanced and Recent activity, folded.
    assert!(cx.debug_bounds("settings.mcp.header").is_some());
    assert!(cx.debug_bounds("settings.mcp.advanced").is_some());
    assert!(cx.debug_bounds("settings.mcp.audit.toggle").is_some());
    for gone in [
        "settings.mcp.client_picker.row",
        "settings.mcp.preset.token_mode",
        "settings.mcp.preset.copy",
        "settings.mcp.test_endpoint",
        "settings.mcp.tools.toggle",
        "settings.mcp.port",
        "settings.mcp.audit.empty",
    ] {
        assert!(
            cx.debug_bounds(gone).is_none(),
            "{gone} is not drawn while MCP is off"
        );
    }
    assert!(!cx.update(|_window, app| view.read(app).mcp_advanced_shown_for_test(app)));
    let off_stops = cx.update(|_window, app| view.read(app).mcp_settings_stops_for_test(app));
    assert_eq!(
        off_stops,
        vec![McpStop::Enabled, McpStop::Advanced, McpStop::Audit],
        "the keyboard walks only what is drawn"
    );
    let off_card = bounds_of(cx, "settings.mcp.header");

    // Nothing that can be set while off goes out of reach: Advanced unfolds to the
    // port, timeout and token, and Recent activity to its log.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.advanced");
    click(cx, "settings.mcp.advanced");
    assert!(cx.update(|_window, app| view.read(app).mcp_advanced_shown_for_test(app)));
    assert!(cx.debug_bounds("settings.mcp.port").is_some());
    assert!(cx.debug_bounds("settings.mcp.timeout").is_some());
    assert!(cx.debug_bounds("settings.mcp.token.rotate").is_some());
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.audit.toggle");
    click(cx, "settings.mcp.audit.toggle");
    assert!(cx.debug_bounds("settings.mcp.audit.empty").is_some());
    click(cx, "settings.mcp.advanced");
    click(cx, "settings.mcp.audit.toggle");

    // On: the connect-a-client part and Tools come back.
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.enabled");
    click(cx, "settings.mcp.enabled");
    assert!(cx.update(|_window, app| view.read(app).mcp_enabled()));
    assert!(cx.debug_bounds("settings.mcp.client_picker.row").is_some());
    assert!(cx.debug_bounds("settings.mcp.tools.toggle").is_some());
    let on_stops = cx.update(|_window, app| view.read(app).mcp_settings_stops_for_test(app));
    assert!(on_stops.contains(&McpStop::ClientPicker) && on_stops.contains(&McpStop::Tools));
    let picker_on = bounds_of(cx, "settings.mcp.client_picker.row");
    let advanced_on = bounds_of(cx, "settings.mcp.advanced");
    assert!(picker_on.top() < advanced_on.top());

    // Off again: they go. The harness keeps an earlier frame's bounds, so their
    // going is read from where Advanced sits and from the Tab order.
    expire_toasts(cx);
    scroll_fully_into_view(cx, "settings.scroll", "settings.mcp.enabled");
    click(cx, "settings.mcp.enabled");
    assert!(!cx.update(|_window, app| view.read(app).mcp_enabled()));
    let stops = cx.update(|_window, app| view.read(app).mcp_settings_stops_for_test(app));
    assert_eq!(stops, off_stops);
    let header = bounds_of(cx, "settings.mcp.header");
    let advanced = bounds_of(cx, "settings.mcp.advanced");
    assert!(
        advanced.top() - header.bottom() < advanced_on.top() - picker_on.top(),
        "Advanced follows the status card once the client part is gone: \
         {advanced:?} after {header:?} (on: {advanced_on:?} after picker {picker_on:?}); off card {off_card:?}"
    );
}

#[gpui::test]
fn a_cancelled_clients_reason_is_not_sent_to_the_next_client(cx: &mut TestAppContext) {
    use shellune_mcp::ApprovalGate as _;
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let (gate, mut receiver) = shellune_mcp::approval_channel();
    let request = |client: &str| {
        gate.request_approval(shellune_mcp::ApprovalRequest {
            request_id: uuid::Uuid::new_v4(),
            caller: shellune_mcp::McpCallerInfo {
                client_name: client.to_owned(),
                client_version: None,
                session_id: client.to_owned(),
            },
            operation: shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
                session_id: session.to_string(),
                session_label: "web".to_owned(),
                command: "pwd".to_owned(),
            },
            timeout_secs: 120,
        })
    };
    let mut first = request("first");
    let mut second = request("second");
    let mut poll = std::task::Context::from_waker(std::task::Waker::noop());
    for call in [&mut first, &mut second] {
        assert!(call.as_mut().poll(&mut poll).is_pending());
        let pending = receiver.try_recv().unwrap();
        cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx)));
    }
    cx.run_until_parked();
    click(cx, "mcp.approval.deny_menu");
    click(cx, "mcp.approval.deny_menu.option.0");
    cx.simulate_input("private first client reason");
    drop(first);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert!(!cx.update(|_, app| view.read(app).mcp_deny_reason_shown_for_test()));
    click(cx, "mcp.approval.deny");
    let std::task::Poll::Ready(Ok(shellune_mcp::ApprovalDecision::Denied { reason })) =
        second.as_mut().poll(&mut poll)
    else {
        panic!("second request did not receive its own rejection")
    };
    assert!(!reason.unwrap_or_default().contains("private"));
}

/// Minimal real loopback Streamable HTTP external MCP server for R7 integration tests.
struct LoopbackExternalMcpServer {
    url: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    calls: Arc<std::sync::Mutex<Vec<String>>>,
}

impl LoopbackExternalMcpServer {
    fn start(expected_auth: String) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls_bg = Arc::clone(&calls);
        std::thread::spawn(move || {
            use std::io::Write as _;
            while !stop_bg.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let Some((head, body)) = read_loopback_mcp_request(&mut stream) else {
                            continue;
                        };
                        let auth_ok = expected_auth.is_empty()
                            || head.lines().any(|line| {
                                line.to_ascii_lowercase().starts_with("authorization:")
                                    && line.contains(&expected_auth)
                            });
                        if !auth_ok {
                            let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorized";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                            continue;
                        }
                        let val: serde_json::Value =
                            serde_json::from_str(body.trim()).unwrap_or_default();
                        let method = val.get("method").and_then(|m| m.as_str()).unwrap_or("");
                        let id = val.get("id").cloned().unwrap_or(serde_json::Value::Null);
                        let reply_json = match method {
                            "initialize" => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "ext-http-test", "version": "1.0.0" }
                                }
                            }),
                            "notifications/initialized" => {
                                let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                let _ = stream.write_all(resp.as_bytes());
                                let _ = stream.flush();
                                continue;
                            }
                            "tools/list" => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [{
                                        "name": "query_incidents",
                                        "description": "Query open production incidents",
                                        "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } }
                                    }]
                                }
                            }),
                            "tools/call" => {
                                let name = val["params"]["name"].as_str().unwrap_or("").to_owned();
                                calls_bg.lock().unwrap().push(name);
                                serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": "INC-42 open" }],
                                        "isError": false
                                    }
                                })
                            }
                            _ => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "method not found" }
                            }),
                        };
                        let payload = reply_json.to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: ext-sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://{addr}/mcp"),
            stop,
            calls,
        }
    }
}

impl Drop for LoopbackExternalMcpServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// A Vault write and a real loopback handshake complete independently of
/// GPUI's test clock. Pump both until discovery settles or the common deadline
/// expires, and report which phase stopped without printing credentials.
#[track_caller]
fn wait_for_external_mcp(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    id: shellune_core::ExternalMcpServerId,
    expect_error: bool,
) {
    use crate::app::mcp_client::ExternalMcpServerStatus as Status;
    let mut status = None;
    wait_for(|| {
        cx.run_until_parked();
        status = cx.update(|_, app| view.read(app).ext_mcp_status_for_test(id));
        matches!(
            status,
            Some(Status::Connected { .. } | Status::Error { .. })
        )
    });
    let phase = match status {
        None => "waiting for the Vault write",
        Some(Status::Disabled) => "disabled",
        Some(Status::Disconnected) => "disconnected",
        Some(Status::VaultLocked) => "Vault locked",
        Some(Status::Connecting) => "connecting",
        Some(Status::Connected { .. }) => "connected",
        Some(Status::Error { .. }) => "error",
    };
    if expect_error {
        assert!(
            matches!(status, Some(Status::Error { .. })),
            "expected an isolated error, got {phase}"
        );
    } else {
        assert!(
            matches!(status, Some(Status::Connected { .. })),
            "expected successful tool discovery, got {phase}"
        );
    }
}

#[gpui::test]
fn t7_monitor_read_only_mcp_tools_and_external_mcp_client_settings_and_isolation(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-monitor-and-ext-mcp");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = running_mcp_settings(cx, &dir);
    let session = live_remote(cx, &view);

    // Seed monitor state with metrics, a process containing a secret token, and listening ports.
    let proc_secret = "sk-proj-AbCdEf0123456789XyZaBcDeF";
    cx.update(|_, app| {
        view.update(app, |v, _cx| {
            let st = v.monitor_state_mut_for_test(session);
            st.apply_resource_snapshot(shellune_core::monitor::ResourceSnapshot {
                captured_at_ms: 1_700_000_000_000,
                host: shellune_core::monitor::HostSystemInfo {
                    hostname: Some("prod-web-01".to_owned()),
                    os_name: Some("Ubuntu 24.04".to_owned()),
                    kernel: Some("Linux 6.8".to_owned()),
                    arch: Some("x86_64".to_owned()),
                    uptime_secs: Some(86_400),
                    load_avg: Some([0.42, 0.35, 0.28]),
                    cpu_cores: Some(4),
                },
                cpu_percent: Some(27.5),
                cpu_breakdown: None,
                memory: Some(shellune_core::monitor::MemoryUsage {
                    total_bytes: 8_000_000_000,
                    used_bytes: 3_200_000_000,
                    available_bytes: 4_800_000_000,
                    cached_bytes: None,
                    usage_percent: 40.0,
                }),
                swap: None,
                disks: Vec::new(),
                net: Vec::new(),
            });
            st.apply_processes(vec![shellune_core::monitor::ProcessEntry {
                pid: 901,
                ppid: Some(1),
                user: "root".to_owned(),
                state: "S".to_owned(),
                cpu_percent: Some(14.2),
                mem_percent: Some(5.1),
                rss_kib: Some(65_536),
                elapsed: Some("00:30:00".to_owned()),
                command: "api".to_owned(),
                command_line: format!("api --token={proc_secret}"),
            }]);
            st.apply_ports(shellune_core::monitor::MonitorModuleStatus::available(
                vec![shellune_core::monitor::NetworkPortEntry {
                    protocol: shellune_core::monitor::SocketProtocol::Tcp,
                    local_address: "0.0.0.0".to_owned(),
                    local_port: 443,
                    peer_address: None,
                    peer_port: None,
                    state: "LISTEN".to_owned(),
                    pid: Some(901),
                    process_name: Some("nginx".to_owned()),
                }],
            ));
            st.apply_services(shellune_core::monitor::MonitorModuleStatus::unavailable(
                "systemctl not found",
            ));
            st.apply_containers(shellune_core::monitor::ContainerOverview {
                engine: shellune_core::monitor::ContainerEngine::Docker,
                privilege: shellune_core::monitor::ContainerPrivilege::CurrentUser,
                containers: vec![shellune_core::monitor::ContainerInfo {
                    id: "c1234567890ab".to_owned(),
                    name: "web-nginx".to_owned(),
                    image: "nginx:alpine".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 2 hours".to_owned(),
                    ports: "0.0.0.0:443->443/tcp".to_owned(),
                    created: "2 hours ago".to_owned(),
                }],
                images: Vec::new(),
                networks: Vec::new(),
                volumes: Vec::new(),
            });
        });
    });
    cx.run_until_parked();

    // 1. Call all 3 read-only monitor tools via live loopback Shellune MCP Server (`GpuiMcpBackend`)!
    let (port, token) = cx.update(|_, app| {
        let v = view.read(app);
        (
            v.mcp_bound_port_for_test().expect("port"),
            v.mcp_token_for_test().expect("token"),
        )
    });
    let mcp_sid = mcp_initialize_session(cx, port, &token);

    let rx_metrics = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(mcp_sid.clone()),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "read_monitor_metrics", "arguments": { "session_id": session.to_string() } }
        })
        .to_string(),
    );
    let metrics_reply = pump_until_mcp_reply(cx, &rx_metrics).expect("metrics reply");
    assert!(
        metrics_reply.body.contains("prod-web-01"),
        "{}",
        metrics_reply.body
    );
    assert!(
        metrics_reply.body.contains("27.5"),
        "{}",
        metrics_reply.body
    );

    let rx_procs = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(mcp_sid.clone()),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "list_monitor_processes", "arguments": { "session_id": session.to_string() } }
        })
        .to_string(),
    );
    let procs_reply = pump_until_mcp_reply(cx, &rx_procs).expect("procs reply");
    assert!(procs_reply.body.contains("901"), "{}", procs_reply.body);
    assert!(
        !procs_reply.body.contains(proc_secret),
        "process secret must be redacted in list_monitor_processes: {}",
        procs_reply.body
    );

    let rx_runtime = spawn_mcp_post(
        port,
        Some(token.clone()),
        None,
        Some(mcp_sid),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": { "name": "list_monitor_runtime", "arguments": { "session_id": session.to_string() } }
        })
        .to_string(),
    );
    let runtime_reply = pump_until_mcp_reply(cx, &rx_runtime).expect("runtime reply");
    assert!(
        runtime_reply.body.contains("web-nginx"),
        "{}",
        runtime_reply.body
    );
    assert!(runtime_reply.body.contains("443"), "{}", runtime_reply.body);
    assert!(
        runtime_reply.body.contains("systemctl not found"),
        "{}",
        runtime_reply.body
    );

    // 2. Switch to the External MCP Servers settings tab and connect a real loopback
    //    Streamable HTTP server with Vault v5 auth secret!
    click(cx, "nav.settings");
    click(cx, "settings.category.external-mcp");
    redraw(cx);
    assert!(cx.debug_bounds("settings.ext_mcp.add").is_some());
    assert!(cx.debug_bounds("settings.ext_mcp.empty").is_some());

    let auth_token = "Bearer ext-vault-secret-99887766";
    let ext_server = LoopbackExternalMcpServer::start(auth_token.to_owned());

    let mut http_cfg = shellune_storage::ExternalMcpServerConfig::new(
        "Ops HTTP",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: ext_server.url.clone(),
            allow_insecure_http: false,
            header_keys: vec!["Authorization".to_owned()],
        },
    );
    http_cfg.enabled = true;
    let mut secret_rec = shellune_storage::VaultMcpClientSecretRecord::default();
    secret_rec.set_header(
        "Authorization",
        shellune_core::SecretString::new(auth_token),
    );

    let http_id = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_upsert_server_for_test(http_cfg, Some(secret_rec), cx)
                .expect("upsert http external server")
        })
    });

    // Wait for Vault save + loopback HTTP handshake + tools/list discovery.
    wait_for_external_mcp(&view, cx, http_id, false);

    // Verify mcp_clients.json on disk contains key name ONLY and ZERO plaintext secret!
    let clients_json =
        std::fs::read_to_string(dir.path().join(shellune_storage::MCP_CLIENTS_FILE_NAME))
            .expect("read mcp_clients.json");
    assert!(clients_json.contains("Authorization"));
    assert!(
        !clients_json.contains("ext-vault-secret-99887766"),
        "secret value must NEVER appear in mcp_clients.json"
    );

    // Verify Assistant mode exposes `mcp__ops_http__query_incidents` and Pure Chat exposes ZERO tools!
    let tool_names = cx.update(|_, app| view.read(app).ext_mcp_active_tool_names_for_test());
    assert_eq!(tool_names, vec!["mcp__ops_http__query_incidents"]);
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(v.ai_tool_specs_for_mode(false).is_empty());
        assert!(
            v.ai_tool_specs_for_mode(true)
                .iter()
                .any(|t| t.name == "mcp__ops_http__query_incidents")
        );
    });

    // Disabling the server removes its tools from Assistant mode immediately!
    click(cx, "settings.ext_mcp.server.0.enabled");
    redraw(cx);
    assert!(
        cx.update(|_, app| view
            .read(app)
            .ext_mcp_active_tool_names_for_test()
            .is_empty()),
        "disabling external MCP server must hide its tools from Assistant mode"
    );

    // 3. Bad stdio command isolates failure cleanly to Error state with Reconnect button.
    let mut bad_stdio = shellune_storage::ExternalMcpServerConfig::new(
        "Broken Stdio",
        shellune_storage::ExternalMcpTransport::Stdio {
            command: "__shellune_nonexistent_mcp_binary_xyz__".to_owned(),
            args: Vec::new(),
            cwd: None,
            env_keys: Vec::new(),
        },
    );
    bad_stdio.enabled = true;
    let bad_id = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_upsert_server_for_test(bad_stdio, None, cx)
                .expect("upsert bad stdio")
        })
    });
    wait_for_external_mcp(&view, cx, bad_id, true);
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.1.reconnect")
            .is_some(),
        "errored external MCP server must offer Reconnect action"
    );
    assert!(
        cx.update(|_, app| view.read(app).mcp_running()),
        "broken external MCP client must NOT affect Shellune's own MCP server or app"
    );
    assert!(ext_server.calls.lock().unwrap().is_empty());
}

#[gpui::test]
fn t7_enabled_external_mcp_server_auto_reconnects_on_startup_and_vault_locked_shows_warning(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-ext-mcp-startup-autoreconnect");
    let ext_server = LoopbackExternalMcpServer::start(String::new());

    // Pre-persist 3 servers on disk before opening a new window (simulating app restart):
    // 1) Enabled HTTP server without Vault secrets -> must auto-connect on startup!
    // 2) Enabled HTTP server requiring Vault secrets while Vault is locked -> must show
    //    VaultLocked warning status & callout (NOT generic Error) and NOT pop unlock dialog!
    // 3) Disabled HTTP server -> must remain Disabled!
    let mut auto_cfg = shellune_storage::ExternalMcpServerConfig::new(
        "Auto HTTP",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: ext_server.url.clone(),
            allow_insecure_http: false,
            header_keys: Vec::new(),
        },
    );
    auto_cfg.enabled = true;
    let auto_id = auto_cfg.id;

    let mut vault_cfg = shellune_storage::ExternalMcpServerConfig::new(
        "Vault HTTP",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: ext_server.url.clone(),
            allow_insecure_http: false,
            header_keys: vec!["Authorization".to_owned()],
        },
    );
    vault_cfg.enabled = true;
    let vault_id = vault_cfg.id;

    let mut disabled_cfg = shellune_storage::ExternalMcpServerConfig::new(
        "Disabled HTTP",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: ext_server.url.clone(),
            allow_insecure_http: false,
            header_keys: Vec::new(),
        },
    );
    disabled_cfg.enabled = false;
    let disabled_id = disabled_cfg.id;

    let client_store = shellune_storage::ExternalMcpClientStore::at(dir.path());
    let mut book = shellune_storage::ExternalMcpClientBook::new();
    book.upsert(auto_cfg).expect("upsert auto_cfg");
    book.upsert(vault_cfg).expect("upsert vault_cfg");
    book.upsert(disabled_cfg).expect("upsert disabled_cfg");
    client_store.save(&book).expect("persist mcp_clients.json");

    // Seed a real passphrase-locked Shellune Vault (`vault.json` + `vault-local-master.json`)
    // so the fresh window starts locked!
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let vault_store = shellune_storage::VaultStore::at(dir.path());
    let mut vault_content = shellune_storage::VaultContent::default();
    let mut sec = shellune_storage::VaultMcpClientSecretRecord::default();
    sec.set_header(
        "Authorization",
        shellune_core::SecretString::new("Bearer locked-secret"),
    );
    vault_content.set_mcp_client_secret(vault_id, sec);
    let kdf = shellune_storage::KdfParams::new(64, 1, 1).expect("valid kdf");
    vault_store
        .save(
            &vault_content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            kdf,
            secrets.as_ref(),
        )
        .expect("seal vault");
    vault_store
        .local_master()
        .enable(
            &shellune_core::SecretString::new("correct-horse-battery-staple"),
            kdf,
            secrets.as_ref(),
        )
        .expect("enable local master passphrase");

    // Open a fresh online window (which executes `start_work` -> `ext_mcp_connect_enabled_servers`).
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // Wait for `Auto HTTP` to connect automatically without any manual user click!
    wait_for_external_mcp(&view, cx, auto_id, false);
    assert_eq!(
        cx.update(|_, app| view.read(app).ext_mcp_active_tool_names_for_test()),
        vec!["mcp__auto_http__query_incidents"]
    );
    assert!(
        cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(vault_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::VaultLocked)
            )
        }),
        "Vault-backed enabled external MCP server must enter VaultLocked when Vault is locked"
    );
    assert!(
        cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(disabled_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::Disabled)
            )
        }),
        "disabled external MCP server must remain Disabled on startup"
    );

    // Navigate to External MCP Servers settings tab and verify VaultLocked renders a
    // dedicated warning callout (not generic Error)!
    click(cx, "settings.category.external-mcp");
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.vault_locked")
            .is_some(),
        "VaultLocked external MCP server must display dedicated vault-locked warning callout"
    );
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.error").is_none(),
        "VaultLocked external MCP server must NOT render generic Error callout"
    );
}

#[gpui::test]
fn an_approval_before_window_registration_can_be_shown_and_rejected(cx: &mut TestAppContext) {
    let dir = TempDir::new("mcp-unregistered-approval");
    let view = cx.new(|cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            dir.store(),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let (pending, mut call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::CreateNote {
            title: "Release".into(),
            scope: "global".into(),
            tags: Vec::new(),
            body: "Review the rollout".into(),
        },
        120,
    );
    let id = pending.request_id();
    view.update(cx, |view, cx| {
        assert!(view.window_id_for_test().is_none());
        view.mcp_push_approval_for_test(pending, cx);
        assert_eq!(view.mcp_front_approval_id_for_test(), Some(id));
    });
    cx.run_until_parked();
    assert!(mcp_injected_decision(&mut call).is_none());
    view.update(cx, |view, cx| view.mcp_deny_request(id, cx));
    assert!(matches!(
        mcp_injected_decision(&mut call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
}

#[gpui::test]
fn long_approval_review_keeps_decisions_visible_and_restarts_each_request_at_the_top(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let note = |title: &str| shellune_mcp::ApprovalOperation::CreateNote {
        title: title.into(),
        scope: "global".into(),
        tags: Vec::new(),
        body: "Review this line before deciding.\n".repeat(70),
    };
    let (first, mut first_call) = mcp_injected_approval(note("First note"), 120);
    let (second, mut second_call) = mcp_injected_approval(note("Next note"), 120);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.mcp_push_approval_for_test(first, cx);
            view.mcp_push_approval_for_test(second, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDeny));
    cx.simulate_keystrokes("shift-tab shift-tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalExpand));
    let body = bounds_of(cx, "mcp.approval.body");
    assert!(body.contains(&bounds_of(cx, "mcp.approval.expand").center()));
    cx.simulate_keystrokes("enter tab tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDeny));
    let content = bounds_of(cx, "mcp.approval.content");
    let footer = bounds_of(cx, "mcp.approval.footer");
    assert!(content.size.height > body.size.height * 2.);
    assert!(body.bottom() <= footer.top());
    assert_fits_inside(footer, design_window(), "approval decisions");
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    assert!(bounds_of(cx, "mcp.approval.content").top() < content.top());
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    let visible = bounds_of(cx, "mcp.approval.body");
    let end = bounds_of(cx, "mcp.approval.content").bottom();
    assert!(end <= visible.bottom() + px(1.) && end > visible.top());
    assert_eq!(bounds_of(cx, "mcp.approval.footer"), footer);

    click(cx, "mcp.approval.next");
    let top = bounds_of(cx, "mcp.approval.full_target");
    assert!(bounds_of(cx, "mcp.approval.body").contains(&top.center()));
    assert!(cx.debug_bounds("mcp.approval.content.folded").is_some());
    click(cx, "mcp.approval.deny_menu");
    click(cx, "mcp.approval.deny_menu.option.0");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDenyReason));
    let reason = bounds_of(cx, "mcp.approval.deny_reason");
    let visible = bounds_of(cx, "mcp.approval.body");
    assert!(reason.top() >= visible.top() && reason.bottom() <= visible.bottom() + px(1.));
    assert!(mcp_injected_decision(&mut first_call).is_none());
    assert!(mcp_injected_decision(&mut second_call).is_none());
}

#[gpui::test]
fn keyboard_reset_restores_the_original_payload_without_deciding(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    let original = "Review the rollout";
    let (pending, mut call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::CreateNote {
            title: "Release".into(),
            scope: "global".into(),
            tags: Vec::new(),
            body: original.into(),
        },
        120,
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.mcp_push_approval_for_test(pending, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("f6 shift-tab shift-tab shift-tab enter");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalEditInput));
    cx.simulate_input(" updated");
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp.approval.edited").is_some());
    cx.simulate_keystrokes("shift-tab shift-tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalReset));
    let reset = bounds_of(cx, "mcp.approval.edit_reset");
    assert!(bounds_of(cx, "mcp.approval.body").contains(&reset.center()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalEdit));
    assert!(cx.debug_bounds("mcp.approval.edited").is_none());
    assert!(cx.debug_bounds("mcp.approval.edit_reset").is_none());
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalCopy));
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(original)
    );
    assert!(mcp_injected_decision(&mut call).is_none());
}

fn external_mcp_settings<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::Settings);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    click(cx, "settings.category.external-mcp");
    (view, cx)
}

fn press_setting(cx: &mut VisualTestContext, selector: &'static str) {
    scroll_wholly_into_view(cx, "settings.scroll", selector);
    click(cx, selector);
    redraw(cx);
}

#[gpui::test]
fn external_mcp_long_list_edit_focus_draft_and_return_position(cx: &mut TestAppContext) {
    let dir = TempDir::new("external-mcp-long-editor");
    let (view, cx) = external_mcp_settings(cx, &dir);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            for i in 0..10 {
                let server = shellune_storage::ExternalMcpServerConfig::new(
                    format!("Service {i}"),
                    shellune_storage::ExternalMcpTransport::Stdio {
                        command: "not-executed".into(),
                        args: vec!["O'Reilly".into(), "/a b".into()],
                        cwd: None,
                        env_keys: vec![],
                    },
                );
                view.ext_mcp_upsert_server_for_test(server, None, cx)
                    .unwrap();
            }
            view.set_capture_locale(Locale::Chinese, cx);
        })
    });
    cx.run_until_parked();
    let header = bounds_of(cx, "settings.ext_mcp.header");
    assert!(
        header.size.height < px(92.),
        "header words should not stack vertically: {header:?}"
    );
    press_setting(cx, "settings.ext_mcp.server.9.edit");
    let scroller = bounds_of(cx, "settings.scroll");
    assert!(scroller.contains(&bounds_of(cx, "settings.ext_mcp.editor.name").center()));
    assert!(cx.debug_bounds("settings.ext_mcp.add").is_none());
    assert!(cx.debug_bounds("settings.ext_mcp.server.9.edit").is_none());
    cx.update(|window, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        let name = editor.name.read(app);
        assert!(editor.id.is_some());
        assert_eq!(name.text(), "Service 9");
        assert!(name.focus_handle().is_focused(window));
        assert_eq!(
            crate::app::mcp_client::parse_stdio_args(editor.args.read(app).text()),
            ["O'Reilly", "/a b"]
        );
    });
    for selector in [
        "settings.ext_mcp.editor.header",
        "settings.ext_mcp.editor.secrets_header",
    ] {
        let header = bounds_of(cx, selector);
        assert!(
            header.size.height < px(84.),
            "unexpected vertical header {selector}: {header:?}"
        );
    }
    let card = bounds_of(cx, "settings.card.ext-mcp-clients");
    for selector in [
        "settings.ext_mcp.editor.name",
        "settings.ext_mcp.editor.timeout",
        "settings.ext_mcp.editor.transport.http",
        "settings.ext_mcp.editor.args",
        "settings.ext_mcp.editor.add_secret",
        "settings.ext_mcp.editor.grant.always",
        "settings.ext_mcp.editor.save",
    ] {
        let field = bounds_of(cx, selector);
        assert!(
            field.left() >= card.left() && field.right() <= card.right() + px(0.5),
            "{selector} outside {card:?}: {field:?}"
        );
    }
    cx.simulate_input(" draft");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.update(|window, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(
            editor
                .timeout_secs
                .read(app)
                .focus_handle()
                .is_focused(window)
        );
        assert_eq!(editor.name.read(app).text(), "Service 9 draft");
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(scroller.contains(&bounds_of(cx, "settings.ext_mcp.editor.keep").center()));
    cx.simulate_keystrokes("enter");
    release_key(cx, "enter");
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.debug_bounds("settings.ext_mcp.editor.discard").is_none());
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(!editor.confirm_discard);
        assert_eq!(editor.name.read(app).text(), "Service 9 draft");
    });
    press_setting(cx, "settings.ext_mcp.editor.cancel");
    press_setting(cx, "settings.ext_mcp.editor.discard");
    assert!(cx.debug_bounds("settings.ext_mcp.editor").is_none());
    assert!(cx.update(|_, app| view.read(app).ext_mcp_editor_for_test().is_none()));
    assert!(scroller.contains(&bounds_of(cx, "settings.ext_mcp.server.9.edit").center()));
}

#[gpui::test]
fn external_mcp_tests_expire_on_edit_or_reopen_and_transports_keep_separate_secrets(
    cx: &mut TestAppContext,
) {
    use crate::app::mcp_client::ExternalMcpTestStatus as TestStatus;
    let dir = TempDir::new("external-mcp-draft-safety");
    let (view, cx) = external_mcp_settings(cx, &dir);
    click(cx, "settings.ext_mcp.add");
    let old = cx.update(|_, app| view.update(app, |v, _| v.ext_mcp_begin_test().unwrap()));
    press_setting(cx, "settings.ext_mcp.editor.cancel");
    click(cx, "settings.ext_mcp.add");
    let current = cx.update(|_, app| {
        view.update(app, |v, cx| {
            let current = v.ext_mcp_begin_test().unwrap();
            assert_ne!(current, old);
            v.ext_mcp_finish_test(old, TestStatus::Succeeded { tool_count: 9 }, cx);
            assert_eq!(
                v.ext_mcp_editor_for_test().unwrap().test_status,
                Some(TestStatus::Running {
                    generation: current
                })
            );
            current
        })
    });
    cx.simulate_input("Documentation");
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_finish_test(current, TestStatus::Succeeded { tool_count: 9 }, cx);
            assert!(v.ext_mcp_editor_for_test().unwrap().test_status.is_none());
        })
    });
    press_setting(cx, "settings.ext_mcp.editor.transport.http");
    cx.simulate_input("http://docs.example.invalid/mcp");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.allow_insecure_http");
    press_setting(cx, "settings.ext_mcp.editor.add_secret");
    cx.simulate_input("Authorization");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_input("sample-sensitive-value");
    cx.run_until_parked();
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert_eq!(
            editor.confirmed_http_url.as_deref(),
            Some("http://docs.example.invalid/mcp")
        );
        assert!(editor.secret_rows[0].value.read(app).is_masked());
    });
    press_setting(cx, "settings.ext_mcp.editor.transport.stdio");
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(editor.secret_rows.is_empty());
        assert_eq!(editor.other_secret_rows.len(), 1);
    });
    assert!(
        cx.debug_bounds("settings.ext_mcp.editor.secret.0")
            .is_none()
    );
    press_setting(cx, "settings.ext_mcp.editor.transport.http");
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        let value = editor.secret_rows[0].value.read(app);
        assert!(value.is_masked());
        assert_eq!(value.text(), "sample-sensitive-value");
    });
    cx.simulate_input("/v2");
    cx.run_until_parked();
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(editor.confirmed_http_url.is_none());
    });
    press_setting(cx, "settings.ext_mcp.editor.save");
    assert!(cx.debug_bounds("settings.ext_mcp.editor.problem").is_some());
    cx.update(|window, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(editor.url.read(app).focus_handle().is_focused(window));
        assert!(
            !editor
                .invalid_field
                .as_ref()
                .unwrap()
                .1
                .contains("sample-sensitive-value")
        );
    });
    assert!(
        !dir.path()
            .join(shellune_storage::MCP_CLIENTS_FILE_NAME)
            .exists()
    );
}

#[gpui::test]
fn external_mcp_transport_errors_reveal_the_first_invalid_field_without_saving(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("external-mcp-invalid-draft");
    let (view, cx) = external_mcp_settings(cx, &dir);
    click(cx, "settings.ext_mcp.add");
    cx.simulate_input("Documentation");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.enabled");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_capture_locale(Locale::Chinese, cx);
        })
    });
    cx.run_until_parked();
    let invalid = |cx: &mut VisualTestContext, field: &'static str| {
        press_setting(cx, "settings.ext_mcp.editor.save");
        let problem = bounds_of(cx, "settings.ext_mcp.editor.problem");
        assert!(bounds_of(cx, field).contains(&problem.center()));
        assert!(bounds_of(cx, "settings.scroll").contains(&problem.center()));
        cx.update(|_, app| {
            let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
            let (selector, text) = editor.invalid_field.as_ref().unwrap();
            assert_eq!(selector.as_ref(), field);
            assert!(!text.contains("test-value"));
            assert!(editor.problem.is_none());
        });
        assert!(
            !dir.path()
                .join(shellune_storage::MCP_CLIENTS_FILE_NAME)
                .exists()
        );
    };
    press_setting(cx, "settings.ext_mcp.editor.command");
    cx.simulate_input("never-run");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.args");
    cx.simulate_input(&"one ".repeat(shellune_storage::MAX_EXTERNAL_MCP_ARGS + 1));
    cx.run_until_parked();
    invalid(cx, "settings.ext_mcp.editor.args");
    press_setting(cx, "settings.ext_mcp.editor.transport.http");
    cx.simulate_input("https://docs.example.invalid/mcp");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.add_secret");
    cx.simulate_input("Authorization:");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_input("test-value");
    cx.run_until_parked();
    invalid(cx, "settings.ext_mcp.editor.secret.0.key");
    cx.simulate_keystrokes("end backspace");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.add_secret");
    cx.simulate_input("authorization");
    cx.run_until_parked();
    invalid(cx, "settings.ext_mcp.editor.secret.1.key");
    assert!(!shellune_storage::VaultStore::at(dir.path()).exists());
}

#[gpui::test]
fn external_mcp_probe_leaves_no_record_and_disabled_save_keeps_values_only_in_the_vault(
    cx: &mut TestAppContext,
) {
    use crate::app::mcp_client::{ExternalMcpServerStatus, ExternalMcpTestStatus};
    let dir = TempDir::new("external-mcp-masked-save");
    let store = shellune_storage::ExternalMcpClientStore::at(dir.path());
    let auth = "Bearer loopback-test-only";
    let endpoint = LoopbackExternalMcpServer::start(auth.to_owned());
    let (view, cx) = external_mcp_settings(cx, &dir);
    click(cx, "settings.ext_mcp.add");
    cx.simulate_input("Documentation");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.enabled");
    press_setting(cx, "settings.ext_mcp.editor.transport.http");
    cx.simulate_input(&endpoint.url);
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.add_secret");
    cx.simulate_input("Authorization");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_input(auth);
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.test");
    assert!(wait_for(|| {
        cx.run_until_parked();
        cx.update(|_, app| {
            let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
            editor.test_status == Some(ExternalMcpTestStatus::Succeeded { tool_count: 1 })
        })
    }));
    assert!(!store.path().exists());
    assert!(!shellune_storage::VaultStore::at(dir.path()).exists());
    assert!(endpoint.calls.lock().unwrap().is_empty());

    press_setting(cx, "settings.ext_mcp.editor.save");
    assert!(wait_for(|| {
        cx.run_until_parked();
        cx.update(|_, app| view.read(app).ext_mcp_editor_for_test().is_none())
    }));
    let book = store.load().unwrap();
    assert_eq!(book.servers().len(), 1);
    let saved = &book.servers()[0];
    let id = saved.id;
    assert!(!saved.enabled);
    assert_eq!(
        saved.default_grant,
        shellune_core::tool_policy::ExternalMcpGrant::Ask
    );
    assert_eq!(saved.transport.header_keys(), ["Authorization"]);
    assert!(
        !std::fs::read_to_string(store.path())
            .unwrap()
            .contains(auth)
    );
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(matches!(
            v.ext_mcp_status_for_test(id),
            Some(ExternalMcpServerStatus::Disabled)
        ));
        assert!(v.ext_mcp_active_tool_names_for_test().is_empty());
        let record = v.mcp_client_secret(id).unwrap().unwrap();
        assert_eq!(record.header_value("Authorization").unwrap().expose(), auth);
    });
    expire_toasts(cx);
    press_setting(cx, "settings.ext_mcp.server.0.edit");
    cx.update(|_, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        let value = editor.secret_rows[0].value.read(app);
        assert!(value.is_masked() && value.text().is_empty());
    });
    let key = "settings.ext_mcp.editor.secret.0.key";
    scroll_wholly_into_view(cx, "settings.scroll", key);
    clear_field(cx, key, "Authorization".len());
    cx.simulate_input("X-Service");
    cx.run_until_parked();
    press_setting(cx, "settings.ext_mcp.editor.save");
    assert!(cx.debug_bounds("settings.ext_mcp.editor.problem").is_some());
    cx.update(|window, app| {
        let v = view.read(app);
        let editor = v.ext_mcp_editor_for_test().unwrap();
        assert!(
            editor.secret_rows[0]
                .value
                .read(app)
                .focus_handle()
                .is_focused(window)
        );
        let record = v.mcp_client_secret(id).unwrap().unwrap();
        assert_eq!(record.header_value("Authorization").unwrap().expose(), auth);
        assert!(record.header_value("X-Service").is_none());
    });
    assert_eq!(store.load().unwrap().get(id), Some(saved));
    assert!(endpoint.calls.lock().unwrap().is_empty());
}

#[gpui::test]
fn missing_external_credentials_block_connect_and_reveal_the_field_on_edit(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("external-mcp-missing-secret");
    let (view, cx) = external_mcp_settings(cx, &dir);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut server = shellune_storage::ExternalMcpServerConfig::new(
        "Documentation",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: format!("http://{}/mcp", listener.local_addr().unwrap()),
            allow_insecure_http: false,
            header_keys: vec!["Authorization".into()],
        },
    );
    server.enabled = true;
    let id = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_upsert_server_for_test(server, None, cx).unwrap()
        })
    });
    cx.run_until_parked();
    assert!(matches!(
        cx.update(|_, app| view.read(app).ext_mcp_status_for_test(id)),
        Some(crate::app::mcp_client::ExternalMcpServerStatus::Error { .. })
    ));
    assert!(cx.debug_bounds("settings.ext_mcp.server.error").is_some());
    press_setting(cx, "settings.ext_mcp.server.0.edit");
    press_setting(cx, "settings.ext_mcp.editor.test");
    assert!(cx.debug_bounds("settings.ext_mcp.editor.problem").is_some());
    cx.update(|window, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(
            editor.secret_rows[0]
                .value
                .read(app)
                .focus_handle()
                .is_focused(window)
        );
        assert!(editor.test_status.is_none());
    });
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[gpui::test]
fn external_mcp_overrides_can_inherit_again_and_failed_removal_keeps_the_client_and_vault(
    cx: &mut TestAppContext,
) {
    use shellune_core::tool_policy::ExternalMcpGrant;
    let dir = TempDir::new("external-mcp-atomic-remove");
    let (view, cx) = external_mcp_settings(cx, &dir);
    let auth = "Bearer loopback-auth";
    let endpoint = LoopbackExternalMcpServer::start(auth.to_owned());
    let mut server = shellune_storage::ExternalMcpServerConfig::new(
        "Docs",
        shellune_storage::ExternalMcpTransport::StreamableHttp {
            url: endpoint.url.clone(),
            allow_insecure_http: false,
            header_keys: vec!["Authorization".into()],
        },
    );
    server.enabled = true;
    let id = server.id;
    let mut secret = shellune_storage::VaultMcpClientSecretRecord::default();
    secret.set_header("Authorization", shellune_core::SecretString::new(auth));
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ext_mcp_upsert_server_for_test(server, Some(secret), cx)
                .unwrap();
        })
    });
    let active = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ext_mcp_active_tool_names_for_test())
    };
    wait_for_external_mcp(&view, cx, id, false);
    let expected_tools = ["mcp__docs__query_incidents"];
    assert_eq!(active(cx), expected_tools);
    let store = shellune_storage::ExternalMcpClientStore::at(dir.path());
    press_setting(cx, "settings.ext_mcp.server.0.tools.toggle");
    press_setting(cx, "settings.ext_mcp.server.0.tool.0.never");
    assert!(active(cx).is_empty());
    press_setting(cx, "settings.ext_mcp.server.0.tool.0.default");
    assert_eq!(active(cx), expected_tools);
    assert!(
        store
            .load()
            .unwrap()
            .get(id)
            .unwrap()
            .tool_overrides
            .is_empty()
    );
    press_setting(cx, "settings.ext_mcp.server.0.grant.never");
    assert!(active(cx).is_empty());
    assert_eq!(
        store
            .load()
            .unwrap()
            .get(id)
            .unwrap()
            .grant_for_tool("query_incidents"),
        ExternalMcpGrant::Never
    );
    press_setting(cx, "settings.ext_mcp.server.0.grant.ask");
    press_setting(cx, "settings.ext_mcp.server.0.remove");
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.0.remove.question")
            .is_some()
    );
    assert_eq!(active(cx), expected_tools);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.0.remove.confirm")
            .is_none()
    );
    press_setting(cx, "settings.ext_mcp.server.0.remove");
    click(cx, "settings.category.mcp-server");
    click(cx, "settings.category.external-mcp");
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.0.remove")
            .is_some()
    );
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.0.remove.confirm")
            .is_none()
    );
    assert_eq!(active(cx), expected_tools);
    press_setting(cx, "settings.ext_mcp.server.0.remove");
    // A directory at the file path makes atomic replacement fail on all platforms.
    let saved_path = dir.path().join("saved.json");
    std::fs::rename(store.path(), &saved_path).unwrap();
    std::fs::create_dir(store.path()).unwrap();
    press_setting(cx, "settings.ext_mcp.server.0.remove.confirm");
    assert_eq!(active(cx), expected_tools);
    assert!(
        cx.debug_bounds("settings.ext_mcp.server.0.remove.cancel")
            .is_some()
    );
    cx.update(|_, app| {
        let record = view.read(app).mcp_client_secret(id).unwrap().unwrap();
        assert_eq!(record.header_value("Authorization").unwrap().expose(), auth);
    });
    std::fs::remove_dir(store.path()).unwrap();
    std::fs::rename(saved_path, store.path()).unwrap();
    expire_toasts(cx);
    press_setting(cx, "settings.ext_mcp.server.0.remove.confirm");
    assert!(active(cx).is_empty());
    assert!(cx.debug_bounds("settings.ext_mcp.empty").is_some());
    assert!(store.load().unwrap().get(id).is_none());
    assert!(cx.update(|_, app| view.read(app).mcp_client_secret(id).unwrap().is_none()));
    assert!(endpoint.calls.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_busy_loopback_port_offers_recovery_and_keyboard_retry_restores_configuration(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-retry");
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let store = shellune_storage::McpSettingsStore::at(dir.path());
    store
        .save(&shellune_storage::McpSettings::new(false, port))
        .unwrap();
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.mcp-server");
    cx.simulate_resize(design_window());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_capture_locale(Locale::Chinese, cx);
        })
    });
    cx.run_until_parked();
    press_setting(cx, "settings.mcp.enabled");
    expire_toasts(cx);
    assert!(cx.debug_bounds("settings.mcp.error").is_some());
    assert!(cx.debug_bounds("settings.mcp.retry").is_some());
    assert!(!cx.update(|_, app| view.read(app).mcp_running()));
    let stops = cx.update(|_, app| view.read(app).mcp_settings_stops_for_test(app));
    assert!(!stops.contains(&McpStop::TestEndpoint) && !stops.contains(&McpStop::CopyPreset));
    press_setting(cx, "settings.mcp.change_port");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Port));
    let viewport = bounds_of(cx, "settings.scroll");
    assert!(viewport.contains(&bounds_of(cx, "settings.mcp.port").center()));
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.mcp_set_approval_timeout(Some(180), cx);
            v.mcp_focus_stop_for_test(McpStop::Enabled, window, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.error").is_some());
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Retry));
    assert!(viewport.contains(&bounds_of(cx, "settings.mcp.retry").center()));
    drop(occupied);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.error").is_none());
    assert!(cx.debug_bounds("settings.mcp.retry").is_none());
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::CopyUrl));
    assert_eq!(
        cx.update(|_, app| view.read(app).mcp_bound_port_for_test()),
        Some(port)
    );
    press_setting(cx, "settings.mcp.preset.token_mode.env");
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.mcp_focus_stop_for_test(McpStop::CopyPreset, window, cx);
        })
    });
    cx.run_until_parked();
    for stop in [McpStop::CopyExport, McpStop::TestEndpoint] {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(mcp_focus(&view, cx), Some(stop));
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::CopyPreset));
    assert!(wait_for(|| {
        cx.run_until_parked();
        cx.debug_bounds("settings.mcp.test_endpoint.result")
            .is_some()
    }));
    press_setting(cx, "settings.mcp.enabled");
    assert!(!cx.update(|_, app| view.read(app).mcp_running()));
    let saved = store.load().unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.port, port);
    assert_eq!(saved.approval_timeout_secs, Some(180));
}

#[gpui::test]
fn mcp_numeric_enter_preserves_the_typed_value_and_never_saves_an_invalid_draft(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-enter");
    let store = shellune_storage::McpSettingsStore::at(dir.path());
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.mcp-server");
    click(cx, "settings.mcp.advanced");
    for (selector, input) in [
        ("settings.mcp.port", "47201"),
        ("settings.mcp.timeout", "315"),
    ] {
        clear_field(cx, selector, 5);
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }
    let saved = store.load().unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.port, 47201);
    assert_eq!(saved.approval_timeout_secs, Some(315));
    for (selector, input, action, field) in [
        (
            "settings.mcp.port",
            "47202",
            McpStop::PortApply,
            McpStop::Port,
        ),
        (
            "settings.mcp.timeout",
            "316",
            McpStop::TimeoutApply,
            McpStop::Timeout,
        ),
    ] {
        clear_field(cx, selector, 5);
        cx.simulate_input(input);
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(mcp_focus(&view, cx), Some(action));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(mcp_focus(&view, cx), Some(field));
    }
    let saved = store.load().unwrap();
    assert_eq!(saved.port, 47202);
    assert_eq!(saved.approval_timeout_secs, Some(316));
    expire_toasts(cx);
    for (selector, invalid_selector, input, stop) in [
        (
            "settings.mcp.port",
            "settings.mcp.port.invalid",
            "65536",
            McpStop::Port,
        ),
        (
            "settings.mcp.timeout",
            "settings.mcp.timeout.invalid",
            "14",
            McpStop::Timeout,
        ),
    ] {
        clear_field(cx, selector, 5);
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        redraw(cx);
        assert_eq!(mcp_focus(&view, cx), Some(stop));
        assert!(cx.debug_bounds(invalid_selector).is_some());
        assert!(cx.debug_bounds("settings.mcp.error").is_none());
        assert_eq!(store.load().unwrap(), saved);
        assert!(cx.update(|_, app| view.read(app).toast_entries().is_empty()));
    }
}

fn audit_call(caller: &str, denied: bool) -> shellune_mcp::McpAuditEvent {
    shellune_mcp::McpAuditEvent {
        id: uuid::Uuid::new_v4(),
        timestamp_unix: crate::app::remote::now_unix(),
        caller: caller.to_owned(),
        tool_name: if denied { "create_note" } else { "list_hosts" }.to_owned(),
        target_summary: None,
        outcome: if denied {
            shellune_mcp::McpAuditOutcome::Denied
        } else {
            shellune_mcp::McpAuditOutcome::ReadAllowed
        },
        duration_ms: 12,
        error_summary: None,
        high_risk: denied,
    }
}

#[gpui::test]
fn a_keyboard_reader_can_reach_both_ends_of_tools_and_recent_activity(cx: &mut TestAppContext) {
    let dir = TempDir::new("mcp-readable-lists");
    let (view, cx) = running_mcp_settings(cx, &dir);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_capture_locale(Locale::Chinese, cx);
            for _ in 0..20 {
                v.mcp_push_audit_event_for_test(audit_call("Docs", false), cx);
            }
        })
    });
    cx.run_until_parked();
    for (toggle, previous, list_stop, list, first, last) in [
        (
            "settings.mcp.tools.toggle",
            McpStop::ManagePermissions,
            McpStop::ToolsList,
            "settings.mcp.tools.list",
            "settings.mcp.tools.direct",
            "settings.mcp.tools.resources_prompts",
        ),
        (
            "settings.mcp.audit.toggle",
            McpStop::AuditClear,
            McpStop::AuditList,
            "settings.mcp.audit.list",
            "settings.mcp.audit.row.0",
            "settings.mcp.audit.row.19",
        ),
    ] {
        press_setting(cx, toggle);
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.mcp_focus_stop_for_test(previous, window, cx);
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(mcp_focus(&view, cx), Some(list_stop));
        let viewport = bounds_of(cx, "settings.scroll");
        let panel = bounds_of(cx, list);
        assert!(
            panel.top() >= viewport.top() - px(1.) && panel.bottom() <= viewport.bottom() + px(1.),
            "the whole {list} viewport fits the page: {panel:?} in {viewport:?}"
        );
        let initial = bounds_of(cx, first);
        assert!(panel.contains(&initial.center()));
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        assert!(bounds_of(cx, first).top() < initial.top());
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert!(
            panel.contains(&bounds_of(cx, last).center()),
            "missing the last row of {list}"
        );
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert!(panel.contains(&bounds_of(cx, first).center()));
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        assert_eq!(mcp_focus(&view, cx), Some(previous));
    }
    cx.update(|_, app| view.update(app, |v, cx| v.set_mcp_enabled(false, cx)));
}

#[gpui::test]
fn audit_clear_includes_filtered_calls_requires_confirmation_and_survives_a_failed_write(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-clear");
    let store = shellune_storage::McpAuditStore::at(dir.path());
    let calls = [audit_call("Docs", false), audit_call("Server", true)];
    for call in &calls {
        store
            .append(crate::app::mcp::audit_event_to_record(call))
            .unwrap();
    }
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    let events =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).mcp_audit_events_for_test());
    click(cx, "settings.category.mcp-server");
    click(cx, "settings.mcp.audit.toggle");
    assert_eq!(events(cx), calls);
    assert!(cx.debug_bounds("settings.mcp.audit.row.1").is_some());
    type_into(cx, "settings.mcp.audit.filter.query", "Server");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditOutcome));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.audit.no_matches").is_some());
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings.mcp.audit.row.0").is_some());
    assert!(cx.debug_bounds("settings.mcp.audit.row.1").is_none());
    press_setting(cx, "settings.mcp.audit.filter.high_risk");
    press_setting(cx, "settings.mcp.audit.clear");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearCancel));
    assert_eq!(store.load().unwrap().len(), 2);
    assert_eq!(events(cx), calls);
    for locale in [Locale::Chinese, Locale::English] {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.set_capture_locale(locale, cx);
            })
        });
        cx.run_until_parked();
        let json = bounds_of(cx, "settings.mcp.audit.export_json");
        let csv = bounds_of(cx, "settings.mcp.audit.export_csv");
        let question = bounds_of(cx, "settings.mcp.audit.clear.question");
        assert!(json.right() <= csv.left() && json.top() == csv.top());
        assert!(json.bottom() <= question.top() && csv.bottom() <= question.top());
        for selector in [
            "settings.mcp.audit.clear.cancel",
            "settings.mcp.audit.clear.confirm",
        ] {
            let button = bounds_of(cx, selector);
            assert!(
                button.left() >= question.left() && button.right() <= question.right() + px(1.)
            );
            assert!(
                button.top() >= question.top() && button.bottom() <= question.bottom() + px(1.)
            );
        }
    }
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClear));
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.confirm")
            .is_none()
    );

    press_setting(cx, "settings.mcp.audit.clear");
    press_setting(cx, "settings.mcp.audit.toggle");
    press_setting(cx, "settings.mcp.audit.toggle");
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.confirm")
            .is_none()
    );
    assert_eq!(events(cx), calls);

    press_setting(cx, "settings.mcp.audit.clear");
    let backup = dir.path().join("prior-audit.json");
    std::fs::rename(store.path(), &backup).unwrap();
    std::fs::create_dir(store.path()).unwrap();
    press_setting(cx, "settings.mcp.audit.clear.confirm");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearCancel));
    assert!(cx.debug_bounds("settings.mcp.audit.warning").is_some());
    assert_eq!(events(cx), calls);
    std::fs::remove_dir(store.path()).unwrap();
    std::fs::rename(backup, store.path()).unwrap();

    press_setting(cx, "settings.mcp.audit.clear.confirm");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::Audit));
    assert!(cx.debug_bounds("settings.mcp.audit.warning").is_none());
    assert!(cx.debug_bounds("settings.mcp.audit.empty").is_some());
    assert!(store.load().unwrap().is_empty());
    assert!(events(cx).is_empty());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.mcp_push_audit_event_for_test(audit_call("Fresh", false), cx);
        })
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("settings.mcp.audit.row.0").is_some(),
        "success resets every filter"
    );
}

#[gpui::test]
fn a_call_arriving_during_clear_requires_new_confirmation_even_at_capacity(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("mcp-clear-at-capacity");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.mcp-server");
    let limit = crate::app::mcp::MAX_MCP_AUDIT_EVENTS;
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            for _ in 0..limit {
                view.mcp_push_audit_event_for_test(audit_call("Docs", false), cx);
            }
        })
    });
    cx.run_until_parked();
    click(cx, "settings.mcp.audit.toggle");
    press_setting(cx, "settings.mcp.audit.clear");
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.confirm")
            .is_some()
    );
    let arrival = audit_call("Fresh", false);
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearConfirm));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.mcp_push_audit_event_for_test(arrival.clone(), cx);
        })
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.changed")
            .is_some()
    );
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.confirm")
            .is_none()
    );
    let current = cx.update(|_, app| view.read(app).mcp_audit_events_for_test());
    assert_eq!(current.len(), limit);
    assert_eq!(current.last(), Some(&arrival));
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearCancel));
    press_setting(cx, "settings.mcp.audit.clear");
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearCancel));
    assert!(
        cx.debug_bounds("settings.mcp.audit.clear.confirm")
            .is_some()
    );
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::AuditClearConfirm));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|_, app| view.read(app).mcp_audit_events_for_test().is_empty()));
}
