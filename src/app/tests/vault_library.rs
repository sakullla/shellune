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
    click(cx, "security.filter.unused");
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
