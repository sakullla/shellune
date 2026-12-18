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
