//! Shortcuts, menus and Escape.

use super::*;

/// The tab and palette shortcuts have to work while a terminal has the keyboard, and
/// none of them may take a key a shell program reads on its own.
#[test]
fn the_tab_and_palette_shortcuts_reach_past_a_terminal() {
    for platform in [Platform::Windows, Platform::Linux, Platform::MacOs] {
        let bindings = key_bindings(platform);
        let (next, previous) = platform.tab_cycle_keystrokes();
        let mut required = vec![
            platform.palette_keystroke(),
            platform.close_tab_keystroke(),
            next,
            previous,
        ];
        if platform == Platform::MacOs {
            required.push("cmd-k");
        }
        for keystroke in required {
            let wanted = gpui::Keystroke::parse(keystroke)
                .expect("a valid keystroke")
                .unparse();
            let binding = bindings
                .iter()
                .find(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .map(|keystroke| keystroke.unparse())
                        .collect::<Vec<_>>()
                        .join(" ")
                        == wanted
                })
                .unwrap_or_else(|| panic!("{keystroke} is not bound on {platform:?}"));
            let predicate = format!("{:?}", binding.predicate());
            assert!(
                !predicate.contains("Not"),
                "{keystroke} must reach past a terminal, got {predicate}"
            );
        }
    }
    // Ctrl+W, Ctrl+P, and Ctrl+K are shell keys on Windows and Linux; Ctrl+K may only
    // bind OutsideTerminal (`Shellune && !Terminal`) so terminals keep Ctrl+K (R10).
    for platform in [Platform::Windows, Platform::Linux] {
        assert_eq!(platform.close_tab_keystroke(), "ctrl-shift-w");
        assert_eq!(platform.palette_keystroke(), "ctrl-shift-p");
        let bindings = key_bindings(platform);
        let ctrl_k = gpui::Keystroke::parse("ctrl-k").unwrap().unparse();
        let ctrl_k_bindings: Vec<_> = bindings
            .iter()
            .filter(|b| {
                b.keystrokes()
                    .iter()
                    .map(|k| k.unparse())
                    .collect::<Vec<_>>()
                    .join(" ")
                    == ctrl_k
            })
            .collect();
        assert_eq!(
            ctrl_k_bindings.len(),
            1,
            "ctrl-k should have exactly one OutsideTerminal binding on {platform:?}"
        );
        let predicate = format!("{:?}", ctrl_k_bindings[0].predicate());
        assert!(
            predicate.contains("Not") && predicate.contains("Terminal"),
            "ctrl-k must exclude Terminal context on {platform:?}, got {predicate}"
        );
    }
}

#[gpui::test]
async fn changing_a_shortcut_applies_at_once_and_the_palette_shows_it(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    let title = title_in_page(cx);
    click(cx, "nav.settings");
    click(cx, "settings.category.keys");
    assert_eq!(
        title_in_page(cx),
        title,
        "the title stands as the hosts' does"
    );
    // Nothing narrows the list, so nothing is counted; a search is.
    assert!(cx.debug_bounds("header.count").is_none());
    type_into(cx, "settings.keys.search", "ctrl");
    assert!(cx.debug_bounds("header.count").is_some());
    for _ in 0..4 {
        press_key(cx, "backspace");
    }
    assert!(cx.debug_bounds("header.count").is_none());

    // Only the keyboard's row shows its commands, in the place kept for them.
    cx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
    cx.run_until_parked();
    let row = bounds_of(cx, "settings.keys.row.nav.settings");
    let hidden = bounds_of(cx, "settings.keys.actions.nav.settings.hidden");
    for _ in 0..8 {
        if cx
            .debug_bounds("settings.keys.actions.nav.settings.shown")
            .is_some()
        {
            break;
        }
        press_key(cx, "down");
    }
    assert_eq!(
        bounds_of(cx, "settings.keys.actions.nav.settings.shown"),
        hidden
    );
    assert_eq!(bounds_of(cx, "settings.keys.row.nav.settings"), row);
    click(cx, "settings.keys.change.nav.settings");
    assert!(
        cx.debug_bounds("keys.capture").is_some(),
        "the capture layer opens"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).capturing_for()),
        Some("nav.settings")
    );

    cx.simulate_keystrokes("ctrl-alt-s");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).capturing_for()),
        None,
        "a usable combination closes the layer"
    );
    assert_eq!(
        cx.update(|_window, app| view
            .read(app)
            .keymap()
            .keystroke("nav.settings")
            .map(str::to_owned)),
        Some("ctrl-alt-s".to_owned())
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).keymap().label("nav.settings")),
        Some(crate::app::keymap::keystroke_label(
            "ctrl-alt-s",
            Platform::current()
        ))
    );
    // The command palette reads the same configuration, so its hint changed too.
    assert_eq!(
        cx.update(|_window, app| view.read(app).palette_shortcut(copy::ux().settings_title)),
        Some(crate::app::keymap::keystroke_label(
            "ctrl-alt-s",
            Platform::current()
        )),
        "the palette shows the binding in force"
    );

    // The old combination no longer goes to the settings, the new one does.
    click(cx, "nav.hosts");
    let old = Keymap::defaults(Platform::current())
        .keystroke("nav.settings")
        .expect("the default settings shortcut")
        .to_owned();
    cx.simulate_keystrokes(&old);
    cx.run_until_parked();
    assert_eq!(
        destination_of(&view, cx),
        Destination::Hosts,
        "the replaced combination no longer reaches the settings"
    );
    cx.simulate_keystrokes("ctrl-alt-s");
    cx.run_until_parked();
    assert_eq!(destination_of(&view, cx), Destination::Settings);
}

#[gpui::test]
async fn menu_keys_walk_the_cursor_skip_disabled_wrap_and_never_reach_the_shell(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("some output\r\n", cx);
    // A clipboard with only an empty string keeps Paste disabled, so the walk over
    // the disabled rows is deterministic.
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    let before = sent_bytes(&pane, cx);

    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| pane.read(app).menu_open_for_test()),
        "Shift+F10 opens the context menu"
    );
    // Copy and Paste are disabled, Select All is the first enabled command.
    assert_eq!(
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx))),
        Some(2),
        "opening by keyboard preselects the first enabled row"
    );

    cx.simulate_keystrokes("down");
    assert_eq!(
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx))),
        Some(4),
        "Down skips the divider"
    );
    cx.simulate_keystrokes("up");
    assert_eq!(
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx))),
        Some(2),
        "Up skips the divider back"
    );
    cx.simulate_keystrokes("up");
    let wrapped =
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx)));
    assert!(
        wrapped.unwrap_or(0) > 4,
        "Up on the first row wraps to the last enabled row: {wrapped:?}"
    );
    cx.simulate_keystrokes("home");
    assert_eq!(
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx))),
        Some(2),
        "Home jumps to the first enabled row"
    );
    cx.simulate_keystrokes("end");
    assert_eq!(
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.menu_cursor_for_test(cx))),
        wrapped,
        "End jumps to the last enabled row"
    );

    // No key of the walk writes to the shell behind the menu.
    cx.simulate_keystrokes("x");
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "not even an unhandled key may leak to the shell while a menu is open"
    );

    // Enter on Select All activates once and closes the menu.
    cx.simulate_keystrokes("home");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| pane.read(app).menu_open_for_test()),
        "Enter activates the row and closes the menu"
    );
    assert!(
        cx.update(|_window, app| pane.read(app).selection_text_for_test().is_some()),
        "Select All ran"
    );
    assert_eq!(sent_bytes(&pane, cx), before, "activating writes nothing");

    // After the menu closes the keys are the shell's again.
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("x");
    let mut expected = before.clone();
    expected.extend_from_slice(b"\x1bx");
    assert_eq!(
        sent_bytes(&pane, cx),
        expected,
        "after closing, Escape and letters reach the program"
    );
}

#[gpui::test]
async fn escape_closes_only_the_topmost_layer_one_key_at_a_time(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with(&lines_with_needles(), cx);
    click(cx, "terminal.search");
    cx.simulate_input("needle");
    cx.run_until_parked();
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    let before = sent_bytes(&pane, cx);

    // The find bar holds the keyboard, so the menu key is spent on it rather than
    // stacking a menu over it (ADR-5): the layers unwind one Escape at a time.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| pane.read(app).menu_open_for_test()),
        "no menu stacks over the bar that holds the keyboard"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !search_state_of(&pane, cx).open,
        "the first Escape closes the find bar"
    );
    // The menu is a layer of its own: one Escape for it, and none of them the shell's.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane.read(app).menu_open_for_test()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| pane.read(app).menu_open_for_test()),
        "the next Escape closes the menu"
    );
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "no Escape reached the shell while anything floated"
    );
    cx.simulate_keystrokes("escape");
    let mut expected = before;
    expected.extend_from_slice(b"\x1b");
    assert_eq!(
        sent_bytes(&pane, cx),
        expected,
        "with nothing floating, Escape is the program's"
    );
}
