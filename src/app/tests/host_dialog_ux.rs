//! The connection dialog.

use super::*;
use crate::app::hosts::HostField;

fn editor_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    locale: Locale,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    seed(
        &dir.store(),
        vec![stored_host("web", "192.0.2.1", 22, "ops", Some("Prod"))],
    );
    let (view, vcx) = hosts_view_with_trust(cx, dir);
    vcx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| view.set_capture_locale(locale, cx));
    });
    vcx.run_until_parked();
    redraw(vcx);
    (view, vcx)
}

#[gpui::test]
async fn invalid_test_and_save_focus_the_problem_and_escape_keeps_a_draft_by_default(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-editor-recovery");
    let (view, vcx) = editor_window(cx, &dir, Locale::Chinese);
    click(vcx, "hosts.more.0");
    click(vcx, "host.menu.edit");
    assert!(vcx.debug_bounds("connection.protocol").is_none());
    click(vcx, "hosts.auth.summary");
    assert!(vcx.debug_bounds("hosts.group.auth").is_some());
    click(vcx, "hosts.cancel");

    click(vcx, "hosts.new");
    type_into(vcx, "hosts.field.user", "ops");
    click(vcx, "hosts.editor.tab.network");
    // No address is supplied, so validation must stop before any network operation.
    click(vcx, "hosts.editor.test");
    assert!(vcx.debug_bounds("hosts.editor.test.result").is_none());
    assert!(vcx.debug_bounds("hosts.message").is_some());
    assert_inside_bounds(
        bounds_of(vcx, "hosts.field.address"),
        bounds_of(vcx, "hosts.editor.body"),
        "invalid address",
    );
    type_here(vcx, "192.0.2.5");
    assert!(vcx.debug_bounds("hosts.message").is_none());
    clear_field(vcx, "hosts.field.port", 2);
    type_here(vcx, "0");
    click(vcx, "hosts.editor.tab.automation");
    click(vcx, "hosts.save");
    assert!(vcx.update(|_, app| view.read(app).host_field_invalid_for_test(HostField::Port)));
    press_key(vcx, "end");
    press_key(vcx, "backspace");
    type_here(vcx, "2200");
    press_key(vcx, "escape");
    assert!(vcx.debug_bounds("hosts.discard.confirm").is_some());
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("hosts.discard.confirm").is_none());
    vcx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().expect("kept draft");
        assert_eq!(draft.text(HostField::Address), "192.0.2.5");
        assert_eq!(draft.text(HostField::Port), "2200");
    });
    press_key(vcx, "escape");
    press_key(vcx, "tab");
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("hosts.editor").is_none());
    assert_eq!(dir.store().load().unwrap().hosts().len(), 1);
}
