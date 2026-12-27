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
}
