//! Host editor and import workflows at the default desktop size.

use super::*;
use crate::app::hosts::HostField;
use shellune_core::{AuthMethodKind, ProtocolKind};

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
async fn every_protocol_keeps_sections_and_actions_outside_the_scrolling_form(
    cx: &mut TestAppContext,
) {
    for locale in Locale::ALL {
        let dir = TempDir::new("host-editor-sections");
        let (view, vcx) = editor_window(cx, &dir, locale);
        click(vcx, "hosts.new");
        assert!(
            vcx.debug_bounds("hosts.editor.tab.automation.count")
                .is_none()
        );
        for (protocol, option, tab) in [
            (
                ProtocolKind::Ssh,
                "connection.protocol.ssh",
                "hosts.editor.tab.auth",
            ),
            (
                ProtocolKind::Rdp,
                "connection.protocol.rdp",
                "connection.editor.tab.options",
            ),
            (
                ProtocolKind::Vnc,
                "connection.protocol.vnc",
                "connection.editor.tab.network",
            ),
            (
                ProtocolKind::Serial,
                "connection.protocol.serial",
                "connection.editor.tab.options",
            ),
            (
                ProtocolKind::Telnet,
                "connection.protocol.telnet",
                "connection.editor.tab.automation",
            ),
        ] {
            click(vcx, option);
            vcx.update(|_, app| {
                let hosts = view.read(app).hosts_state();
                let actual = hosts
                    .protocol_draft()
                    .map_or(ProtocolKind::Ssh, |d| d.protocol());
                assert_eq!(actual, protocol);
            });
            click(vcx, tab);
            let dialog = bounds_of(vcx, "hosts.editor");
            let body = bounds_of(vcx, "hosts.editor.body");
            assert_fits_inside(dialog, design_window(), "host editor");
            let chooser = bounds_of(vcx, "connection.protocol");
            assert_inside_bounds(chooser, dialog, "protocol chooser");
            assert_inside_bounds(bounds_of(vcx, option), chooser, option);
            let (tabs, footer, actions) = if protocol == ProtocolKind::Ssh {
                (
                    "hosts.editor.tabs",
                    "hosts.editor.footer",
                    [
                        "hosts.editor.test",
                        "hosts.cancel",
                        "hosts.save",
                        "hosts.save_connect",
                    ],
                )
            } else {
                (
                    "connection.editor.tabs",
                    "connection.editor.footer",
                    [
                        "connection.editor.test",
                        "connection.cancel",
                        "connection.save",
                        "connection.save_connect",
                    ],
                )
            };
            let footer = bounds_of(vcx, footer);
            let sections = bounds_of(vcx, tabs);
            assert_inside_bounds(sections, dialog, tabs);
            assert_inside_bounds(bounds_of(vcx, tab), sections, tab);
            assert_inside_bounds(footer, dialog, "actions");
            assert!(chooser.bottom() <= sections.top() + px(0.5));
            assert!(sections.bottom() <= body.top() + px(0.5));
            assert!(body.bottom() <= footer.top() + px(0.5));
            let mut previous = None;
            for selector in actions {
                let action = bounds_of(vcx, selector);
                assert_inside_bounds(action, footer, selector);
                if let Some(prev) = previous {
                    assert!(
                        prev <= action.left() + px(0.5),
                        "{selector} overlaps its neighbor"
                    );
                }
                previous = Some(action.right());
            }
            if protocol == ProtocolKind::Ssh {
                scroll_into_view(vcx, "hosts.editor.body", "hosts.editor.agent_forward.on");
                assert_eq!(bounds_of(vcx, tabs), sections);
                assert_eq!(bounds_of(vcx, "hosts.editor.footer"), footer);
            }
        }
        close_test_windows(cx);
    }
}

#[gpui::test]
async fn browsing_protocols_and_authentication_preserves_the_draft_until_confirmed(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-editor-keyboard");
    let (view, vcx) = editor_window(cx, &dir, Locale::English);
    click(vcx, "hosts.new");
    clear_field(vcx, "hosts.field.port", 2);
    type_here(vcx, "2222");
    click(vcx, "connection.protocol.ssh");
    click(vcx, "hosts.field.address");
    press_key(vcx, "shift-tab");
    press_key(vcx, "shift-tab");
    press_key(vcx, "right");
    vcx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().expect("still SSH");
        assert_eq!(draft.text(HostField::Port), "2222");
    });
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("connection.field.domain").is_some());
    click(vcx, "connection.protocol.ssh");
    click(vcx, "hosts.field.address");
    press_key(vcx, "shift-tab");
    press_key(vcx, "right");
    assert!(vcx.debug_bounds("hosts.group.auth").is_some());
    press_key(vcx, "tab");
    press_key(vcx, "right");
    press_key(vcx, "right");
    let auth = |vcx: &mut VisualTestContext| {
        vcx.update(|_, app| view.read(app).hosts_state().draft().unwrap().auth())
    };
    assert_eq!(auth(vcx), AuthMethodKind::Auto);
    press_key(vcx, "enter");
    assert_eq!(auth(vcx), AuthMethodKind::KeyFile);
    press_key(vcx, "tab");
    press_key(vcx, "tab");
    press_key(vcx, "space");
    assert_eq!(auth(vcx), AuthMethodKind::EncryptedKeyFile);
    press_key(vcx, "tab");
    type_here(vcx, "test-only");
    vcx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().unwrap();
        assert_eq!(draft.text(HostField::Secret), "test-only");
    });
    click(vcx, "hosts.auth.remote.method.key");
    assert_eq!(auth(vcx), AuthMethodKind::EncryptedKeyFile);
    assert_eq!(dir.store().load().unwrap().hosts().len(), 1);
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

#[gpui::test]
async fn filtering_an_import_keeps_hidden_choices_visible_in_the_total(cx: &mut TestAppContext) {
    for locale in Locale::ALL {
        let dir = TempDir::new("host-import-search");
        let (view, vcx) = editor_window(cx, &dir, locale);
        let source = dir.path().join("production-ssh-config");
        let original = "Host one\n  HostName one.example\n  User ops\n\
                        Host two\n  HostName two.example\n  User ops\n\
                        Host three\n  HostName three.example\n  User ops\n";
        std::fs::write(&source, original).unwrap();
        vcx.update(|_, app| {
            view.update(app, |view, cx| {
                view.open_import_for_test(&source.display().to_string(), cx)
            });
        });
        vcx.run_until_parked();
        click(vcx, "hosts.import.preview");
        let dialog = bounds_of(vcx, "hosts.import.dialog");
        let body = bounds_of(vcx, "hosts.import.dialog.body");
        assert_fits_inside(dialog, design_window(), "SSH import");
        for id in [
            "hosts.import.sources",
            "hosts.import.path",
            "hosts.import.source",
            "hosts.import.count.ready",
            "hosts.import.search",
            "hosts.import.row.0",
        ] {
            assert_inside_bounds(bounds_of(vcx, id), body, id);
        }
        assert!(
            bounds_of(vcx, "hosts.import.source").right()
                <= bounds_of(vcx, "hosts.import.counts").left()
        );
        assert_eq!(ssh_choices(&view, vcx), [true, true, true]);
        click(vcx, "hosts.import.check.1");
        type_into(vcx, "hosts.import.search.field", "three");
        assert_inside_bounds(
            bounds_of(vcx, "hosts.import.hidden"),
            bounds_of(vcx, "hosts.import.actions"),
            "selected outside the filter",
        );
        click(vcx, "hosts.import.check.2");
        assert_eq!(ssh_choices(&view, vcx), [true, false, false]);
        type_into(vcx, "hosts.import.search.field", "-absent");
        assert!(vcx.debug_bounds("hosts.import.search.empty").is_some());
        click(vcx, "hosts.import.search.clear");
        assert_eq!(ssh_choices(&view, vcx), [true, false, false]);
        assert!(vcx.update(|_, app| view.read(app).import_state().search().is_empty()));
        type_here(vcx, "two");
        assert_eq!(
            vcx.update(|_, app| view.read(app).import_state().matching().len()),
            1
        );
        press_key(vcx, "tab");
        press_key(vcx, "space");
        assert_eq!(ssh_choices(&view, vcx), [true, true, false]);
        click(vcx, "hosts.import.apply");
        assert_eq!(dir.store().load().unwrap().hosts().len(), 3);
        assert_eq!(std::fs::read_to_string(source).unwrap(), original);
        close_test_windows(cx);
    }
}

#[gpui::test]
async fn the_import_keyboard_reaches_long_csv_rows_and_changing_paths_invalidates_the_review(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-import-keyboard");
    let (view, vcx) = editor_window(cx, &dir, Locale::English);
    let csv = dir.path().join("sessions.csv");
    let mut contents = "name,host,user\n".to_owned();
    for index in 0..36 {
        contents.push_str(&format!("lab-{index},node-{index}.example,ops\n"));
    }
    std::fs::write(&csv, &contents).unwrap();
    vcx.update(|_, app| view.update(app, |view, cx| view.open_import_for_test("", cx)));
    vcx.run_until_parked();
    press_key(vcx, "end");
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("hosts.import.csv").is_some());
    press_key(vcx, "tab");
    type_here(vcx, &csv.display().to_string());
    press_key(vcx, "enter");
    assert_eq!(review_rows(&view, vcx).len(), 36);
    let footer = bounds_of(vcx, "hosts.import.actions");
    press_key(vcx, "tab"); // Copy template
    press_key(vcx, "tab"); // Search
    press_key(vcx, "tab"); // Review rows
    press_key(vcx, "end");
    redraw(vcx);
    let body = bounds_of(vcx, "hosts.import.dialog.body");
    assert_inside_bounds(bounds_of(vcx, "hosts.import.row.35"), body, "last CSV row");
    assert_eq!(bounds_of(vcx, "hosts.import.actions"), footer);
    press_key(vcx, "space");
    assert!(!review_rows(&view, vcx)[35].3);
    press_key(vcx, "shift-tab");
    redraw(vcx);
    assert_inside_bounds(
        bounds_of(vcx, "hosts.import.search.field"),
        body,
        "filter after leaving the last row",
    );
    type_here(vcx, "no-such-session");
    click(vcx, "hosts.import.search.clear");
    assert!(!review_rows(&view, vcx)[35].3);
    click(vcx, "hosts.import.path");
    press_key(vcx, "end");
    type_here(vcx, ".missing");
    assert!(!vcx.update(|_, app| view.read(app).import_state().keeps_preview()));
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("hosts.import.error").is_some());
    click(vcx, "hosts.import.source.ssh");
    assert!(vcx.update(|_, app| {
        let panel = view.read(app).import_state();
        !panel.keeps_preview() && panel.error().is_none() && panel.search().is_empty()
    }));
    assert_eq!(dir.store().load().unwrap().hosts().len(), 1);
    assert_eq!(std::fs::read_to_string(csv).unwrap(), contents);
}

#[gpui::test]
async fn browsing_sensitive_host_options_requires_an_explicit_choice_and_discard_is_safe(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-editor-switches");
    let (view, vcx) = editor_window(cx, &dir, Locale::English);
    let original = std::fs::read(dir.file()).unwrap();
    click(vcx, "hosts.more.0");
    click(vcx, "host.menu.edit");
    click(vcx, "hosts.editor.tab.auth");
    let state = |vcx: &mut VisualTestContext| {
        vcx.update(|_, app| {
            let draft = view.read(app).hosts_state().draft().unwrap();
            (draft.forward_agent(), draft.x11())
        })
    };
    scroll_into_view(vcx, "hosts.editor.body", "hosts.editor.agent_forward.off");
    click(vcx, "hosts.editor.agent_forward.off");
    press_key(vcx, "right");
    assert_eq!(state(vcx), (false, X11Forwarding::Off));
    press_key(vcx, "enter");
    assert_eq!(state(vcx), (true, X11Forwarding::Off));
    assert!(
        vcx.debug_bounds("hosts.editor.agent_forward.warning")
            .is_some()
    );
    press_key(vcx, "tab");
    press_key(vcx, "end");
    assert_eq!(state(vcx), (true, X11Forwarding::Off));
    press_key(vcx, "space");
    assert_eq!(state(vcx), (true, X11Forwarding::Trusted));
    assert!(vcx.debug_bounds("hosts.editor.x11.warning").is_some());
    scroll_wholly_into_view(vcx, "hosts.editor.body", "hosts.editor.x11.warning");
    press_key(vcx, "tab"); // Default footer action is Save.
    press_key(vcx, "left");
    press_key(vcx, "enter");
    assert!(vcx.debug_bounds("hosts.discard.confirm").is_some());
    press_key(vcx, "right");
    press_key(vcx, "enter");
    assert!(!vcx.update(|_, app| view.read(app).hosts_state().is_editing()));
    assert_eq!(std::fs::read(dir.file()).unwrap(), original);
}
