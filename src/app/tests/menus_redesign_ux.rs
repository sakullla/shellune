//! The session menu over a live shell.

use super::*;

/// Switches the window to `locale`.
fn speak(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, locale: Locale) {
    if cx.update(|_window, app| view.read(app).workspace().locale()) != locale {
        cx.dispatch_action(ToggleLanguage);
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn session_menu_keeps_typing_and_tab_navigation_out_of_the_live_shell(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    speak(&view, cx, Locale::English);
    let pane = cx.update(|_, app| view.read(app).pane_of(id).cloned().unwrap());
    cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    let before = typed(cx, &pane);
    // Quick connect starts in its address, keeps every key and hands the terminal back.
    click(cx, "header.primary");
    click(cx, "menu.quick");
    let focused = cx.update(|window, app| window.focused_bounds(app).unwrap());
    assert!(bounds_of(cx, "quick.address").contains(&focused.center()));
    type_here(cx, "ops@192.0.2.9");
    for key in ["tab", "tab", "tab", "enter"] {
        tap(cx, key);
    }
    assert!(cx.update(|_, app| view.read(app).picker_open_for_test()));
    for key in ["z", "down", "escape"] {
        tap(cx, key);
    }
    assert!(!cx.update(|_, app| view.read(app).picker_open_for_test()));
    assert!(cx.debug_bounds("quick.dialog").is_some());
    tap(cx, "escape");
    assert!(cx.debug_bounds("quick.dialog").is_none());
    assert!(cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)));
    assert_eq!(typed(cx, &pane), before);
    click(cx, "session.more");
    redraw(cx);
    let menu = bounds_of(cx, "session.more.menu");
    // Both are in the terminal's right-click menu, until the right button pastes.
    assert!(cx.debug_bounds("session.more.find").is_none());
    assert!(cx.debug_bounds("session.more.split").is_none());
    assert_inside_bounds(
        bounds_of(cx, "session.more.title"),
        menu,
        "session identity",
    );
    assert!(menu.bottom() <= bounds_of(cx, "session.more").top());
    for key in [
        "z",
        "shift-x",
        "backspace",
        "delete",
        "tab",
        "shift-tab",
        "f",
    ] {
        tap(cx, key);
    }
    redraw(cx);
    assert!(
        cx.debug_bounds("session.more.focus_mode.selected")
            .is_some()
    );
    assert_eq!(typed(cx, &pane), before);
    tap(cx, "enter");
    redraw(cx);
    assert!(cx.update(|_, app| view.read(app).focus_mode()));
    assert_eq!(typed(cx, &pane), before);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.toggle_focus_mode(window, cx);
            view.set_terminal_right_click(crate::app::terminal::TerminalRightClick::Paste, cx);
        })
    });
    redraw(cx);
    click(cx, "session.more");
    redraw(cx);
    assert!(cx.debug_bounds("session.more.split").is_some());
    click(cx, "session.more.find");
    redraw(cx);
    assert!(search_state_of(&pane, cx).open);
    tap(cx, "escape");
    assert!(!search_state_of(&pane, cx).open);
    assert_eq!(typed(cx, &pane), before);

    escape_gives_the_keyboard_back_to_what_had_it(cx, &view, &pane);
    assert_eq!(typed(cx, &pane), before);
}

/// The quick hosts, a tab's menu and a conversation's menu, each closed with
/// Escape: the keyboard is where it was, and nothing on the way reached the shell.
fn escape_gives_the_keyboard_back_to_what_had_it(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    pane: &Entity<TerminalPane>,
) {
    let holds = |cx: &mut VisualTestContext, handle: &gpui::FocusHandle| {
        cx.update(|window, _| handle.is_focused(window))
    };
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, app| window.focused(app).expect("something has the keyboard"))
    };
    let terminal = cx.update(|_, app| pane.read(app).focus_handle().clone());
    let wide = cx.update(|window, _| window.viewport_size());

    // Beside the terminal and, in a narrow window, over it.
    for window in [wide, size(px(720.0), px(480.0))] {
        cx.simulate_resize(window);
        cx.update(|window, _| window.focus(&terminal));
        redraw(cx);
        let quick = |cx: &mut VisualTestContext| {
            cx.update(|_, app| view.update(app, |view, cx| view.toggle_rail(cx)));
            redraw(cx);
            redraw(cx);
            let search = cx.update(|_, app| {
                let field = view.read(app).workbench_quick_search_for_test();
                field.read(app).focus_handle().clone()
            });
            assert!(holds(cx, &search), "{window:?}");
            press_key(cx, "down");
            press_key(cx, "escape");
            redraw(cx);
            redraw(cx);
            assert!(!holds(cx, &search), "{window:?}");
        };
        quick(cx);
        assert!(holds(cx, &terminal), "{window:?}");
        if window == wide {
            click(cx, "session.sidebar.ai");
            redraw(cx);
            let composer = focused(cx);
            assert_ne!(composer, terminal);
            quick(cx);
            assert!(holds(cx, &composer), "the composer had it");
            click(cx, "session.sidebar.ai");
            redraw(cx);
        }
    }
    cx.simulate_resize(wide);

    // A right press on a tab moves no focus: the page had it, not the search used before.
    click(cx, "nav.hosts");
    click(cx, "hosts.search");
    let page = cx.update(|_, app| {
        let view = view.read(app);
        view.destination_focus(Destination::Hosts).clone()
    });
    cx.update(|window, _| window.focus(&page));
    redraw(cx);
    right_click(cx, "session.tab.0");
    assert!(cx.update(|_, app| view.read(app).tab_menu_open()));
    press_key(cx, "x");
    press_key(cx, "escape");
    redraw(cx);
    assert!(!cx.update(|_, app| view.read(app).tab_menu_open()));
    assert!(holds(cx, &page), "the page had it");

    // A conversation's menu, by either button, over the search of the history.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let conversation = view.ai_conversation_id_for_test();
            let message = shellune_storage::AiHistoryMessage::new(
                shellune_storage::AiMessageRole::User,
                "disk",
                1,
            );
            view.ai_push_message_for_test(&conversation, message, cx);
        })
    });
    cx.dispatch_action(crate::app::keymap::GoToAi);
    redraw(cx);
    let search = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.history_search_field(cx)
                .read(cx)
                .focus_handle()
                .clone()
        })
    });
    cx.update(|window, _| window.focus(&search));
    redraw(cx);
    for opener in ["ai.sidebar.item.0", "ai.sidebar.item.0.more"] {
        if opener.ends_with("more") {
            click(cx, opener);
        } else {
            right_click(cx, opener);
        }
        redraw(cx);
        assert!(cx.debug_bounds("ai.sidebar.rename").is_some(), "{opener}");
        press_key(cx, "escape");
        redraw(cx);
        redraw(cx);
        assert!(cx.debug_bounds("ai.sidebar.rename").is_none(), "{opener}");
        assert!(holds(cx, &search), "{opener}");
    }
}
