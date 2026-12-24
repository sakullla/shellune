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
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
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
    for _ in 0..5 {
        mcp_initialize_session(cx, port, &token);
    }
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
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
}

#[gpui::test]
fn a_drag_in_the_approval_content_copies_only_what_is_selected(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let command = "systemctl restart nginx && journalctl -u nginx -n 50";
    let (pending, _call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: session.to_string(),
            session_label: "web".to_owned(),
            command: command.to_owned(),
        },
        120,
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_push_approval_for_test(pending, cx));
    });
    cx.run_until_parked();
    let text = bounds_of(cx, "mcp.approval.content.text");
    let from = point(text.left() + px(1.0), text.top() + px(4.0));
    let to = point(text.left() + px(80.0), text.top() + px(4.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the command");
    assert!(command.contains(&selected) && selected.len() < command.len());
    assert_eq!(
        mcp_focus(&view, cx),
        None,
        "selecting the content does not move the keyboard to Reject"
    );
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(selected)
    );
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
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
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
fn escape_closes_the_reject_menu_opened_by_the_pointer_with_focus_elsewhere(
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
    let (first, mut first_call) = mcp_injected_approval(exec("echo first"), 120);
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.mcp_push_approval_for_test(first, cx));
    });
    cx.run_until_parked();

    // The pointer opens the menu and leaves the keyboard off the card.
    click(cx, "mcp.approval.deny_menu");
    assert!(cx.update(|_window, app| view.read(app).mcp_deny_menu_open_for_test()));
    assert_eq!(
        mcp_focus(&view, cx),
        None,
        "the press does not take the keyboard to the card"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).mcp_deny_menu_open_for_test()),
        "Escape closes the menu wherever the keyboard is"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).mcp_pending_approval_count_for_test()),
        1,
        "closing the menu answers nothing"
    );
    assert!(mcp_injected_decision(&mut first_call).is_none());
    assert!(cx.debug_bounds("mcp.approval.banner").is_some());
}

#[gpui::test]
fn minimizing_a_review_returns_to_the_terminal_without_approving(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let session = live_remote(cx, &view);
    let (pending, mut call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: session.to_string(),
            session_label: "web".into(),
            command: "pwd".into(),
        },
        120,
    );
    cx.update(|window, app| {
        let handle = view
            .read(app)
            .pane_for_test(session)
            .unwrap()
            .read(app)
            .focus_handle()
            .clone();
        window.focus(&handle);
        view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx));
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
    assert!(mcp_injected_decision(&mut call).is_none());
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(mcp_focus(&view, cx), Some(McpStop::ApprovalDeny));
    assert!(mcp_injected_decision(&mut call).is_none());
    click(cx, "mcp.approval.deny");
    assert!(matches!(
        mcp_injected_decision(&mut call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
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
            use std::io::{Read as _, Write as _};
            while !stop_bg.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        let mut buf = vec![0u8; 32_768];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let (head, body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));
                        let auth_ok = expected_auth.is_empty()
                            || head.lines().any(|line| {
                                line.to_ascii_lowercase().starts_with("authorization:")
                                    && line.contains(&expected_auth)
                            });
                        if !auth_ok {
                            let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\n\r\nunauthorized";
                            let _ = stream.write_all(resp.as_bytes());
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
                                let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n";
                                let _ = stream.write_all(resp.as_bytes());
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
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: ext-sess-1\r\nContent-Length: {}\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = stream.write_all(resp.as_bytes());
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
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
    click(cx, "settings.mcp.tab.clients");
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
    let mut connected = false;
    for _ in 0..80 {
        cx.run_until_parked();
        if cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(http_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::Connected { .. })
            )
        }) {
            connected = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        connected,
        "Streamable HTTP external MCP server must connect using Vault v5 secret"
    );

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
    let mut errored = false;
    for _ in 0..80 {
        cx.run_until_parked();
        if cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(bad_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::Error { .. })
            )
        }) {
            errored = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        errored,
        "broken stdio server must transition to isolated Error state"
    );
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
    let mut auto_connected = false;
    for _ in 0..80 {
        cx.run_until_parked();
        if cx.update(|_, app| {
            matches!(
                view.read(app).ext_mcp_status_for_test(auto_id),
                Some(crate::app::mcp_client::ExternalMcpServerStatus::Connected { .. })
            )
        }) {
            auto_connected = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        auto_connected,
        "enabled external MCP server must auto-connect on startup"
    );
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
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.nav.mcp-server");
    click(cx, "settings.mcp.tab.clients");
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
