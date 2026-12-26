//! The shortcut editor must keep the keyboard in the right window, and
//! restoring a binding must respect shortcuts assigned to other actions.
use super::*;

fn open_shortcuts<'a>(
    cx: &'a mut TestAppContext,
    root: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let (view, cx) = settings_view(cx, root);
    cx.simulate_resize(design_window());
    click(cx, "settings.category.keys");
    redraw(cx);
    (view, cx)
}

#[gpui::test]
async fn restoring_a_changed_action_offers_to_locate_the_new_owner(cx: &mut TestAppContext) {
    let root = TempDir::new("shortcut-owner");
    let (view, cx) = open_shortcuts(cx, &root);
    let shortcut = cx.update(|_, app| {
        view.read(app)
            .keymap()
            .keystroke("nav.settings")
            .unwrap()
            .to_owned()
    });
    click(cx, "settings.keys.unbind.nav.settings");
    click(cx, "settings.keys.change.nav.hosts");
    press_key(cx, &shortcut);
    redraw(cx);
    click(cx, "settings.keys.changed");
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).settings_key_rows(app)),
        ["nav.hosts", "nav.settings"]
    );
    click(cx, "settings.keys.reset.nav.settings");
    assert!(cx.debug_bounds("keys.capture.error").is_some());
    click(cx, "keys.capture.owner");
    redraw(cx);
    cx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.capturing_for(), None);
        assert_eq!(v.keys_query(app), "nav.hosts");
        assert!(v.keymap().first_conflict().is_none());
        assert!(v.keymap().is_unbound("nav.settings"));
        assert_eq!(v.keymap().keystroke("nav.hosts"), Some(shortcut.as_str()));
    });
    click(cx, "settings.keys.reset.nav.hosts");
    assert!(cx.update(|_, app| view.read(app).keymap().is_default("nav.hosts")));
}

#[gpui::test]
async fn a_global_shortcut_reset_shows_hidden_changes_and_defaults_to_cancel(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new("shortcut-reset");
    let (view, cx) = open_shortcuts(cx, &root);
    click(cx, "settings.keys.unbind.nav.hosts");
    click(cx, "settings.keys.unbind.nav.settings");
    type_into(cx, "settings.keys.search", "nav.hosts");
    click(cx, "settings.keys.reset_all");
    redraw(cx);
    assert!(
        cx.debug_bounds("settings.keys.reset.row.nav.settings")
            .is_some()
    );
    assert!(
        cx.debug_bounds("settings.keys.reset.row.nav.hosts")
            .is_some()
    );
    tap(cx, "enter");
    redraw(cx);
    assert!(cx.debug_bounds("settings.keys.reset.confirm").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).keymap().custom_count()),
        2
    );
    click(cx, "settings.keys.reset_all");
    tap(cx, "right");
    tap(cx, "enter");
    redraw(cx);
    cx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.keymap().custom_count(), 0);
        assert!(v.keymap().first_conflict().is_none());
        assert_eq!(v.keys_query(app), "nav.hosts");
    });
}

#[gpui::test]
async fn fixed_shortcut_filters_recover_from_no_results_and_restart_at_change(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new("shortcut-filter");
    let (view, cx) = open_shortcuts(cx, &root);
    let first = bounds_of(cx, "settings.keys.search");
    press_key(cx, "end");
    redraw(cx);
    let last = cx.update(|_, app| *view.read(app).settings_key_rows(app).last().unwrap());
    let row = bounds_of(
        cx,
        Box::leak(format!("settings.keys.row.{last}").into_boxed_str()),
    );
    assert!(row.bottom() <= bounds_of(cx, "settings.scroll").bottom() + px(0.5));
    assert_eq!(bounds_of(cx, "settings.keys.search"), first);
    press_key(cx, "right");
    click(cx, "settings.keys.changed");
    redraw(cx);
    assert!(cx.debug_bounds("settings.keys.empty").is_some());
    click(cx, "settings.keys.clear");
    cx.simulate_input("terminal.copy");
    tap(cx, "enter");
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).capturing_for()),
        Some("terminal.copy")
    );
    press_key(cx, "escape");
    assert!(cx.update(|_, app| view.read(app).keymap().is_default("terminal.copy")));
}

#[gpui::test]
async fn shortcut_capture_does_not_intercept_a_different_window(cx: &mut TestAppContext) {
    let first = TempDir::new("shortcut-first-window");
    let other = TempDir::new("shortcut-other-window");
    let (view, vcx) = open_shortcuts(cx, &first);
    click(vcx, "settings.keys.change.nav.hosts");
    let (second, vcx) = open_shortcuts(cx, &other);
    press_key(vcx, "ctrl-alt-shift-9");
    type_into(vcx, "settings.keys.search", "terminal.copy");
    vcx.update(|_, app| {
        assert_eq!(view.read(app).capturing_for(), Some("nav.hosts"));
        assert!(view.read(app).keymap().is_default("nav.hosts"));
        assert_eq!(second.read(app).keys_query(app), "terminal.copy");
    });
}
