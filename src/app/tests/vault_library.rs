//! The list of vault records and its menus.

//! User-visible vault safety, navigation, and layout at desktop dimensions.
use super::*;
use crate::app::theme::{UiDensity, Zoom};
use shellune_storage::MemorySecrets;

/// Writes a vault holding one shared credential with `password`, and returns its id.
fn seed_vault_password(
    dir: &TempDir,
    secrets: &Arc<shellune_storage::MemorySecrets>,
    name: &str,
    password: &str,
) -> shellune_core::CredentialId {
    let id = shellune_core::CredentialId::new();
    let mut content = shellune_storage::VaultContent::new();
    content
        .insert_credential(shellune_storage::VaultCredentialRecord::new(
            shellune_core::CredentialMeta::new(
                id,
                name.to_owned(),
                Some("admin".to_owned()),
                shellune_core::VaultRecordVersion::new(1, "seed"),
            ),
            shellune_core::SecretString::new(password),
        ))
        .expect("the credential is inserted");
    shellune_storage::VaultStore::at(dir.path())
        .save_records(
            &content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            shellune_storage::KdfParams::new(8, 1, 1).expect("cheap parameters"),
            secrets.as_ref(),
        )
        .expect("the vault is written");
    id
}

fn open_password<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let (view, cx) = vault_window(cx, dir, secrets);
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    click(cx, "nav.hosts");
    click(cx, "hosts.view.vault");
    click(cx, "security.credential.0");
    for selector in ["security.detail.action.0", "security.detail.action.2"] {
        assert_inside_bounds(
            bounds_of(cx, selector),
            bounds_of(cx, "home.vault"),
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
async fn vault_lock_dismisses_and_clears_an_in_progress_import_across_windows(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-lock-clears-import");
    let secrets = Arc::new(MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = open_password(cx, &dir, &secrets);
    pick(cx, "security.new", "security.action.import");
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
    pick(cx, "security.new", "security.action.generate");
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

    // In the smallest window with the largest text a row still has room for its name.
    for (window, density, zoom) in [
        (
            size(px(720.0), px(480.0)),
            UiDensity::Comfortable,
            Zoom::Comfortable,
        ),
        (size(px(1120.0), px(720.0)), UiDensity::Auto, Zoom::Regular),
    ] {
        cx.simulate_resize(window);
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.set_ui_density_for_test(density, cx);
                view.set_zoom_for_test(zoom, cx);
            });
        });
        redraw(cx);
        let name = bounds_of(cx, "security.credential.facts.0");
        assert!(name.size.width > px(160.0), "{window:?}: {name:?}");
    }

    // The row under the keyboard's cursor shows its commands, and nothing moves.
    click(cx, "security.search");
    press_key(cx, "tab");
    assert!(cx.debug_bounds("security.key.actions.0.shown").is_some());
    let (key, password) = (
        bounds_of(cx, "security.key.0"),
        bounds_of(cx, "security.credential.0"),
    );
    assert!(
        key.bottom() <= password.top() && (key.left() - password.left()).abs() <= px(1.0),
        "vault renders a centered single-column minimalist list (R2): {key:?} vs {password:?}"
    );
    press_key(cx, "down");
    assert!(cx.debug_bounds("security.key.actions.0.hidden").is_some());
    assert!(
        cx.debug_bounds("security.credential.actions.0.shown")
            .is_some()
    );
    assert_eq!(bounds_of(cx, "security.credential.copy-password.0"), place);

    // On 4K wide screens the Vault stays centered at 1120px, expanding to 1320px when
    // the detail inspector is open (R2).
    cx.simulate_resize(size(px(2560.0), px(1440.0)));
    redraw(cx);
    let list_header = bounds_of(cx, "page.header");
    let list_cap = cx.update(|_, _| {
        crate::app::theme::metrics().scale(crate::app::components::PAGE_LIST_MAX_WIDTH)
    });
    assert!(
        list_header.size.width <= list_cap + px(1.5),
        "vault list capped at 1120px on 4K: {list_header:?}"
    );
    click(cx, "security.key.0");
    redraw(cx);
    let split_header = bounds_of(cx, "page.header");
    let split_cap = cx.update(|_, _| {
        crate::app::theme::metrics().scale(crate::app::components::PAGE_VAULT_SPLIT_MAX_WIDTH)
    });
    assert!(
        split_header.size.width > list_header.size.width
            && split_header.size.width <= split_cap + px(1.5),
        "vault split expands to 1320px on 4K: {split_header:?}"
    );
    click(cx, "security.detail.close");
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    redraw(cx);
    click(cx, "security.search");
    press_key(cx, "tab");
    press_key(cx, "down");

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
    press_key(cx, "right");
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

    pick(cx, "security.new", "security.action.new-password");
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
            "security.menu.deploy",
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
    assert!(
        cx.debug_bounds("security.detail.action.4").is_some(),
        "Vault key inspector exposes one-click Deploy public key action (R6)"
    );

    // R6: One-click SSH public key deployment modal — multi-host selection, idempotent
    // Deployed / AlreadyPresent + Verified reporting, verified: false warning & auth-switch
    // guard, group-default reference counting, and rotation deploy preselection.
    let key_id = cx.update(|_, app| view.read(app).security_keys_for_test()[0].0);
    let h1 = stored_host("web-01", "10.0.1.1", 22, "ops", Some("Prod"));
    let h2 = stored_host("web-02", "10.0.1.2", 22, "ops", Some("Prod"));
    let (h1_id, h2_id) = (h1.id(), h2.id());
    seed(&dir.store(), vec![h1, h2]);
    let mut group_book = shellune_core::GroupBook::new();
    let prod = shellune_core::GroupPath::parse("Prod").expect("group path");
    group_book.insert(&prod).expect("insert group");
    let mut g_defaults = shellune_core::GroupDefaults::new();
    g_defaults.set_managed_key_id(Some(key_id));
    group_book
        .set_defaults(&prod, Some(g_defaults))
        .expect("set group defaults");
    shellune_storage::GroupStore::at(dir.path())
        .save(&group_book)
        .expect("save groups");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        });
    });
    cx.run_until_parked();
    // P2 regression: a key referenced only by GroupDefaults must NOT be classified as Unused
    // and must report a non-zero reference count in Vault catalog matches (only the
    // unreferenced password credential remains in Unused).
    cx.update(|_, app| {
        let current = view.read(app);
        assert_eq!(
            current.security_row_ref_count_for_test(
                crate::app::view::security::SecurityRecord::Key(key_id)
            ),
            Some(1),
            "Vault list reference count includes group-default references"
        );
        assert_eq!(
            current.security_unused_count_for_test(),
            1,
            "Only the unreferenced credential is Unused; key referenced by GroupDefaults is not"
        );
    });
    assert!(
        cx.debug_bounds("security.detail.groups").is_some(),
        "Vault key inspector surfaces group-default references (R5)"
    );

    // P1 regression: verified: false (both Deployed and AlreadyPresent) renders Warning
    // detail & verify-warning banner and hides one-click switch-auth when 0 hosts verified.
    cx.update(|_, app| {
        view.update(app, |view, _| {
            view.set_deploy_key_test_runner(Arc::new(move |host_id, _key, _cancel| {
                if host_id == h1_id {
                    Ok((
                        shellune_ssh::DeployKeyOutcome::Deployed {
                            authorized_keys_path: "/home/ops/.ssh/authorized_keys".to_owned(),
                            fingerprint: "SHA256:test".to_owned(),
                            algorithm: "ssh-ed25519".to_owned(),
                        },
                        false,
                        Some("Authentication failed: PubkeyAuthentication disabled".to_owned()),
                    ))
                } else {
                    Ok((
                        shellune_ssh::DeployKeyOutcome::AlreadyPresent {
                            authorized_keys_path: "/home/ops/.ssh/authorized_keys".to_owned(),
                            fingerprint: "SHA256:test".to_owned(),
                            algorithm: "ssh-ed25519".to_owned(),
                        },
                        false,
                        Some("StrictModes rejected ~/.ssh permissions".to_owned()),
                    ))
                }
            }));
        });
    });
    click(cx, "security.detail.action.4");
    assert!(cx.debug_bounds("security.deploy.body").is_some());
    click(cx, "security.deploy.toggle-all");
    click(cx, "security.deploy.start");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.deploy.summary").is_some());
    assert!(
        cx.debug_bounds("security.deploy.host.detail.0").is_some(),
        "Deployed with verified: false displays diagnostic detail"
    );
    assert!(
        cx.debug_bounds("security.deploy.host.detail.1").is_some(),
        "AlreadyPresent with verified: false displays diagnostic detail"
    );
    assert!(
        cx.debug_bounds("security.deploy.verify-warning").is_some(),
        "Unverified write displays warning banner"
    );
    assert!(
        cx.debug_bounds("security.deploy.switch-auth").is_none(),
        "One-click auth switch is withheld when no host passed verification"
    );
    click(cx, "security.deploy.close");

    // Mixed run: h1 verified: true, h2 verified: false -> switch-auth only switches h1.
    cx.update(|_, app| {
        view.update(app, |view, _| {
            view.set_deploy_key_test_runner(Arc::new(move |host_id, _key, _cancel| {
                if host_id == h1_id {
                    Ok((
                        shellune_ssh::DeployKeyOutcome::Deployed {
                            authorized_keys_path: "/home/ops/.ssh/authorized_keys".to_owned(),
                            fingerprint: "SHA256:test".to_owned(),
                            algorithm: "ssh-ed25519".to_owned(),
                        },
                        true,
                        None,
                    ))
                } else {
                    Ok((
                        shellune_ssh::DeployKeyOutcome::AlreadyPresent {
                            authorized_keys_path: "/home/ops/.ssh/authorized_keys".to_owned(),
                            fingerprint: "SHA256:test".to_owned(),
                            algorithm: "ssh-ed25519".to_owned(),
                        },
                        false,
                        Some("verify failed on web-02".to_owned()),
                    ))
                }
            }));
        });
    });
    click(cx, "security.detail.action.4");
    click(cx, "security.deploy.toggle-all");
    click(cx, "security.deploy.start");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.deploy.host.detail.0").is_none());
    assert!(cx.debug_bounds("security.deploy.host.detail.1").is_some());
    assert!(cx.debug_bounds("security.deploy.verify-warning").is_some());
    click(cx, "security.deploy.switch-auth");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.deploy.switched").is_some());
    cx.update(|_, app| {
        let current = view.read(app);
        let h1_saved = current.book().host(h1_id).expect("saved h1");
        assert_eq!(
            h1_saved.auth(),
            Some(shellune_core::AuthMethodKind::ManagedKey)
        );
        assert_eq!(h1_saved.managed_key_id(), Some(key_id));
        let h2_saved = current.book().host(h2_id).expect("saved h2");
        assert_ne!(
            h2_saved.managed_key_id(),
            Some(key_id),
            "unverified host must not be auto-switched to the new key"
        );
    });
    click(cx, "security.deploy.close");
    assert!(cx.debug_bounds("security.deploy.body").is_none());

    // R5: Vault deletion review warns about group-default references too.
    click(cx, "security.detail.action.3");
    assert!(cx.debug_bounds("security.delete.groups").is_some());
    click(cx, "security.dialog.cancel");

    // P2 regression: Rotating a key that is also referenced by GroupDefaults surfaces
    // the group reference warning, blocks immediate retire, and preselects hosts inheriting
    // the key via GroupDefaults when clicking one-click Deploy on the rotation result.
    let pre_rotate_vault = cx
        .update(|_, app| view.read(app).security_content_clone_for_test())
        .expect("open vault before rotation");
    click(cx, "security.detail.action.1");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("security.dialog.rotate.groups").is_some(),
        "Rotate key dialog displays group-default references"
    );
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.rotation.result").is_some());
    assert!(
        cx.debug_bounds("security.rotation.blocked").is_some(),
        "Retire remains blocked while Prod group default still references the previous key"
    );
    click(cx, "security.rotation.deploy");
    cx.run_until_parked();
    cx.update(|_, app| {
        let selected = view.read(app).deploy_key_selected_hosts_for_test();
        assert!(
            selected.contains(&h1_id) && selected.contains(&h2_id),
            "Rotation deploy preselects both directly bound (h1) and group-inherited (h2) hosts: {selected:?}"
        );
    });
    click(cx, "security.deploy.close");
    click(cx, "security.rotation.dismiss");
    cx.run_until_parked();

    // Clean up test hosts, group defaults, and rotated key before continuing.
    seed(&dir.store(), vec![]);
    shellune_storage::GroupStore::at(dir.path())
        .save(&shellune_core::GroupBook::new())
        .expect("reset groups");
    let mut clean_vault = pre_rotate_vault;
    clean_vault.set_references(&[]);
    save_vault(&dir, &secrets, &clean_vault);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
            view.security_reread_for_test(cx);
        });
    });
    cx.run_until_parked();

    // An open menu keeps the keys from the page behind it.
    let security = |cx: &mut VisualTestContext| {
        assert!(cx.debug_bounds("security.page").is_some());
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
    the_open_records_card_is_walked_from_the_keyboard(cx, &view);

    the_settings_search_leads_to_the_vault(cx, &view);
    the_vault_keeps_the_keyboard_when_the_control_that_had_it_goes(cx, &view, &dir, &secrets);
}

/// The card of the open record stands beside a list of one column, and Tab reaches each of
/// its buttons after the list and the filter.
fn the_open_records_card_is_walked_from_the_keyboard(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) {
    let card = bounds_of(cx, "security.detail");
    let (key, password) = (
        bounds_of(cx, "security.key.0"),
        bounds_of(cx, "security.credential.0"),
    );
    assert_eq!(key.left(), password.left(), "one column beside the card");
    assert!(password.right() < card.left());

    cx.update(|window, app| {
        view.update(app, |view, _| view.security_focus_list_handle(window));
    });
    // The row's menu, the filter, then the card: close, copy the user name.
    cx.simulate_keystrokes("tab tab tab tab");
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    tap(cx, "enter");
    assert_eq!(copied(cx).as_deref(), Some("deploy"));
    // Show the password; what is shown hides on the same button.
    press_key(cx, "tab");
    tap(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).security_password_shown_for_test()));
    tap(cx, "enter");
    assert!(!cx.update(|_, app| view.read(app).security_password_shown_for_test()));
    // Copy it, edit, duplicate, delete.
    cx.simulate_keystrokes("tab tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("security.dialog.secret").is_some());
    click(cx, "security.dialog.cancel");
    // From the search on backwards nothing is skipped, and after the last comes the search.
    cx.update(|window, app| {
        view.update(app, |view, _| view.security_focus_list_handle(window));
    });
    cx.simulate_keystrokes("tab tab tab");
    press_key(cx, "shift-tab");
    tap(cx, "enter");
    assert!(
        cx.debug_bounds("security.filter.all").is_some(),
        "before the card comes the filter"
    );
    press_key(cx, "escape");
    // The filter has the keyboard again; the seven buttons of the card follow it.
    for _ in 0..8 {
        press_key(cx, "tab");
    }
    let search = cx.update(|_, app| view.read(app).security_search_focus(app));
    assert!(cx.update(|window, _| search.is_focused(window)));

    // Closing it from its own button leaves the keyboard with the list.
    cx.update(|window, app| {
        view.update(app, |view, _| view.security_focus_list_handle(window));
    });
    cx.simulate_keystrokes("tab tab tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("security.detail").is_none());
    assert!(cx.update(|window, app| view.read(app).security_list_focused(window)));
}

/// The settings draw no vault, and their search still finds it: Enter opens its page with
/// the keyboard in the search, or on the unlock button, which that Enter does not press.
fn the_settings_search_leads_to_the_vault(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    let search = |cx: &mut VisualTestContext, phrase: &str| {
        click(cx, "nav.settings");
        click(cx, "settings.category.security");
        assert!(cx.debug_bounds("security.page").is_none());
        for (page, drawn) in [
            ("keys-and-passwords", false),
            ("host-trust", true),
            ("lock", true),
        ] {
            let tab = format!("settings.security.nav.{page}");
            assert_eq!(
                cx.debug_bounds(Box::leak(tab.into_boxed_str())).is_some(),
                drawn,
                "{page}"
            );
        }
        click(cx, "settings.search.open");
        cx.simulate_input(phrase);
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings.search.result.keys-and-passwords")
                .is_some(),
            "{phrase}"
        );
    };
    let release = |cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").expect("a key"),
        });
        cx.run_until_parked();
    };
    for phrase in ["密钥与密码", "密钥", "密码"] {
        search(cx, phrase);
        click(cx, "settings.search.result.keys-and-passwords");
        assert!(cx.debug_bounds("security.page").is_some(), "{phrase}");
        assert_eq!(destination_of(view, cx), Destination::Hosts, "{phrase}");
        assert!(
            cx.update(|window, app| {
                view.read(app).security_search_focus(app).is_focused(window)
            }),
            "{phrase}"
        );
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
            view.security_enable_lock_for_test(shellune_storage::LockPolicy::UnlockVault, 15, cx);
        })
    });
    cx.run_until_parked();
    search(cx, "密钥与密码");
    press_key(cx, "enter");
    release(cx);
    assert!(
        cx.debug_bounds("security.locked").is_some(),
        "the key that chose the result does not unlock"
    );
    assert!(cx.debug_bounds("security.new").is_none());
    tap(cx, "enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.locked").is_none());
}

/// Every way a focused control of the vault leaves the screen hands the keyboard to the
/// vault: nothing typed next reaches the shell, and a button never passes to another
/// record under the finger.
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

    let why = "vault";
    click(cx, "nav.hosts");
    click(cx, "hosts.view.vault");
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
