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
