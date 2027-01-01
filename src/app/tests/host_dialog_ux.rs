//! The connection dialog.

use super::*;
use crate::app::hosts::HostField;
use shellune_core::{LoginStep, MAX_LOGIN_STEPS, SendText, Trigger, TriggerAction};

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
    assert!(
        vcx.debug_bounds("hosts.editor.advanced.count").is_some(),
        "a saved host says how many optional settings it has"
    );
    click(vcx, "hosts.cancel");

    click(vcx, "hosts.new");
    assert!(vcx.debug_bounds("hosts.editor.tabs").is_none());
    click(vcx, "hosts.editor.tab.network");
    // Every choice of a setting stays inside its track and above the note under it, at
    // every text size and in the narrowest window.
    let window = vcx.update(|window, _| window.viewport_size());
    for (tab, track, choices) in [
        (
            "auth",
            "hosts.editor.x11",
            &["off", "restricted", "trusted"][..],
        ),
        (
            "network",
            "hosts.editor.connection",
            &["inherit", "off", "override"],
        ),
        (
            "network",
            "hosts.editor.auto_reconnect",
            &["inherit", "enabled", "disabled"],
        ),
        ("network", "hosts.editor.protocol", &["sftp", "scp"]),
        (
            "auth",
            "hosts.editor.security_profile",
            &["modern", "strict_pq", "legacy"],
        ),
    ] {
        for locale in [Locale::English, Locale::Chinese] {
            for zoom in crate::app::theme::Zoom::ALL {
                vcx.simulate_resize(size(px(720.0), px(480.0)));
                vcx.update(|_, app| {
                    view.update(app, |view, cx| {
                        view.workspace_mut_for_test().set_locale(locale);
                        view.set_zoom_for_test(zoom, cx);
                    })
                });
                click(vcx, &format!("hosts.editor.tab.{tab}"));
                redraw(vcx);
                let Some(around) = vcx.debug_bounds(track) else {
                    panic!("{track} is not on {tab}");
                };
                for choice in choices {
                    let choice = format!("{track}.{choice}");
                    let what = format!("{locale:?} {zoom:?}: {choice}");
                    assert_inside_bounds(bounds_of(vcx, &choice), around, &what);
                }
            }
        }
    }
    // At the roomiest spacing the smallest window still has a body to scroll and every
    // answer of the foot, and the columns of the form line up (90%–115% on 720×480,
    // 125%–150% on wide/4K viewports).
    click(vcx, "hosts.editor.advanced");
    for locale in [Locale::English, Locale::Chinese] {
        for zoom in crate::app::theme::Zoom::ALL {
            let target_size = if zoom.percent() > 115 {
                size(px(1600.0), px(960.0))
            } else {
                size(px(720.0), px(480.0))
            };
            vcx.simulate_resize(target_size);
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                    view.set_ui_density_for_test(crate::app::theme::UiDensity::Comfortable, cx);
                })
            });
            redraw(vcx);
            let what = format!("{locale:?} {zoom:?}");
            let window = vcx.update(|window, _| window.viewport_size());
            for button in [
                "hosts.editor.test",
                "hosts.cancel",
                "hosts.save",
                "hosts.save_connect",
            ] {
                assert_fits_inside(bounds_of(vcx, button), window, &format!("{what}: {button}"));
            }
            let body = bounds_of(vcx, "hosts.editor.body");
            assert!(body.size.height >= px(200.0), "{what}: {body:?}");
            let left = |vcx: &mut VisualTestContext, id: &str| bounds_of(vcx, id).left();
            let columns = left(vcx, "hosts.field.address") - left(vcx, "hosts.auth");
            assert!(columns.abs() <= px(1.0), "{what}: {columns:?}");
            let columns = left(vcx, "hosts.field.port") - left(vcx, "hosts.field.secret");
            assert!(columns.abs() <= px(1.0), "{what}: {columns:?}");
        }
    }
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(crate::app::theme::UiDensity::Auto, cx)
        })
    });
    click(vcx, "hosts.editor.tab.network");
    vcx.simulate_resize(window);
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::Chinese);
            view.set_zoom_for_test(crate::app::theme::Zoom::Regular, cx);
        })
    });
    redraw(vcx);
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
    // A user name is asked for, never guessed.
    click(vcx, "hosts.save");
    assert!(vcx.update(|_, app| view.read(app).host_field_invalid_for_test(HostField::User)));
    type_here(vcx, "ops");
    // `user@host:port` in the address fills the fields that are still blank.
    clear_field(vcx, "hosts.field.user", 3);
    clear_field(vcx, "hosts.field.address", "192.0.2.5".len());
    vcx.write_to_clipboard(ClipboardItem::new_string("ops@192.0.2.5:2222".to_owned()));
    press_key(vcx, "secondary-v");
    vcx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().expect("the draft");
        assert_eq!(draft.text(HostField::Address), "192.0.2.5");
        assert_eq!(draft.text(HostField::User), "ops");
        assert_eq!(draft.text(HostField::Port), "2222");
    });
    clear_field(vcx, "hosts.field.port", 4);
    type_here(vcx, "0");
    click(vcx, "hosts.editor.tab.automation");
    click(vcx, "hosts.save");
    assert!(vcx.update(|_, app| view.read(app).host_field_invalid_for_test(HostField::Port)));
    press_key(vcx, "end");
    press_key(vcx, "backspace");
    type_here(vcx, "2200");
    // A refused optional setting unfolds its page and takes the keyboard.
    click(vcx, "hosts.editor.tab.network");
    let body = "hosts.editor.body";
    scroll_wholly_into_view(vcx, body, "hosts.editor.connection.override");
    click(vcx, "hosts.editor.connection.override");
    let misses = "hosts.connection.keepalive-misses";
    scroll_wholly_into_view(vcx, body, misses);
    clear_field(vcx, misses, 2);
    type_here(vcx, "0");
    click(vcx, "hosts.editor.advanced");
    assert!(vcx.debug_bounds("hosts.editor.tabs").is_none());
    click(vcx, "hosts.save");
    assert_inside_bounds(
        bounds_of(vcx, misses),
        bounds_of(vcx, body),
        "refused optional setting",
    );
    press_key(vcx, "end");
    press_key(vcx, "backspace");
    type_here(vcx, "3");
    assert!(vcx.debug_bounds("hosts.message").is_none());
    // So does a refused trigger list, which has no field of its own.
    let trigger = Trigger::new("prompt", "$", TriggerAction::Notify).expect("a trigger");
    vcx.update(|_, app| {
        view.update(app, |view, _| {
            let draft = view.hosts_mut_for_test().draft_mut().expect("the draft");
            draft.set_triggers(vec![trigger.clone(), trigger.clone()]);
        });
    });
    refused_list_takes_the_keyboard(vcx, "hosts", "hosts.automation.list");
    vcx.update(|_, app| {
        view.update(app, |view, _| {
            let draft = view.hosts_mut_for_test().draft_mut().expect("the draft");
            draft.set_triggers(Vec::new());
        });
    });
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

    // The form of another protocol points at its login script the same way.
    click(vcx, "hosts.new");
    click(vcx, "connection.protocol.telnet");
    type_into(vcx, "connection.field.address", "192.0.2.6");
    let send = SendText::Text { text: "ops".into() };
    let step = LoginStep::new("login:", send, 5).expect("a step");
    vcx.update(|_, app| {
        view.update(app, |view, _| {
            let panel = view.hosts_mut_for_test();
            let draft = panel.protocol_draft_mut().expect("the draft");
            draft.set_login_script(vec![step; MAX_LOGIN_STEPS + 1]);
        });
    });
    refused_list_takes_the_keyboard(vcx, "connection", "connection.automation.script.list");
    assert_eq!(dir.store().load().unwrap().connections().len(), 0);
}

/// Saves the form of `prefix` with its Advanced part folded, and expects the automation
/// page to unfold with the keyboard on `list`, in sight.
fn refused_list_takes_the_keyboard(cx: &mut VisualTestContext, prefix: &str, list: &'static str) {
    let tabs: &'static str = format!("{prefix}.editor.tabs").leak();
    if cx.debug_bounds(tabs).is_some() {
        click(cx, &format!("{prefix}.editor.advanced"));
    }
    assert!(cx.debug_bounds(tabs).is_none());
    click(cx, &format!("{prefix}.save"));
    redraw(cx);
    bounds_of(cx, &format!("{prefix}.message"));
    let list = bounds_of(cx, list);
    let focused = cx.update(|window, app| window.focused_bounds(app).expect("focus"));
    assert_eq!(focused, list, "the refused list holds the keyboard");
    let body = bounds_of(cx, "hosts.editor.body");
    assert!(
        list.top() >= body.top() && list.top() < body.bottom(),
        "{list:?} starts outside {body:?}"
    );
}

#[gpui::test]
async fn host_notes_and_colour_save_and_show_in_list_tabs_and_hover(cx: &mut TestAppContext) {
    let dir = TempDir::new("host-notes-colour");
    let (view, vcx) = editor_window(cx, &dir, Locale::English);
    let id = vcx.update(|_, app| view.read(app).book().hosts()[0].id());

    click(vcx, "hosts.more.0");
    click(vcx, "host.menu.edit");
    click(vcx, "hosts.editor.advanced");
    assert!(vcx.debug_bounds("hosts.field.notes").is_some());
    assert!(vcx.debug_bounds("hosts.color").is_some());
    type_into(vcx, "hosts.field.notes", "Line one");
    press_key(vcx, "shift-enter");
    type_here(vcx, "Line two");
    click(vcx, "hosts.color.random");
    assert!(
        vcx.update(|_, app| view
            .read(app)
            .hosts_state()
            .draft()
            .and_then(|draft| draft.color()))
            .is_some(),
        "the random choice picks a colour"
    );
    click(vcx, "hosts.color.iris");
    assert!(vcx.debug_bounds("hosts.color.random").is_some());
    click(vcx, "hosts.editor.tab.network");
    click(vcx, "hosts.field.charset.gbk");
    click(vcx, "hosts.field.backspace.bs");
    click(vcx, "hosts.field.delete.del");
    click(vcx, "hosts.field.enter.crlf");
    scroll_wholly_into_view(vcx, "hosts.editor.body", "hosts.field.sftp_remote_dir");
    assert!(vcx.debug_bounds("hosts.group.sftp_dir").is_some());
    type_into(vcx, "hosts.field.sftp_remote_dir", "/srv/releases");
    // Host-level MCP/AI authorization is offered in the existing Advanced section,
    // defaults off and persists on the host record (R6).
    click(vcx, "hosts.editor.tab.auth");
    scroll_wholly_into_view(vcx, "hosts.editor.body", "hosts.group.mcp_access");
    assert!(vcx.debug_bounds("hosts.group.mcp_access").is_some());
    assert!(vcx.debug_bounds("hosts.editor.mcp_access.on").is_some());
    click(vcx, "hosts.editor.mcp_access.on");
    click(vcx, "hosts.save");
    vcx.run_until_parked();

    let saved = vcx
        .update(|_, app| view.read(app).book().host(id).cloned())
        .expect("the host stays saved");
    assert_eq!(saved.notes(), Some("Line one\nLine two"));
    assert_eq!(saved.color(), Some(shellune_core::TabAccent::Iris));
    assert_eq!(saved.charset(), Some("gbk"));
    assert_eq!(saved.backspace_mode(), Some("bs"));
    assert_eq!(saved.delete_mode(), Some("del"));
    assert_eq!(saved.enter_mode(), Some("crlf"));
    assert_eq!(saved.sftp_remote_dir(), Some("/srv/releases"));
    assert!(saved.allow_mcp());
    assert!(saved.needs_format_v3());
    let reloaded = HostStore::at(dir.path()).load().expect("reload hosts");
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::notes),
        Some("Line one\nLine two")
    );
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::color),
        Some(shellune_core::TabAccent::Iris)
    );
    assert_eq!(reloaded.host(id).and_then(HostConfig::charset), Some("gbk"));
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::backspace_mode),
        Some("bs")
    );
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::delete_mode),
        Some("del")
    );
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::enter_mode),
        Some("crlf")
    );
    assert_eq!(
        reloaded.host(id).and_then(HostConfig::sftp_remote_dir),
        Some("/srv/releases")
    );
    assert!(
        reloaded.host(id).is_some_and(HostConfig::allow_mcp),
        "MCP authorization survives a reload"
    );

    redraw(vcx);
    assert!(
        vcx.debug_bounds("hosts.color.0").is_some(),
        "the list row renders the chosen colour"
    );
    let tooltip = vcx
        .update(|_, app| view.read(app).host_row_tooltip_for_test(id))
        .expect("the row has a tooltip");
    assert!(
        tooltip.contains("Line one\nLine two"),
        "hovering the row shows the full notes: {tooltip:?}"
    );

    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_remote_duplicate(&saved, false, cx);
        });
    });
    vcx.run_until_parked();
    let session = vcx
        .update(|_, app| view.read(app).open_tabs().last().copied())
        .expect("a tab opened");
    let policy = vcx.update(|_, app| {
        view.read(app)
            .pane_of(session)
            .map(|pane| pane.read(app).input_policy())
    });
    if let Some(policy) = policy {
        assert_eq!(policy.charset, shellune_terminal::TerminalCharset::Gbk);
        assert_eq!(policy.backspace, shellune_terminal::BackspaceMode::Bs);
        assert_eq!(policy.delete, shellune_terminal::DeleteMode::Del);
        assert_eq!(policy.enter, shellune_terminal::EnterMode::CrLf);
    }
    let accent = vcx.update(|_, app| {
        let view = view.read(app);
        let tab = view.workspace().tab_of_session(session).expect("tab id");
        view.workspace().tab_accent(tab)
    });
    assert_eq!(
        accent,
        Some(shellune_core::TabAccent::Iris),
        "the host colour tints its tab"
    );
    let tab_tip = vcx.update(|_, app| view.read(app).tab_tooltip_for_test(session));
    assert!(
        tab_tip.contains("Line one\nLine two"),
        "the tab tooltip keeps the full notes: {tab_tip:?}"
    );

    // Changing a saved host colour re-tints its already-open tab (R1).
    click(vcx, "nav.hosts");
    click(vcx, "hosts.more.0");
    click(vcx, "host.menu.edit");
    click(vcx, "hosts.editor.advanced");
    click(vcx, "hosts.color.teal");
    click(vcx, "hosts.save");
    vcx.run_until_parked();
    let accent = vcx.update(|_, app| {
        let view = view.read(app);
        let tab = view.workspace().tab_of_session(session).expect("tab id");
        view.workspace().tab_accent(tab)
    });
    assert_eq!(
        accent,
        Some(shellune_core::TabAccent::Teal),
        "an open tab follows the host's new colour"
    );
}
