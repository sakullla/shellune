//! User-visible vault safety, navigation, and layout at desktop dimensions.
use super::*;
use shellune_storage::{KdfParams, MemorySecrets, UnsealSource, VaultStore};

fn open_password<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let (view, cx) = vault_window(cx, dir, secrets);
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    click(cx, "settings.category.security");
    click(cx, "security.credential.0");
    for selector in ["security.detail.action.0", "security.detail.action.2"] {
        assert_inside_bounds(
            bounds_of(cx, selector),
            bounds_of(cx, "settings.scroll"),
            selector,
        );
    }
    (view, cx)
}

#[gpui::test]
async fn vault_delete_requires_a_new_review_after_another_window_binds_a_host(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-confirm-binding");
    let secrets = Arc::new(MemorySecrets::new());
    let id = seed_vault_password(&dir, &secrets, "Operations", "fixture");
    let (view, cx) = open_password(cx, &dir, &secrets);
    click(cx, "security.detail.action.2");
    assert!(cx.debug_bounds("security.delete.identity").is_some());
    assert!(cx.debug_bounds("security.delete.connections").is_none());

    let hosts = (0..60)
        .map(|i| {
            let mut host = stored_host(
                &format!("deployment-{i}"),
                &format!("web-{i}.example.com"),
                22,
                "deploy",
                None,
            );
            host.set_auth(Some(shellune_core::AuthMethodKind::Password));
            host.set_credential_id(Some(id));
            host
        })
        .collect();
    seed(&dir.store(), hosts);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        })
    });
    cx.run_until_parked();
    click(cx, "security.dialog.submit");
    assert!(cx.debug_bounds("security.dialog.refusal").is_some());
    assert!(cx.debug_bounds("security.delete.row.0").is_some());
    assert!(cx.debug_bounds("security.delete.row.59").is_none());
    assert_fits_inside(
        bounds_of(cx, "security.dialog.submit"),
        size(px(1120.0), px(720.0)),
        "review after changes",
    );
    cx.update(|_, app| {
        let current = view.read(app);
        assert!(
            current
                .book()
                .hosts()
                .iter()
                .all(|host| host.credential_id() == Some(id))
        );
        assert_eq!(current.security_credentials_for_test().len(), 1);
    });
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    cx.update(|_, app| {
        let current = view.read(app);
        assert!(current.security_credentials_for_test().is_empty());
        assert_eq!(current.book().hosts().len(), 60);
        assert!(
            current
                .book()
                .hosts()
                .iter()
                .all(|host| host.credential_id().is_none())
        );
    });
}

#[gpui::test]
async fn vault_delete_rechecks_the_record_reopened_by_the_worker(cx: &mut TestAppContext) {
    let dir = TempDir::new("vault-confirm-revision");
    let secrets = Arc::new(MemorySecrets::new());
    let id = seed_vault_password(&dir, &secrets, "Original", "fixture");
    let (view, cx) = open_password(cx, &dir, &secrets);
    click(cx, "security.detail.action.2");
    let store = VaultStore::at(dir.path());
    let read = || {
        store
            .open(&UnsealSource::LocalMachine, secrets.as_ref())
            .unwrap()
    };
    let mut updated = read();
    let meta = updated
        .credential(id)
        .unwrap()
        .meta()
        .revised("Renamed", None, "second");
    updated.update_credential(meta).unwrap();
    store
        .save_records(
            &updated,
            &[],
            &[UnsealSource::LocalMachine],
            KdfParams::new(8, 1, 1).unwrap(),
            secrets.as_ref(),
        )
        .unwrap();
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.dialog.refusal").is_some());
    assert_eq!(read().credential(id).unwrap().meta().name(), "Renamed");
    click(cx, "security.dialog.cancel");
    assert!(!cx.update(|_, app| view.read(app).security_busy_for_test()));
}

#[gpui::test]
async fn vault_lists_a_script_and_proxy_once_without_offering_to_unbind_the_wrong_sign_in(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-script-proxy");
    let secrets = Arc::new(MemorySecrets::new());
    let id = seed_vault_password(&dir, &secrets, "Operations", "fixture");
    let mut host = stored_host("Jump target", "app.example.com", 22, "deploy", None);
    let proxy = shellune_core::ProxyConfig::new(
        shellune_core::ProxyKind::HttpConnect,
        "proxy.example.com",
        3128,
    )
    .unwrap()
    .with_sign_in("ops", Some(id))
    .unwrap();
    host.set_proxy(Some(proxy)).unwrap();
    host.set_login_script(vec![
        vault_step("Password:", id),
        vault_step("Confirm:", id),
    ])
    .unwrap();
    seed(&dir.store(), vec![host]);
    let (view, cx) = open_password(cx, &dir, &secrets);
    assert!(cx.debug_bounds("security.detail.usage.0").is_some());
    assert!(cx.debug_bounds("security.detail.edit-host.0").is_some());
    assert!(cx.debug_bounds("security.detail.unbind.0").is_none());
    click(cx, "security.detail.action.2");
    assert!(cx.debug_bounds("security.delete.row.0").is_some());
    assert!(cx.debug_bounds("security.delete.row.1").is_none());
    click(cx, "security.dialog.cancel");
    choose_vault_filter(cx, "unused");
    assert!(cx.debug_bounds("security.unused.empty").is_some());
    click(cx, "security.reset");
    type_into(cx, "security.search", "jump target");
    assert!(cx.debug_bounds("security.credential.0").is_some());
    cx.update(|_, app| {
        let host = &view.read(app).book().hosts()[0];
        assert_eq!(host.login_script().len(), 2);
        assert_eq!(host.proxy().unwrap().credential_id(), Some(id));
    });
}

#[gpui::test]
async fn vault_generator_rejects_bad_lengths_and_respects_the_last_enabled_class(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-length");
    let (view, cx) = security_view(cx, &dir);
    let desktop = size(px(1120.0), px(720.0));
    cx.simulate_resize(desktop);
    click(cx, "security.action.new-password");
    type_into(cx, "security.dialog.name", "Build");
    type_into(cx, "security.dialog.secret", "keep-me");
    let input = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .security_password_input_for_test(app)
                .unwrap()
        })
    };
    clear_field(cx, "security.dialog.length", 2);
    for invalid in ["abc", "7", "129"] {
        cx.simulate_input(invalid);
        cx.run_until_parked();
        click(cx, "security.dialog.generate.password");
        assert_eq!(input(cx), "keep-me");
        assert!(cx.debug_bounds("security.dialog.refusal").is_some());
        assert_fits_inside(bounds_of(cx, "security.dialog.submit"), desktop, "save");
    }
    cx.simulate_input("32");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.dialog.refusal").is_none());
    for choice in [
        "security.dialog.charset.0",
        "security.dialog.charset.2",
        "security.dialog.charset.1",
    ] {
        click(cx, choice);
    }
    click(cx, "security.dialog.length");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let generated = input(cx);
    assert_eq!(generated.len(), 32);
    assert!(generated.chars().all(|ch| ch.is_ascii_digit()));
    assert!(cx.debug_bounds("security.dialog.strength").is_some());
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    cx.update(|_, app| {
        let view = view.read(app);
        let id = view.security_credentials_for_test()[0].0;
        assert_eq!(
            view.security_credential_password_for_test(id),
            Some(generated)
        );
    });
}

#[gpui::test]
async fn vault_import_preserves_a_paste_and_drops_late_results_after_reopening(
    cx: &mut TestAppContext,
) {
    use crate::app::view::security::SecurityAction;
    let dir = TempDir::new("vault-import-result");
    let path = dir.path().join("id_fixture");
    std::fs::write(&path, "example incoming file").unwrap();
    let (view, cx) = security_view(cx, &dir);
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    click(cx, "security.action.import");
    assert!(bounds_of(cx, "security.dialog.pem").size.height > px(96.0));
    let text = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).security_dialog_pem_for_test(app).unwrap())
    };
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.security_load_import_file(&path, cx);
            view.security_fill_import_for_test("user pasted", "", "User", cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(text(cx), "user pasted");
    assert!(cx.debug_bounds("security.dialog.refusal").is_some());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.security_load_import_file(&path, cx);
            view.security_close_dialog(cx);
            view.security_start(SecurityAction::Import, cx);
        })
    });
    cx.run_until_parked();
    assert!(text(cx).is_empty());
    assert!(cx.debug_bounds("security.dialog.refusal").is_none());
    std::fs::write(&path, "  \n").unwrap();
    cx.update(|_, app| view.update(app, |view, cx| view.security_load_import_file(&path, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.dialog.refusal").is_some());
    assert!(text(cx).is_empty());
}

#[gpui::test]
async fn vault_import_composition_keeps_enter_and_escape_inside_the_editor(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("vault-import-ime");
    let (view, cx) = security_view(cx, &dir);
    click(cx, "security.action.import");
    let field = cx.update(|window, app| {
        let field = view.read(app).security_pem_area_for_test().unwrap();
        field.update(app, |area, cx| {
            area.replace_and_mark_text_in_range(None, "mi", None, window, cx);
        });
        field
    });
    cx.run_until_parked();
    for key in ["secondary-enter", "escape"] {
        press_key(cx, key);
        assert!(cx.debug_bounds("security.dialog.import").is_some());
        assert!(cx.debug_bounds("security.dialog.refusal").is_none());
    }
    cx.update(|window, app| field.update(app, |area, cx| area.unmark_text(window, cx)));
    cx.run_until_parked();
    press_key(cx, "escape");
    assert!(cx.debug_bounds("security.dialog.import").is_none());
}

#[gpui::test]
async fn vault_ignores_verified_reveals_and_copies_after_closing_the_record(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-stale-display");
    let secrets = Arc::new(MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = open_password(cx, &dir, &secrets);
    let auth = Arc::new(
        shellune_storage::ScriptedAuthenticator::new(
            shellune_storage::BiometricCapability::Biometrics,
        )
        .script([Ok(()), Ok(())]),
    );
    cx.update(|_, app| {
        app.write_to_clipboard(ClipboardItem::new_string("unchanged".to_owned()));
        view.update(app, |view, cx| {
            view.security_lock_settings_for_test(
                shellune_storage::LockPolicy::EverySensitiveOperation,
                cx,
            );
            view.security_set_authenticator_for_test(auth.clone());
        });
    });
    for action in ["security.detail.reveal", "security.detail.copy.password"] {
        cx.update(|_, app| view.update(app, |view, _| view.security_hold_verify_for_test(true)));
        click(cx, action);
        cx.run_until_parked();
        assert!(cx.update(|_, app| view.read(app).security_verifying()));
        click(cx, "security.detail.close");
        assert!(cx.debug_bounds("security.detail").is_none());
        click(cx, "security.credential.0");
        cx.update(|_, app| view.update(app, |view, cx| view.security_release_verify_for_test(cx)));
        cx.run_until_parked();
        assert!(!cx.update(|_, app| view.read(app).security_password_shown_for_test()));
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("unchanged")
        );
    }
    assert_eq!(auth.verify_calls(), 2);
}

#[gpui::test]
async fn vault_lock_dismisses_and_clears_an_in_progress_import_across_windows(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-lock-clears-import");
    let secrets = Arc::new(MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = open_password(cx, &dir, &secrets);
    click(cx, "security.action.import");
    let area = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.security_fill_import_for_test(
                "sensitive test draft",
                "test passphrase",
                "Deploy",
                cx,
            );
            view.security_pem_area_for_test().unwrap()
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::VaultLocked, cx)
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|_, app| area.read(app).text().is_empty()));
    assert!(cx.debug_bounds("security.dialog.import").is_none());
    assert!(cx.debug_bounds("security.detail").is_none());
    assert!(cx.debug_bounds("security.locked").is_some());
}

#[gpui::test]
async fn vault_partial_rotation_keeps_unselected_connections_and_their_key(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-partial-rotate");
    let (view, cx) = security_view(cx, &dir);
    let (old, _, _) = generate_key_on_page(&view, cx, "Deployment");
    let hosts: Vec<_> = (0..64)
        .map(|i| {
            let mut host = stored_host(
                &format!("server-{i:02}"),
                &format!("machine-{i}.example.com"),
                22,
                "deploy",
                None,
            );
            host.set_auth(Some(shellune_core::AuthMethodKind::ManagedKey));
            host.set_managed_key_id(Some(old));
            host
        })
        .collect();
    let first = hosts[0].id();
    seed(&dir.store(), hosts);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        })
    });
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.run_until_parked();
    click(cx, "security.key.0");
    click(cx, "security.detail.action.1");
    assert!(
        cx.debug_bounds("security.dialog.rotate.host.server-63")
            .is_none()
    );
    assert_inside_bounds(
        bounds_of(cx, "security.dialog.rotate.host.server-00"),
        bounds_of(cx, "security.dialog.rotate.list"),
        "first rotation target",
    );
    click(cx, "security.dialog.rotate.retire");
    click(cx, "security.dialog.rotate.toggle-all");
    click(cx, "security.dialog.rotate.host.server-00");
    click(cx, "security.dialog.rotate.retire");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.rotation.blocked").is_some());
    click(cx, "security.rotation.copy");
    assert!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
            .is_some_and(|text| !text.is_empty())
    );
    click(cx, "security.rotation.retire-old");
    cx.run_until_parked();
    cx.update(|_, app| {
        let view = view.read(app);
        assert_eq!(view.security_keys_for_test().len(), 2);
        assert_eq!(view.book().hosts().len(), 64);
        for host in view.book().hosts() {
            assert!(host.managed_key_id().is_some());
            assert_eq!(host.managed_key_id() == Some(old), host.id() != first);
        }
    });
}

/// The home vault with one shared password ("Prod login") and one unused key.
fn home_vault<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    seed_vault(dir, secrets);
    let (view, cx) = vault_window(cx, dir, secrets);
    // As the application starts: Escape and the shortcuts are actions, answered before
    // any key listener.
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    click(cx, "nav.hosts");
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    click(cx, "hosts.view.vault");
    click(cx, "security.action.generate");
    cx.simulate_input("Unused deploy key");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    hover(cx, "header.title");
    (view, cx)
}

fn copied(cx: &mut VisualTestContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui::test]
async fn the_vault_is_filtered_and_its_rows_commanded_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("vault-quiet-commands");
    let secrets = Arc::new(MemorySecrets::new());
    let (view, cx) = home_vault(cx, &dir, &secrets);
    for quiet in ["security.key.actions.0", "security.credential.actions.0"] {
        assert!(
            cx.debug_bounds(Box::leak(format!("{quiet}.hidden").into_boxed_str()))
                .is_some(),
            "{quiet}"
        );
    }
    let place = bounds_of(cx, "security.credential.copy-password.0");

    // The row under the keyboard's cursor shows its commands, and nothing moves.
    click(cx, "security.search");
    press_key(cx, "tab");
    assert!(cx.debug_bounds("security.key.actions.0.shown").is_some());
    press_key(cx, "down");
    assert!(cx.debug_bounds("security.key.actions.0.hidden").is_some());
    assert!(
        cx.debug_bounds("security.credential.actions.0.shown")
            .is_some()
    );
    assert_eq!(bounds_of(cx, "security.credential.copy-password.0"), place);

    // Tab walks them in order: username, password, edit, menu.
    press_key(cx, "tab");
    tap(cx, "enter");
    assert_eq!(copied(cx).as_deref(), Some("deploy"));
    press_key(cx, "tab");
    tap(cx, "space");
    assert_eq!(copied(cx).as_deref(), Some("shared-secret-value"));
    assert!(
        !cx.update(|_, app| view.read(app).security_detail_open_for_test()),
        "a command does not open its row"
    );
    press_key(cx, "tab");
    tap(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).security_dialog_open()));
    click(cx, "security.dialog.cancel");
    cx.update(|window, app| {
        view.update(app, |view, _| view.security_focus_list_handle(window));
    });
    cx.simulate_keystrokes("tab tab tab tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("security.menu.delete").is_some());
    press_key(cx, "escape");
    assert!(cx.debug_bounds("security.menu.delete").is_none());

    // After the menu button come the filter and the search; Shift+Tab goes back, and an
    // arrow leaves the commands for the list.
    cx.simulate_keystrokes("tab tab tab tab tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("security.filter.unused").is_some());
    press_key(cx, "down");
    tap(cx, "enter");
    assert!(
        cx.debug_bounds("security.filter.unused").is_none(),
        "the key that chooses a filter does not open the menu again"
    );
    assert!(cx.debug_bounds("security.credential.0").is_none());
    assert!(cx.debug_bounds("security.key.0").is_some());
    let search = cx.update(|_, app| view.read(app).security_search_focus(app));
    assert!(cx.update(|window, _| search.is_focused(window)));
    click(cx, "security.filter.clear");
    assert!(cx.debug_bounds("security.credential.0").is_some());
    press_key(cx, "tab");
    press_key(cx, "tab");
    press_key(cx, "shift-tab");
    assert!(cx.update(|window, app| view.read(app).security_list_focused(window)));
    press_key(cx, "tab");
    press_key(cx, "down");
    assert!(cx.update(|window, app| view.read(app).security_list_focused(window)));
    assert!(
        cx.debug_bounds("security.credential.actions.0.shown")
            .is_some()
    );

    // The password was copied and never drawn.
    assert!(!cx.update(|_, app| view.read(app).security_password_shown_for_test()));

    // What needs attention is said beside the search, and only then.
    assert!(
        cx.debug_bounds("security.attention").is_none(),
        "nothing needs attention"
    );
    for closed in ["security.filter.all", "security.filter.clear"] {
        assert!(cx.debug_bounds(closed).is_none(), "{closed}");
    }

    click(cx, "security.action.new-password");
    cx.simulate_input("Old router");
    type_into(cx, "security.dialog.secret", "password1");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    // The search does not hide the notice, and the notice drops the search.
    type_into(cx, "security.search", "unused deploy");
    let notice = bounds_of(cx, "security.attention");
    assert!(notice.size.height >= px(24.0), "{notice:?}");
    let filter = bounds_of(cx, "security.filter");
    assert!(filter.size.width >= px(24.0) && filter.size.height >= px(24.0));
    click(cx, "security.attention");
    assert_eq!(
        cx.update(|_, app| view.read(app).security_search_text_for_test(app)),
        ""
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).security_visible_records(app).len()),
        1
    );
    assert!(cx.debug_bounds("security.attention").is_none());
    click(cx, "security.filter.clear");
    assert_eq!(
        cx.update(|_, app| view.read(app).security_visible_records(app).len()),
        3
    );
    assert!(cx.debug_bounds("security.attention").is_some());
}

#[gpui::test]
async fn a_vault_rows_menu_does_everything_the_row_hides_and_keeps_its_keys(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-row-menu");
    let secrets = Arc::new(MemorySecrets::new());
    let (view, cx) = home_vault(cx, &dir, &secrets);
    let offered = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).picker_drawn_for_test())
            .map(|(_, rows)| rows)
            .unwrap_or_default()
    };

    right_click(cx, "security.credential.0");
    assert_eq!(
        offered(cx),
        [
            "security.menu.open",
            "security.menu.copy-user",
            "security.menu.copy-password",
            "security.menu.edit",
            "security.menu.duplicate",
            "security.menu.delete",
        ]
    );
    assert!(
        cx.debug_bounds("security.credential.actions.0.shown")
            .is_some(),
        "the row the menu belongs to is marked"
    );
    assert!(
        !cx.update(|_, app| view.read(app).security_detail_open_for_test()),
        "a right press opens the menu and not the record"
    );
    let viewport = cx.update(|window, _| window.viewport_size());
    assert_fits_inside(bounds_of(cx, "picker.card"), viewport, "the menu");
    for entry in ["security.menu.open", "security.menu.delete"] {
        assert!(bounds_of(cx, entry).size.height >= px(24.0), "{entry}");
    }
    click(cx, "security.menu.copy-password");
    assert_eq!(copied(cx).as_deref(), Some("shared-secret-value"));
    right_click(cx, "security.credential.0");
    click(cx, "security.menu.copy-user");
    assert_eq!(copied(cx).as_deref(), Some("deploy"));
    right_click(cx, "security.credential.0");
    click(cx, "security.menu.duplicate");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).security_credentials_for_test().len()),
        2
    );
    right_click(cx, "security.credential.0");
    click(cx, "security.menu.edit");
    assert!(cx.debug_bounds("security.dialog.secret").is_some());
    click(cx, "security.dialog.cancel");
    right_click(cx, "security.credential.0");
    click(cx, "security.menu.delete");
    assert!(cx.debug_bounds("security.delete.identity").is_some());
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).security_credentials_for_test().len()),
        1
    );

    // A key: nothing signs in with this one, so there is nothing to rotate yet.
    right_click(cx, "security.key.0");
    assert_eq!(
        offered(cx),
        [
            "security.menu.open",
            "security.menu.copy",
            "security.menu.edit",
            "security.menu.rotate",
            "security.menu.export",
            "security.menu.delete",
        ]
    );
    click(cx, "security.menu.rotate");
    assert!(!cx.update(|_, app| view.read(app).security_dialog_open()));
    assert!(cx.debug_bounds("security.menu.rotate").is_some());
    click(cx, "security.menu.copy");
    assert!(copied(cx).unwrap_or_default().starts_with("ssh-"));
    right_click(cx, "security.key.0");
    click(cx, "security.menu.export");
    assert!(cx.update(|_, app| view.read(app).security_dialog_open()));
    click(cx, "security.dialog.cancel");
    right_click(cx, "security.key.0");
    click(cx, "security.menu.open");
    assert!(cx.debug_bounds("security.detail.key").is_some());

    // On the settings page the same keys belong to the navigation, so the menus must keep
    // them while they are open.
    click(cx, "nav.settings");
    click(cx, "settings.category.security");
    let security = |cx: &mut VisualTestContext| {
        assert_eq!(
            cx.update(|_, app| view.read(app).settings_category_in_view_id()),
            "security"
        );
    };

    click(cx, "security.credential.0");
    assert!(cx.debug_bounds("security.detail.credential").is_some());
    press_key(cx, "shift-f10");
    assert!(cx.debug_bounds("security.menu.copy-user").is_some());
    press_key(cx, "escape");
    assert!(cx.debug_bounds("security.menu.copy-user").is_none());
    assert!(
        cx.debug_bounds("security.detail.credential").is_some(),
        "Escape closes the menu alone"
    );
    security(cx);
    press_key(cx, "shift-f10");
    press_key(cx, "down");
    tap(cx, "enter");
    assert_eq!(copied(cx).as_deref(), Some("deploy"));
    security(cx);

    // Beside the open card the row keeps only its menu.
    assert!(cx.debug_bounds("security.credential.edit.0").is_none());
    click(cx, "security.credential.more.0");
    assert!(cx.debug_bounds("security.menu.edit").is_some());
    press_key(cx, "escape");
    press_key(cx, "tab");
    press_key(cx, "tab");
    tap(cx, "space");
    assert!(cx.debug_bounds("security.filter.all").is_some());
    press_key(cx, "escape");
    security(cx);

    the_vault_keeps_the_keyboard_when_the_control_that_had_it_goes(cx, &view, &dir, &secrets);
}

/// Every way a focused control of the vault leaves the screen hands the keyboard to the
/// vault: nothing typed next reaches the shell or walks the settings, and a button never
/// passes to another record under the finger. Starts and ends on the settings page.
fn the_vault_keeps_the_keyboard_when_the_control_that_had_it_goes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
) {
    let id = cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(b"$ ", Some(window), cx)
        })
    });
    cx.run_until_parked();
    let pane = cx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let sent = sent_bytes(&pane, cx);
    let list_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, app| view.read(app).security_list_focused(window))
    };
    let search_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            let search = view.read(app).security_search_focus(app);
            search.is_focused(window)
        })
    };
    let records = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).security_visible_records(app).len())
    };
    let reread = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.update(app, |view, cx| view.security_reread_for_test(cx)));
        cx.run_until_parked();
    };

    for settings in [false, true] {
        let why = if settings { "settings" } else { "home" };
        if settings {
            click(cx, "nav.settings");
            click(cx, "settings.category.security");
        } else {
            click(cx, "nav.hosts");
            click(cx, "hosts.view.vault");
        }
        if cx.debug_bounds("security.detail.close").is_some() {
            click(cx, "security.detail.close");
        }
        let stays = |cx: &mut VisualTestContext, what: &str| {
            for key in ["down", "up"] {
                press_key(cx, key);
                let page = cx.debug_bounds("security.page");
                assert!(page.is_some(), "{why}: {what}, {key}");
            }
            assert_eq!(sent_bytes(&pane, cx), sent, "{why}: {what}");
        };
        let on_a_command = |cx: &mut VisualTestContext| {
            cx.update(|window, app| {
                view.update(app, |view, cx| view.security_focus_list(window, cx));
            });
            press_key(cx, "home");
            press_key(cx, "tab");
            assert!(!list_focused(cx) && !search_focused(cx), "{why}");
        };

        // Menus, by Escape, from the button, the row and the filter.
        for menu in ["row", "button", "filter"] {
            match menu {
                "row" => right_click(cx, "security.key.0"),
                "button" => click(cx, "security.key.more.0"),
                _ => click(cx, "security.filter"),
            }
            assert!(cx.debug_bounds("picker.card").is_some(), "{why}: {menu}");
            press_key(cx, "escape");
            assert!(cx.debug_bounds("picker.card").is_none(), "{why}: {menu}");
            stays(cx, menu);
            assert!(list_focused(cx), "{why}: {menu}");
        }

        // The filter takes the row: its button is not the next record's.
        on_a_command(cx);
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.security_filter_passwords_for_test(true, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(records(cx), 1, "{why}");
        assert!(list_focused(cx), "{why}: filtered");
        stays(cx, "filtered");
        // An open menu goes with its row, and the list still answers.
        right_click(cx, "security.credential.0");
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.security_filter_passwords_for_test(false, cx)
            })
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("picker.card").is_some(),
            "{why}: still listed"
        );
        press_key(cx, "escape");

        // Read again, with the record there and with it gone.
        on_a_command(cx);
        cx.update(|_, app| {
            view.update(app, |view, _| view.security_hold_open_for_test(true));
        });
        reread(cx);
        redraw(cx);
        assert_eq!(records(cx), 0, "{why}");
        stays(cx, "being read");
        cx.update(|_, app| {
            view.update(app, |view, cx| view.security_release_open_for_test(cx));
        });
        cx.run_until_parked();
        assert!(list_focused(cx), "{why}: read again");
        stays(cx, "read again");
        let full = cx
            .update(|_, app| view.read(app).security_content_clone_for_test())
            .expect("an open vault");
        let key = cx.update(|_, app| view.read(app).security_keys_for_test()[0].0);
        let mut without = full.clone();
        without.remove_key(key).expect("the key is removed");
        for menu in [false, true] {
            if menu {
                right_click(cx, "security.key.0");
            } else {
                on_a_command(cx);
            }
            save_vault(dir, secrets, &without);
            reread(cx);
            assert_eq!(records(cx), 1, "{why}");
            assert!(cx.debug_bounds("picker.card").is_none(), "{why}");
            assert!(list_focused(cx), "{why}: the record is gone, menu: {menu}");
            stays(cx, "the record is gone");
            save_vault(dir, secrets, &full);
            reread(cx);
            assert_eq!(records(cx), 2, "{why}");
        }

        // Deleted from its own menu, opened from the keyboard.
        on_a_command(cx);
        press_key(cx, "shift-tab");
        press_key(cx, "shift-f10");
        press_key(cx, "end");
        tap(cx, "enter");
        assert!(cx.debug_bounds("security.delete.identity").is_some());
        click(cx, "security.dialog.submit");
        cx.run_until_parked();
        assert_eq!(records(cx), 1, "{why}");
        assert!(list_focused(cx), "{why}: deleted");
        stays(cx, "deleted");
        save_vault(dir, secrets, &full);
        reread(cx);

        // Locked under a button and under a menu: the unlock button has the keys, and the
        // list has them back once it is open.
        for menu in [false, true] {
            if menu {
                right_click(cx, "security.key.0");
            } else {
                on_a_command(cx);
            }
            let authenticator = Arc::new(
                shellune_storage::ScriptedAuthenticator::new(
                    shellune_storage::BiometricCapability::Biometrics,
                )
                .script([Ok(())]),
            );
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.security_set_authenticator_for_test(authenticator);
                    view.security_enable_lock_for_test(
                        shellune_storage::LockPolicy::UnlockVault,
                        15,
                        cx,
                    );
                })
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("security.locked").is_some(), "{why}");
            assert_eq!(sent_bytes(&pane, cx), sent, "{why}: locked");
            tap(cx, "enter");
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("security.locked").is_none(),
                "{why}: Enter unlocks, menu: {menu}"
            );
            assert!(list_focused(cx), "{why}: unlocked, menu: {menu}");
            stays(cx, "unlocked");
        }
    }
}

/// Writes `content` as another window or a sync would.
fn save_vault(
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
    content: &shellune_storage::VaultContent,
) {
    shellune_storage::VaultStore::at(dir.path())
        .save_records(
            content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            shellune_storage::KdfParams::new(8, 1, 1).expect("cheap parameters"),
            secrets.as_ref(),
        )
        .expect("the vault is written");
}
