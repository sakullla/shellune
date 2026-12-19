//! Menu tests of the redesign: layered session and terminal menus, the launcher and the one-line disconnect notice (ADR-6, ADR-7, ADR-8).

use super::*;

use crate::app::copy::menus_redesign_ux::menus_redesign_ux_for;
use crate::app::workspace::short_reason;

/// Rests the pointer on `selector` until its tooltip is drawn, and returns its words.
fn tooltip_words(cx: &mut VisualTestContext, selector: &'static str) -> String {
    hover(cx, selector);
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    crate::app::components::take_shown_tooltip().unwrap_or_default()
}

/// Waits out the submenu's hover delay.
fn wait_submenu_delay(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(
        crate::app::components::SUBMENU_HOVER_DELAY + std::time::Duration::from_millis(20),
    );
    cx.run_until_parked();
}

/// The open submenu row of the head's "more" menu, and whether its keys are in it.
fn more_keys(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> (Option<usize>, bool) {
    let (_, open, inside) = cx.update(|_window, app| view.read(app).session_more_keys_for_test());
    (open, inside)
}

fn armed(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<SplitAxis> {
    cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .layout()
            .armed_split()
            .map(|(_, axis)| axis)
    })
}

/// The chord that opens a launcher row in a split on the right on this platform.
fn split_right_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    }
}

/// The window's copy chord on this platform.
fn copy_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    }
}

#[test]
fn a_disconnect_reason_is_said_in_a_few_words() {
    for locale in [Locale::English, Locale::Chinese] {
        let strings = menus_redesign_ux_for(locale);
        assert_eq!(
            short_reason(
                "the connection could not be established: jump host hop 2: authentication failed (publickey)",
                locale
            ),
            copy::fill(strings.reason_auth_hop, &[("hop", "2")])
        );
        assert_eq!(
            short_reason("the server rejected the credentials", locale),
            strings.reason_auth
        );
        assert_eq!(
            short_reason(
                "the SSH session to web stopped: keepalive timed out",
                locale
            ),
            strings.reason_timeout
        );
        assert_eq!(
            short_reason("the connection was refused", locale),
            strings.reason_refused
        );
        assert_eq!(
            short_reason(
                "the connection could not be established: failed to lookup address information: nodename nor servname provided",
                locale
            ),
            strings.reason_unreachable
        );
        assert_eq!(
            short_reason("the connection was lost", locale),
            strings.reason_remote_closed
        );
        assert_eq!(
            short_reason("the shell exited with code 127", locale),
            copy::fill(strings.reason_exit_code, &[("code", "127")])
        );
    }
    // A reason none of the shapes match gives its first sentence, cut short.
    assert_eq!(
        short_reason(
            "the channel was closed. Something else follows",
            Locale::English
        ),
        "the channel was closed"
    );
    let long = short_reason(&"x".repeat(200), Locale::English);
    assert!(
        long.chars().count() <= 48 && long.ends_with('\u{2026}'),
        "{long}"
    );
}

/// Session actions fit in two levels, including at the largest text size.
#[gpui::test]
async fn the_session_menu_is_layered_and_every_command_is_two_presses_away(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let _second = live_remote_second(cx, &view, first);
    show_remote_terminal(cx, &view, first);
    largest_text_size(&view, cx);
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();

    click(cx, "session.more");
    let viewport = cx.update(|window, _app| window.viewport_size());
    let menu = bounds_of(cx, "session.more.menu");
    assert_fits_inside(menu, viewport, "session.more.menu");
    let rows = cx
        .update(|_window, app| view.read(app).session_more_row_count_for_test(app))
        .expect("the menu is open");
    assert_eq!(rows, 5);
    // Nothing in it scrolls: the menu is whole at 720x480.
    let close = bounds_of(cx, "session.more.close");
    assert!(
        close.bottom() <= menu.bottom() + px(0.5),
        "{close:?} {menu:?}"
    );
    for nested in [
        "session.more.bar_snippets",
        "session.more.snippets",
        "session.more.split_right",
        "session.more.split_down",
        "session.more.split_with",
        "session.more.split_right_with",
        "session.more.split_down_with",
        "session.more.close_more",
        "session.more.close_others",
        "session.more.close_right",
        "terminal.more.copy",
        "terminal.menu.log_start",
    ] {
        assert!(
            cx.debug_bounds(nested).is_none(),
            "{nested} is off the top level"
        );
    }
    for top in [
        "terminal.more.mode",
        "terminal.more.font",
        "session.more.tab",
        "session.more.tools",
        "session.more.close",
    ] {
        assert_inside_box(bounds_of(cx, top), menu, top);
    }

    // The pointer resting on Tools opens its submenu after the delay, beside the menu.
    hover(cx, "session.more.tools");
    assert_eq!(
        more_keys(&view, cx).0,
        None,
        "it waits for the pointer to rest"
    );
    wait_submenu_delay(cx);
    let tools_row = cx
        .update(|_window, app| view.read(app).session_more_row_of_for_test(app, "tools"))
        .expect("the tools row");
    assert_eq!(more_keys(&view, cx).0, Some(tools_row));
    let sub = bounds_of(cx, "session.more.tools.menu");
    assert!(
        sub.left() >= menu.right() - px(1.0) || sub.right() <= menu.left() + px(1.0),
        "the submenu opens beside the menu, not over it: {sub:?} {menu:?}"
    );
    assert_fits_inside(sub, viewport, "session.more.tools.menu");
    for item in [
        "session.more.bar_snippets",
        "session.more.split_right",
        "session.more.split_down",
        "session.more.split_right_with",
        "session.more.split_down_with",
        "session.more.forwards",
        "session.more.global_forwards",
        "session.more.transfers",
        "session.more.snippets",
        "session.more.batch",
    ] {
        assert_inside_box(bounds_of(cx, item), sub, item);
    }

    // A press opens one at once.
    click(cx, "session.more.tab");
    for item in [
        "session.more.duplicate",
        "session.more.rename",
        "session.more.accents",
        "session.more.close_others",
        "session.more.close_right",
    ] {
        assert_inside_box(
            bounds_of(cx, item),
            bounds_of(cx, "session.more.tab.menu"),
            item,
        );
    }
    // A command in a submenu runs and closes the menus.
    click(cx, "session.more.tools");
    click(cx, "session.more.transfers");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).tool_for_test()),
        Some(crate::app::view::Tool::Transfers)
    );
}

/// The head's "more" menu is walked from the keyboard while the terminal keeps it: the
/// arrows move, Right opens a submenu and moves into it, Left comes back, Escape closes
/// the submenu before the menu, and Enter runs a submenu's row (ADR-6).
#[gpui::test]
async fn the_session_menu_and_its_submenus_answer_the_keyboard(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    click(cx, "session.more");
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    let before = cx.update(|_window, app| pane.read(app).sent().to_vec());
    let tools = cx
        .update(|_window, app| view.read(app).session_more_row_of_for_test(app, "tools"))
        .expect("the tools row");
    press_key(cx, "down");
    let mut guard = 0;
    while cx.update(|_window, app| view.read(app).session_more_keys_for_test().0) != Some(tools) {
        press_key(cx, "down");
        guard += 1;
        assert!(guard < 20, "Down reaches the Tools row");
    }
    assert!(
        cx.debug_bounds("session.more.tools.selected").is_some(),
        "the keyboard's row is drawn as selected"
    );
    press_key(cx, "right");
    assert_eq!(more_keys(&view, cx), (Some(tools), true));
    assert!(
        cx.debug_bounds("session.more.bar_snippets.selected")
            .is_some()
    );
    press_key(cx, "down");
    assert!(cx.debug_bounds("session.more.snippets.selected").is_some());
    press_key(cx, "left");
    assert_eq!(
        more_keys(&view, cx),
        (None, false),
        "Left goes back to the menu"
    );
    press_key(cx, "right");
    press_key(cx, "escape");
    assert_eq!(more_keys(&view, cx), (None, false));
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "Escape closes the submenu first and leaves the menu up"
    );
    press_key(cx, "enter");
    assert_eq!(
        more_keys(&view, cx),
        (Some(tools), true),
        "Enter opens it too"
    );
    // The last group contains transfers and the two forwarding commands.
    press_key(cx, "end");
    assert!(
        cx.debug_bounds("session.more.global_forwards.selected")
            .is_some()
    );
    press_key(cx, "up");
    press_key(cx, "up");
    assert!(cx.debug_bounds("session.more.transfers.selected").is_some());
    press_key(cx, "enter");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).tool_for_test()),
        Some(crate::app::view::Tool::Transfers)
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        before,
        "no key of the menu reached the program"
    );
}

/// The terminal's right-click menu keeps its everyday commands on top and the less
/// frequent ones - the trzsz upload and the session log - under "More", which the pointer
/// and the keyboard open (ADR-6).
#[gpui::test]
async fn the_terminal_menu_keeps_its_rare_commands_under_more(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    let open_menu = |cx: &mut VisualTestContext| {
        let viewport = bounds_of(cx, "terminal.viewport");
        let inside = point(viewport.origin.x + px(40.0), viewport.origin.y + px(40.0));
        cx.simulate_mouse_down(inside, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(inside, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
    };
    open_menu(cx);
    let menu = bounds_of(cx, "terminal.menu");
    assert_inside_box(
        bounds_of(cx, "terminal.menu.more"),
        menu,
        "terminal.menu.more",
    );
    assert!(cx.debug_bounds("terminal.menu.trzsz_upload").is_none());
    assert!(cx.debug_bounds("terminal.menu.log_start").is_none());

    // The pointer resting on More opens it beside the menu.
    hover(cx, "terminal.menu.more");
    wait_submenu_delay(cx);
    let sub = bounds_of(cx, "terminal.menu.more.menu");
    assert!(
        sub.left() >= menu.right() - px(1.0) || sub.right() <= menu.left() + px(1.0),
        "{sub:?} beside {menu:?}"
    );
    for item in [
        "terminal.menu.trzsz_upload",
        "terminal.menu.log_start",
        "terminal.menu.log_history",
    ] {
        assert_inside_box(bounds_of(cx, item), sub, item);
    }
    // Moving across the menu's other rows on the way does not close it at once.
    hover(cx, "terminal.menu.split_down");
    hover(cx, "terminal.menu.more.menu");
    wait_submenu_delay(cx);
    assert!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test().0)
            .is_some(),
        "a pointer that reaches the submenu keeps it open"
    );
    press_key(cx, "escape");
    assert!(
        cx.update(|_window, app| pane.read(app).context_menu_open()),
        "Escape closes the submenu first"
    );
    press_key(cx, "escape");
    assert!(!cx.update(|_window, app| pane.read(app).context_menu_open()));

    // From the keyboard: End reaches More, Right opens it with its first row marked,
    // Left comes back.
    open_menu(cx);
    press_key(cx, "end");
    let more = cx.update(|_window, app| pane.read(app).menu_cursor_for_test());
    press_key(cx, "right");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test()),
        (more, true)
    );
    assert!(
        [
            "terminal.menu.save_note.selected",
            "terminal.menu.trzsz_upload.selected",
        ]
        .iter()
        .any(|first| cx.debug_bounds(first).is_some()),
        "the submenu's first row is marked"
    );
    press_key(cx, "left");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test()),
        (None, false)
    );
    assert!(cx.update(|_window, app| pane.read(app).context_menu_open()));
    press_key(cx, "escape");
}

/// The "+" launcher has no target switch (ADR-7): a row's icons and Cmd/Ctrl or Alt
/// with Enter open it in a split, the arrows mark a row Enter opens, and a launcher
/// opened for a split says so in a chip that clears back to a new tab.
#[gpui::test]
async fn the_launcher_opens_rows_in_splits_from_their_icons_keys_and_modifiers(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let first = live_remote(cx, &view);
    show_remote_terminal(cx, &view, first);

    click(cx, "header.primary");
    redraw(cx);
    assert!(cx.debug_bounds("launcher.target").is_none());
    assert!(cx.debug_bounds("launcher.target.chip").is_none());
    let row = bounds_of(cx, "launcher.host.0");
    let icon = bounds_of(cx, "launcher.host.0.split_down");
    assert_inside_box(icon, row, "launcher.host.0.split_down");
    assert!(cx.debug_bounds("launcher.hint").is_some());
    let actions = bounds_of(cx, "launcher.actions");
    for action in [
        "menu.quick",
        "menu.new_host",
        "menu.import",
        "launcher.more",
    ] {
        let bounds = bounds_of(cx, action);
        assert_inside_box(bounds, actions, action);
        assert!(
            (bounds.center().y - actions.center().y).abs() < px(1.0),
            "{action} is on the one line of actions"
        );
    }
    // The less frequent ways wait under "...".
    click(cx, "launcher.more");
    assert!(cx.debug_bounds("shell.custom").is_some());
    assert!(cx.debug_bounds("menu.new_window").is_some());

    // The row's icon opens it in a split below.
    click(cx, "launcher.host.0.split_down");
    assert!(!cx.update(|_window, app| view.read(app).shell_menu_open()));
    assert_eq!(armed(&view, cx), Some(SplitAxis::TopBottom));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, _cx| view.workspace_mut_for_test().disarm()));
    show_remote_terminal(cx, &view, first);

    // The arrows mark a row and the modifier with Enter opens it in a split.
    click(cx, "header.primary");
    let hosts_at = cx.update(|_window, app| view.read(app).workspace().shells().len());
    for _ in 0..=hosts_at {
        press_key(cx, "down");
    }
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
    cx.simulate_keystrokes(split_right_chord());
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).shell_menu_open()));
    assert_eq!(armed(&view, cx), Some(SplitAxis::LeftRight));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, _cx| view.workspace_mut_for_test().disarm()));
    show_remote_terminal(cx, &view, first);

    // Opened for a split from the session's menu, the launcher says so in a chip;
    // clearing it opens a new tab instead.
    click(cx, "session.more");
    click(cx, "session.more.tools");
    click(cx, "session.more.split_right_with");
    redraw(cx);
    let chip = bounds_of(cx, "launcher.target.chip");
    assert!(
        chip.right() <= bounds_of(cx, "launcher.search").right(),
        "the chip sits in the search row"
    );
    assert_eq!(armed(&view, cx), Some(SplitAxis::LeftRight));
    click(cx, "launcher.target.clear");
    assert_eq!(armed(&view, cx), None, "the chip clears back to a new tab");
    assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
    press_key(cx, "escape");
}

/// With more hosts than the launcher can show at 720x480, the arrows bring the row
/// they mark into the list's view, so Enter never opens a row out of sight (R8).
#[gpui::test]
async fn the_launcher_arrows_keep_the_marked_row_in_view(cx: &mut TestAppContext) {
    let dir = TempDir::new("launcher-scroll");
    let hosts: Vec<HostConfig> = (0..40)
        .map(|index| stored_host(&format!("host-{index:02}"), "10.0.0.5", 22, "deploy", None))
        .collect();
    seed(&dir.store(), hosts);
    let (view, cx) = hosts_view(cx, HostStore::at(dir.path()));
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    click(cx, "header.primary");
    redraw(cx);
    let shells = cx.update(|_window, app| view.read(app).workspace().shells().len());
    let count = shells + 40;
    let last = "launcher.host.39";
    let picker = bounds_of(cx, "shell.picker");
    assert!(
        bounds_of(cx, last).bottom() > picker.bottom(),
        "the list holds more hosts than fit"
    );

    // The menu's entrance rises a few pixels while the frames are drawn, and the
    // list scrolls by the bounds of the frame before, so a row may sit up to that
    // rise past the edge; a row out of sight is a whole row or more away.
    let rise = px(6.5);
    let in_view = |cx: &mut VisualTestContext, selector: &'static str| {
        let picker = bounds_of(cx, "shell.picker");
        let row = bounds_of(cx, selector);
        assert!(
            row.top() >= picker.top() - rise && row.bottom() <= picker.bottom() + rise,
            "{selector} is in the launcher's view: {row:?} in {picker:?}"
        );
    };
    // Up from no row marks the last one, at the list's foot.
    press_key(cx, "up");
    redraw(cx);
    redraw(cx);
    in_view(cx, last);
    // Down wraps to the first row, back at the top.
    press_key(cx, "down");
    redraw(cx);
    redraw(cx);
    let row = |at: usize| -> &'static str {
        let name = if at < shells {
            format!("shell.choice.{at}")
        } else {
            format!("launcher.host.{}", at - shells)
        };
        Box::leak(name.into_boxed_str())
    };
    in_view(cx, row(0));
    // Walking down the list keeps each marked row in view.
    for at in 1..count {
        press_key(cx, "down");
        redraw(cx);
        in_view(cx, row(at));
    }
    press_key(cx, "escape");
}

/// A dropped session states itself in one line at 1120 and 720 wide - the headline and
/// the reason in a few words - and its details are a read-only block whose selected
/// words Cmd/Ctrl+C copies (ADR-8, R4).
#[gpui::test]
async fn the_disconnect_notice_is_one_short_line_and_its_details_select_and_copy(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let diagnostic = "keepalive timed out after 3 missed replies from 10.0.0.5:22 (no response \
                      to keepalive@openssh.com within 45s); the transport was torn down";
    lose_pane_with(&view, cx, id, diagnostic);
    let strings = menus_redesign_ux_for(Locale::English);
    for window in [design_window(), narrow_window()] {
        cx.simulate_resize(window);
        cx.run_until_parked();
        let banner = bounds_of(cx, "terminal.failure");
        let line =
            cx.update(|_window, app| view.read(app).metrics_for_test().large_control_height());
        assert!(
            (banner.size.height - line).abs() <= px(1.5),
            "the notice is one line at {window:?}: {banner:?}"
        );
        for part in [
            "terminal.failure.headline",
            "terminal.failure.next",
            "terminal.failure.details",
            "terminal.failure.dismiss",
        ] {
            assert_inside_box(bounds_of(cx, part), banner, part);
        }
    }
    let said = tooltip_words(cx, "terminal.failure.headline");
    assert!(
        said.contains(strings.reason_timeout) && !said.contains("keepalive@openssh.com"),
        "the notice says the reason in a few words: {said:?}"
    );

    cx.simulate_resize(design_window());
    cx.run_until_parked();
    // The Enter keycap is inside the Reconnect button: "[Reconnect Enter]".
    assert_inside_box(
        bounds_of(cx, "terminal.failure.enter"),
        bounds_of(cx, "terminal.failure.next"),
        "terminal.failure.enter",
    );
    click(cx, "terminal.failure.details");
    redraw(cx);
    let text = bounds_of(cx, "terminal.failure.diagnostic");
    let from = point(text.left() + px(12.0), text.top() + px(12.0));
    let to = point(text.left() + px(80.0), text.top() + px(12.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the diagnostic");
    assert!(
        !selected.is_empty() && selected.len() < diagnostic.len(),
        "{selected:?}"
    );
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(copied, selected, "the shortcut copies the selected words");
    assert!(
        cx.update(|_window, app| view.read(app).banner_shown_for_test(id, app)),
        "the notice is still up"
    );
}
