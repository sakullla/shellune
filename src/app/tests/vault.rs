//! The vault: unlocking, remembered passwords, keys and what must verify again.

use super::*;

/// A window on the hosts page whose credential store is `secrets`.
fn remembered_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: Arc<dyn shellune_storage::SecretStore>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let store = dir.store();
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_secrets_for_test(cx, workspace, store, secrets)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    (view, cx)
}

/// `count` hosts that sign in with a remembered password, on `127.0.0.1:1`.
fn remembered_hosts(count: usize) -> Vec<HostConfig> {
    (0..count)
        .map(|index| {
            let mut host = stored_host(&format!("r{index:03}"), "127.0.0.1", 1, "deploy", None);
            host.set_auth(Some(shellune_core::AuthMethodKind::Password));
            host.set_remember_secret(true);
            host
        })
        .collect()
}

/// Opens the connection of `host` and says whether it started dialling at once,
/// with the password the form then holds.
fn connect_remembered(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    host: &HostConfig,
) -> (bool, String) {
    cx.update(|_window, app| view.update(app, |view, cx| view.open_remote(host, cx)));
    cx.run_until_parked();
    cx.update(|_window, app| {
        let panel = view
            .read(app)
            .remote_state()
            .expect("the connection form exists");
        (panel.status().is_busy(), panel.password().to_owned())
    })
}

/// A window with the vault open, over a scratch
/// data directory whose credential store is in memory.
fn security_view<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    click(cx, "hosts.view.vault");
    assert_inside_bounds(
        bounds_of(cx, "security.new"),
        bounds_of(cx, "home.vault"),
        "what can be added",
    );
    (view, cx)
}

/// Generates one Ed25519 key through the page's own dialog, and returns its
/// identity, name and fingerprint.
fn generate_key_on_page(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    name: &str,
) -> (shellune_core::KeyId, String, String) {
    pick(cx, "security.new", "security.action.generate");
    type_into(cx, "security.dialog.name", name);
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let keys = cx.update(|_window, app| view.read(app).security_keys_for_test());
    keys.first().cloned().unwrap_or_else(|| {
        panic!(
            "the key was generated; notice: {:?}",
            cx.update(|_window, app| view.read(app).security_notice_for_test())
        )
    })
}

/// One host from a password that is asked for to one the vault keeps, and back to none.
#[gpui::test]
fn a_remembered_password_lives_in_the_vault_until_it_is_unticked_or_its_host_goes(
    cx: &mut TestAppContext,
) {
    let (view, cx, dir) = dialog_view(cx, Vec::new());
    let stored = |cx: &mut VisualTestContext, id: HostId| {
        cx.update(|_, app| view.read(app).saved_secret_for_test(id))
    };
    let attempt = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            let panel = view.read(app).remote_state().expect("the form exists");
            (panel.status().is_busy(), panel.password().to_owned())
        })
    };
    let leave = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        click(cx, "nav.hosts");
    };
    let edit = |cx: &mut VisualTestContext| {
        click(cx, "hosts.more.0");
        click(cx, "host.menu.edit");
        click(cx, "hosts.editor.tab.auth");
    };

    fill_new_host(cx);
    click(cx, "hosts.editor.tab.auth");
    click(cx, "hosts.auth.remote.method.password");
    click(cx, "hosts.save");
    let host = cx
        .update(|_, app| view.read(app).book().hosts().first().cloned())
        .expect("a host without a password still saves");
    let id = host.id();
    assert!(!host.remembers_secret(), "no password: nothing remembered");
    click(cx, "hosts.row.0");
    assert!(!attempt(cx).0, "no password: the form waits for it");
    leave(cx);

    edit(cx);
    click(cx, "hosts.remember");
    type_into(cx, "hosts.field.secret", "first");
    click(cx, "hosts.save");
    assert_eq!(stored(cx, id).as_deref(), Some("first"), "remembered");

    edit(cx);
    let shown = cx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().expect("the form");
        draft.text(crate::app::hosts::HostField::Secret).to_owned()
    });
    assert_eq!(shown, "", "a saved password is not put back in its field");
    click(cx, "hosts.remember");
    click(cx, "hosts.save");
    assert_eq!(stored(cx, id), None, "unticked: the secret is gone");

    edit(cx);
    click(cx, "hosts.remember");
    type_into(cx, "hosts.field.secret", "s3cret-pass");
    click(cx, "hosts.save");
    assert_eq!(
        stored(cx, id).as_deref(),
        Some("s3cret-pass"),
        "ticked again"
    );
    let file = std::fs::read_to_string(dir.path().join(shellune_storage::FILE_NAME))
        .expect("the host file was written");
    assert!(
        !file.contains("s3cret-pass"),
        "ticked again: the password never reaches the host file"
    );

    click(cx, "hosts.row.0");
    assert_eq!(
        attempt(cx),
        (true, "s3cret-pass".to_owned()),
        "one press dials with the password from the vault"
    );
    leave(cx);

    click(cx, "hosts.more.0");
    click(cx, "host.menu.delete");
    click(cx, "hosts.confirm.delete");
    assert_eq!(
        stored(cx, id),
        None,
        "a deleted host leaves no secret behind"
    );
}

/// A locked vault asks for one unlock when a remembered password is needed;
/// after it, every other remembered host connects without asking again (R2).
#[gpui::test]
async fn a_locked_vault_asks_once_and_then_every_remembered_host_connects(cx: &mut TestAppContext) {
    let dir = TempDir::new("remembered-locked");
    let hosts = remembered_hosts(3);
    seed(&dir.store(), hosts.clone());
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let pairs: Vec<(HostId, &str)> = hosts.iter().map(|host| (host.id(), "pw")).collect();
    seed_host_secrets(&dir, secrets.as_ref(), &pairs);
    let (view, cx) = remembered_window(cx, &dir, secrets.clone());
    let authenticator = Arc::new(
        shellune_storage::ScriptedAuthenticator::new(
            shellune_storage::BiometricCapability::Biometrics,
        )
        .script([Ok(())]),
    );
    let verifier = authenticator.clone();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_set_authenticator_for_test(authenticator);
            view.security_enable_lock_for_test(shellune_storage::LockPolicy::UnlockVault, 15, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).security_locked_for_test()));

    let (dialling, password) = connect_remembered(&view, cx, &hosts[0]);
    assert_eq!(
        verifier.verify_calls(),
        1,
        "the locked vault asked for one unlock"
    );
    assert!(dialling, "the unlock let the connection go on");
    assert_eq!(password, "pw");
    for host in &hosts[1..] {
        let (dialling, _) = connect_remembered(&view, cx, host);
        assert!(dialling, "{} dials without another prompt", host.name());
    }
    assert_eq!(verifier.verify_calls(), 1, "no second prompt");
    assert!(host_entry_accesses(&secrets).is_empty());
}

/// A host an older build remembered in the credential store is migrated the
/// first time its password is used: the old entry is read once, the password
/// moves into the vault, the entry is deleted after the vault was saved, and
/// the next connection asks the store for nothing (R3).
#[gpui::test]
async fn an_old_entry_is_read_once_moved_into_the_vault_and_deleted(cx: &mut TestAppContext) {
    let dir = TempDir::new("remembered-migrate");
    let hosts = remembered_hosts(1);
    let id = hosts[0].id();
    seed(&dir.store(), hosts.clone());
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    secrets.seed_legacy_host(id, &shellune_core::SecretString::new("old-password"));
    let (view, cx) = remembered_window(cx, &dir, secrets.clone());
    assert!(
        host_entry_accesses(&secrets).is_empty(),
        "starting asks for no host entry"
    );

    let (dialling, password) = connect_remembered(&view, cx, &hosts[0]);
    assert!(dialling, "the connection used the old password");
    assert_eq!(password, "old-password");
    assert_eq!(
        host_entry_accesses(&secrets),
        vec![
            shellune_storage::SecretAccess::host(shellune_storage::SecretOp::Load, id),
            shellune_storage::SecretAccess::host(shellune_storage::SecretOp::Forget, id),
        ],
        "one read, then the deletion once the vault held it"
    );
    assert!(!secrets.holds_legacy_host(id), "the old entry is gone");
    assert_eq!(
        open_vault(&dir, &secrets)
            .host_secret(id)
            .map(shellune_core::SecretString::expose),
        Some("old-password")
    );

    secrets.clear_accesses();
    let (dialling, password) = connect_remembered(&view, cx, &hosts[0]);
    assert!(dialling);
    assert_eq!(password, "old-password");
    assert!(
        secrets.accesses().is_empty(),
        "the second connection reads the vault only: {:?}",
        secrets.accesses()
    );
}

/// A device with the biometric protection on starts locked, one verification
/// opens the vault, and the idle time locks it again (R3).
#[gpui::test]
async fn the_vault_locks_unlocks_once_and_locks_again_on_idle(cx: &mut TestAppContext) {
    let dir = TempDir::new("lock-idle");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = vault_window(cx, &dir, &secrets);
    let authenticator = Arc::new(
        shellune_storage::ScriptedAuthenticator::new(
            shellune_storage::BiometricCapability::Biometrics,
        )
        .script([Ok(())]),
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_set_authenticator_for_test(authenticator);
            view.security_enable_lock_for_test(shellune_storage::LockPolicy::UnlockVault, 1, cx);
        })
    });
    assert!(
        cx.update(|_window, app| view.read(app).security_locked_for_test()),
        "the start under the protection is locked"
    );
    assert!(
        cx.update(|_window, app| view.read(app).security_credentials_for_test())
            .is_empty(),
        "a locked vault holds no secret in memory"
    );

    // One verification opens the vault; the answer is used once, for this.
    cx.update(|_window, app| view.update(app, |view, cx| view.security_unlock_for_test(cx)));
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).security_locked_for_test()),
        "the verification opened the vault"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_credentials_for_test())
            .len(),
        1,
        "the opened vault is the one on disk"
    );

    // The idle minute passes with no sensitive use: the vault locks again.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(61));
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_locked_for_test()),
        "the idle time locked the vault again"
    );
}

/// The "every sensitive operation" mode verifies each request anew: a pass is
/// never the next request's pass (R3).
#[gpui::test]
async fn every_sensitive_operation_verifies_anew(cx: &mut TestAppContext) {
    let dir = TempDir::new("lock-every");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = vault_window(cx, &dir, &secrets);
    click(cx, "nav.hosts");
    click(cx, "hosts.view.vault");
    let credential = cx.update(|_window, app| {
        view.read(app)
            .security_credentials_for_test()
            .first()
            .map(|(id, _)| *id)
            .expect("the seeded credential is in the vault")
    });
    // The protection goes on without locking what is already open: the policy
    // governs what follows, not the past.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_lock_settings_for_test(
                shellune_storage::LockPolicy::EverySensitiveOperation,
                cx,
            );
        })
    });
    let authenticator = Arc::new(
        shellune_storage::ScriptedAuthenticator::new(
            shellune_storage::BiometricCapability::Biometrics,
        )
        .script([Ok(()), Ok(())]),
    );
    let counter = authenticator.clone();
    cx.update(|_window, app| {
        view.update(app, |view, _cx| {
            view.security_set_authenticator_for_test(authenticator)
        })
    });

    // First reveal: one verification, then the password is shown.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_reveal_for_test(credential, cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(counter.verify_calls(), 1, "the first reveal asked once");
    assert!(
        cx.update(|_window, app| view.read(app).security_password_shown_for_test()),
        "the granted pass showed the password"
    );

    // Hide it again; the second reveal asks again - the first pass is spent.
    cx.update(|_window, app| view.update(app, |view, cx| view.security_hide_password_for_test(cx)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_reveal_for_test(credential, cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(counter.verify_calls(), 2, "the second reveal asked again");

    // The script is exhausted: a third request is refused, never guessed at.
    cx.update(|_window, app| view.update(app, |view, cx| view.security_hide_password_for_test(cx)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_reveal_for_test(credential, cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(counter.verify_calls(), 3, "the third reveal asked too");
    assert!(
        !cx.update(|_window, app| view.read(app).security_password_shown_for_test()),
        "an answer the system never gave is not a pass"
    );
}

#[gpui::test]
async fn t4_local_master_passphrase_cross_platform_lock_unlock_wrong_passphrase_change_and_disable(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t4-local-master-passphrase");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = vault_window(cx, &dir, &secrets);

    // Simulate a non-biometric Linux machine (`BiometricCapability::Unavailable`).
    let no_bio = Arc::new(shellune_storage::ScriptedAuthenticator::new(
        shellune_storage::BiometricCapability::Unavailable,
    ));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_set_authenticator_for_test(no_bio);
            view.security_lock_settings_for_test(shellune_storage::LockPolicy::UnlockVault, cx);
        });
    });
    cx.run_until_parked();

    // Seed one key so vault.enc exists on disk.
    click(cx, "nav.hosts");
    cx.simulate_resize(size(px(1280.0), px(840.0)));
    click(cx, "hosts.view.vault");
    pick(cx, "security.new", "security.action.generate");
    cx.simulate_input("Master Guarded Key");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_keys_for_test().len()),
        1
    );

    // 1. Setup local master passphrase -> enables true Vault locking even with Unavailable biometrics!
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_setup_local_master(
                "Correct-Horse-Battery-2026!".to_owned(),
                "Correct-Horse-Battery-2026!".to_owned(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_local_master_configured_for_test()),
        "local master passphrase configured"
    );
    assert!(
        cx.update(|_window, app| view.read(app).security_lock_engaged_for_test()),
        "VaultLock engages even on non-biometric host when local master passphrase is set"
    );
    assert!(
        shellune_storage::LocalMasterStore::at(dir.path()).is_configured(),
        "vault-local-master.json written on disk"
    );

    // 2. Lock the Vault and verify wrong passphrase is rejected without touching vault.enc.
    let vault_bytes_before = std::fs::read(shellune_storage::VaultStore::at(dir.path()).path())
        .expect("vault.enc exists");
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.security_lock_now_for_test(cx));
    });
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).security_locked_for_test()));

    // Trigger unlock via the real UI unlock button (which raises UnlockLocalMaster dialog).
    click(cx, "security.locked.unlock");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_unlock_local_master("wrong-passphrase".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_locked_for_test()),
        "wrong master passphrase keeps vault locked"
    );
    assert_eq!(
        std::fs::read(shellune_storage::VaultStore::at(dir.path()).path()).expect("vault.enc"),
        vault_bytes_before,
        "wrong master passphrase leaves vault.enc untouched"
    );

    // 3. Unlock with correct passphrase restores access to Vault records.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_unlock_local_master("Correct-Horse-Battery-2026!".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).security_locked_for_test()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_keys_for_test().len()),
        1,
        "unlocked vault restores key records"
    );

    // 4. Change passphrase -> lock -> old fails, new unlocks.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_change_local_master(
                "Correct-Horse-Battery-2026!".to_owned(),
                "Updated-Master-Passphrase-2027!".to_owned(),
                "Updated-Master-Passphrase-2027!".to_owned(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.security_lock_now_for_test(cx));
    });
    cx.run_until_parked();
    click(cx, "security.locked.unlock");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_unlock_local_master("Correct-Horse-Battery-2026!".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_locked_for_test()),
        "old passphrase rejected after change"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_unlock_local_master(
                "Updated-Master-Passphrase-2027!".to_owned(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).security_locked_for_test()));

    // 5. Disable local master passphrase cleanly removes vault-local-master.json and keeps Vault open.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_submit_disable_local_master(
                "Updated-Master-Passphrase-2027!".to_owned(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).security_local_master_configured_for_test()));
    assert!(!shellune_storage::LocalMasterStore::at(dir.path()).is_configured());
}

/// A rotation moves the chosen connections onto a newly generated key, keeps
/// the old key until the user decides otherwise, and shows the public key that
/// has to be deployed (R1).
#[gpui::test]
async fn rotating_a_key_moves_its_connections_and_keeps_the_old_key(cx: &mut TestAppContext) {
    let dir = TempDir::new("security-rotate");
    let (view, cx) = security_view(cx, &dir);
    let (previous, _, _) = generate_key_on_page(&view, cx, "Deploy");

    // One host bound to it through the host editor's own picker.
    click(cx, "hosts.view.all");
    click(cx, "hosts.new");
    type_into(cx, "hosts.field.name", "box");
    type_into(cx, "hosts.field.address", "127.0.0.1");
    clear_field(cx, "hosts.field.port", 2);
    type_into(cx, "hosts.field.port", "1");
    type_into(cx, "hosts.field.user", "ada");
    click(cx, "hosts.editor.tab.auth");
    click(cx, "hosts.auth.remote.method.managed-key");
    assert!(
        cx.debug_bounds("hosts.auth.managed.key.0").is_some(),
        "the key picker offers the vault's key"
    );
    click(cx, "hosts.auth.managed.key.0");
    click(cx, "hosts.save");
    cx.run_until_parked();

    // A refused rotation changes nothing: unchecking the only connection and
    // submitting leaves the dialog open with the reason.
    click(cx, "nav.hosts");
    click(cx, "hosts.view.vault");
    click(cx, "security.key.0");
    click(cx, "security.detail.action.1");
    click(cx, "security.dialog.rotate.host.box");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let refusal = cx.update(|_window, app| view.read(app).security_dialog_refusal_for_test());
    assert!(
        refusal.is_some_and(|reason| !reason.is_empty()),
        "a rotation with no connection chosen is refused"
    );
    click(cx, "security.dialog.cancel");
    cx.run_until_parked();
    let bound = cx.update(|_window, app| {
        view.read(app)
            .book()
            .hosts()
            .first()
            .and_then(|host| host.managed_key_id())
    });
    assert_eq!(
        bound,
        Some(previous),
        "the cancelled rotation moved nothing"
    );

    // The real rotation moves the host, keeps the old key and shows the public
    // key that has to be deployed.
    click(cx, "security.key.0");
    click(cx, "security.detail.action.1");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let keys = cx.update(|_window, app| view.read(app).security_keys_for_test());
    assert_eq!(keys.len(), 2, "the new key exists beside the kept old one");
    let new = keys
        .iter()
        .find(|(id, _, _)| *id != previous)
        .cloned()
        .expect("the new key has its own identity");
    let first_new = new.0;
    let bound = cx.update(|_window, app| {
        view.read(app)
            .book()
            .hosts()
            .first()
            .and_then(|host| host.managed_key_id())
    });
    assert_eq!(bound, Some(new.0), "the connection moved to the new key");
    assert!(
        cx.debug_bounds("security.rotation.result").is_some(),
        "the new public key is shown for deploying"
    );

    // Retiring on the next rotation deletes the old key once nothing uses it.
    click(cx, "security.rotation.dismiss");
    // The rows follow their names, so "Deploy 2" - the key the host uses now -
    // is the second row.
    click(cx, "security.key.1");
    click(cx, "security.detail.action.1");
    click(cx, "security.dialog.rotate.retire");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let keys = cx.update(|_window, app| view.read(app).security_keys_for_test());
    assert!(
        keys.iter().all(|(id, _, _)| *id != first_new),
        "the key the rotation retired is gone; deleting it was the rotation's own choice"
    );
    assert!(
        keys.iter().any(|(id, _, _)| *id == previous),
        "the first key is still there, kept by its own rotation's choice"
    );
}

/// Deleting a key its connections still use shows those connections first, and
/// a cancel changes nothing (R1).
#[gpui::test]
async fn deleting_a_referenced_key_shows_the_connections_and_needs_the_confirmation(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("security-delete");
    let (view, cx) = security_view(cx, &dir);
    generate_key_on_page(&view, cx, "Deploy");

    click(cx, "hosts.view.all");
    click(cx, "hosts.new");
    type_into(cx, "hosts.field.name", "box");
    type_into(cx, "hosts.field.address", "127.0.0.1");
    clear_field(cx, "hosts.field.port", 2);
    type_into(cx, "hosts.field.port", "1");
    type_into(cx, "hosts.field.user", "ada");
    click(cx, "hosts.editor.tab.auth");
    click(cx, "hosts.auth.remote.method.managed-key");
    click(cx, "hosts.auth.managed.key.0");
    click(cx, "hosts.save");
    cx.run_until_parked();

    click(cx, "nav.hosts");
    click(cx, "hosts.view.vault");
    click(cx, "security.key.0");
    click(cx, "security.detail.action.3");
    let dialog = bounds_of(cx, "security.dialog.delete-key");
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert!(
        dialog.size.width > px(0.0) && dialog.size.width <= viewport.width,
        "the delete question is drawn"
    );
    // The question names the connection that would lose its sign-in, which is
    // what the confirmation is about. Cancel changes nothing.
    click(cx, "security.dialog.cancel");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_keys_for_test())
            .len(),
        1,
        "a cancelled delete keeps the key"
    );

    // The confirmed delete clears the binding, so nothing is left that looks
    // usable and points at nothing.
    click(cx, "security.key.0");
    click(cx, "security.detail.action.3");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_keys_for_test())
            .is_empty(),
        "the confirmed delete removed the key"
    );
    let host = cx
        .update(|_window, app| view.read(app).book().hosts().first().cloned())
        .expect("the host itself is untouched");
    assert_eq!(host.managed_key_id(), None, "no dangling binding is left");
    assert_eq!(host.auth(), None, "the host asks for a sign-in again");
}

/// An export asks for a passphrase of its own, or for a second, explicit
/// acceptance of a plain file; the file it writes opens again with the
/// passphrase it was given (R1).
#[gpui::test]
async fn exporting_a_private_key_needs_its_own_passphrase_or_a_plain_risk_yes(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("security-export");
    let (view, cx) = security_view(cx, &dir);
    let (key, _, _) = generate_key_on_page(&view, cx, "Deploy");

    click(cx, "security.key.0");
    click(cx, "security.detail.action.2");

    // Without a passphrase typed twice, or without the second yes to a plain
    // file, the dialog refuses and nothing is written.
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let refusal = cx.update(|_window, app| view.read(app).security_dialog_refusal_for_test());
    assert!(
        refusal.is_some(),
        "an export without a passphrase is refused"
    );
    click(cx, "security.dialog.export.plain");
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let refusal = cx.update(|_window, app| view.read(app).security_dialog_refusal_for_test());
    assert_eq!(
        refusal.as_deref(),
        Some(copy::ENGLISH_SECURITY.export_plain_risk),
        "a plain export without its second yes is refused"
    );
    click(cx, "security.dialog.cancel");
    cx.run_until_parked();

    // The encrypted export this build writes opens again with the passphrase
    // it was given and no other.
    let target = dir.path().join("exported-key");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.security_export_to(
                key,
                target.clone(),
                Some(shellune_core::SecretString::new("export-passphrase")),
                cx,
            )
        })
    });
    cx.run_until_parked();
    let written = std::fs::read_to_string(&target).expect("the export was written");
    assert!(written.contains("BEGIN OPENSSH PRIVATE KEY"));
    let reopened =
        shellune_ssh::keys::import_private_key(&shellune_core::SecretString::new(written), None)
            .expect_err("an encrypted export needs its passphrase");
    assert_eq!(
        reopened,
        shellune_ssh::keys::ManagedKeyError::EncryptedWithoutPassphrase
    );
    shellune_ssh::keys::import_private_key(
        &shellune_core::SecretString::new(std::fs::read_to_string(&target).unwrap()),
        Some(&shellune_core::SecretString::new("export-passphrase")),
    )
    .expect("the export opens with the passphrase it was given");

    // The file is the owner's alone, and an export over a file with looser
    // permissions narrows it: the rename brings a fresh 0600 file, not the
    // mode the previous file happened to have.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&target)
            .expect("the export exists")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "a fresh export is readable by its owner alone"
        );
        let loose = dir.path().join("exported-again");
        {
            use std::io::Write as _;
            let mut file = std::fs::File::create(&loose).expect("the earlier file exists");
            writeln!(file, "an older, looser export").expect("written");
            let mut permissions = file
                .metadata()
                .expect("the earlier file has metadata")
                .permissions();
            permissions.set_mode(0o644);
            file.set_permissions(permissions).expect("loosened");
        }
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.security_export_to(
                    key,
                    loose.clone(),
                    Some(shellune_core::SecretString::new("export-passphrase")),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let mode = std::fs::metadata(&loose)
            .expect("the export exists")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "an export over a looser file narrows it to the owner alone"
        );
    }
}

#[gpui::test]
async fn desktop_unremembered_password_is_strictly_one_shot_on_save_and_connect_only(
    app_cx: &mut TestAppContext,
) {
    let dir = TempDir::new("desktop-ephemeral-secret-lifecycle");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let cred_id = shellune_storage::VaultStore::at(dir.path())
        .open(
            &shellune_storage::UnsealSource::LocalMachine,
            secrets.as_ref(),
        )
        .expect("load vault")
        .credentials()
        .next()
        .expect("cred")
        .meta()
        .id();

    // Seed one vault-backed RDP record so we can also exercise the busy desktop verification gate.
    let mut book = shellune_storage::HostBook::new();
    let mut gated_cfg =
        shellune_core::RdpConfig::new("Gated RDP", "127.0.0.1", Some("ops")).expect("rdp");
    gated_cfg.set_port(1).expect("closed port");
    gated_cfg.set_credential_id(Some(cred_id));
    let gated_rdp = shellune_core::ConnectionRecord::Rdp(gated_cfg);
    let gated_rdp_id = gated_rdp.id();
    book.insert_connection(gated_rdp).expect("insert gated rdp");
    dir.store().save(&book).expect("save hosts");

    let auth = Arc::new(
        shellune_storage::ScriptedAuthenticator::new(
            shellune_storage::BiometricCapability::Biometrics,
        )
        .script([Ok(()), Err(shellune_storage::BiometricError::Cancelled)]),
    );
    let mut ws = Workspace::new();
    ws.select(Destination::Hosts);
    let store = dir.store();
    let secrets_dyn: Arc<dyn shellune_storage::SecretStore> = secrets.clone();
    let (view, cx) = app_cx.add_window_view(move |_window, cx| {
        let mut v = ShelluneView::with_secrets_for_test(cx, ws, store, secrets_dyn);
        v.security_set_authenticator_for_test(auth);
        v.security_enable_lock_for_test(
            shellune_storage::LockPolicy::EverySensitiveOperation,
            15,
            cx,
        );
        v.security_unlock_for_test(cx);
        v
    });
    cx.simulate_resize(size(px(1280.0), px(900.0)));
    cx.run_until_parked();

    // 1. "Save" alone (`connection.save`) with Remember unticked MUST NOT store in `desktop_secrets`.
    let temp_rdp_id = save_desktop_password_form(
        cx,
        &view,
        "connection.protocol.rdp",
        "temp-only-save-secret",
        false,
    );
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).desktop_secret_count_for_test()),
        0,
        "clicking Save alone with Remember unticked must leave zero secrets in desktop_secrets"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).saved_secret_for_test(temp_rdp_id)),
        None,
        "unremembered password is never written to SecretStore"
    );

    // 2. While `gated_rdp` occupies desktop verification, clicking "Save & Connect" on `temp_rdp_id`
    //    hits the busy early-return in `open_desktop_connection_with_ephemeral` and MUST NOT leak `desktop_secrets`!
    cx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.security_hold_verify_for_test(true);
            v.connect_saved_connection(gated_rdp_id, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "nav.hosts");
    cx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.edit_connection_for_test(temp_rdp_id, cx);
        });
    });
    cx.run_until_parked();
    type_into(cx, "connection.field.secret", "busy-aborted-secret");
    click(cx, "connection.save_connect");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).desktop_secret_count_for_test()),
        0,
        "Save & Connect aborted by busy desktop verification must not leave any secret in desktop_secrets"
    );

    // Release the held verification, return to Hosts, and run normal "Save & Connect":
    // consumes the one-shot password immediately and leaves `desktop_secrets` empty afterwards!
    cx.update(|_window, app| view.update(app, |v, cx| v.security_release_verify_for_test(cx)));
    cx.run_until_parked();
    click(cx, "nav.hosts");
    cx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.edit_connection_for_test(temp_rdp_id, cx);
        });
    });
    cx.run_until_parked();
    type_into(cx, "connection.field.secret", "one-shot-rdp-secret");
    click(cx, "connection.save_connect");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).desktop_start_count_for_test()),
        1,
        "Save & Connect started the desktop session"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).desktop_secret_count_for_test()),
        0,
        "one-shot password was consumed immediately and leaves desktop_secrets empty for future sessions"
    );
}

#[gpui::test]
async fn a_copied_password_leaves_the_clipboard_and_a_shown_one_hides_by_itself(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-clipboard-clear");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_vault(&dir, &secrets);
    let (view, cx) = vault_window(cx, &dir, &secrets);
    click(cx, "nav.hosts");
    cx.simulate_resize(size(px(1280.0), px(840.0)));
    click(cx, "hosts.view.vault");
    cx.run_until_parked();
    let clipboard =
        |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());

    // A copied password is on the clipboard, and gone again after the wait.
    click(cx, "security.credential.copy-password.0");
    assert_eq!(clipboard(cx), Some("shared-secret-value".to_owned()));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(29));
    cx.run_until_parked();
    assert_eq!(
        clipboard(cx),
        Some("shared-secret-value".to_owned()),
        "the password stays for the whole wait"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_ne!(
        clipboard(cx),
        Some("shared-secret-value".to_owned()),
        "the clipboard forgets the password once the wait is over"
    );

    // Something the user copied since is never cleared.
    click(cx, "security.credential.copy-password.0");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("mine".to_owned()));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(31));
    cx.run_until_parked();
    assert_eq!(clipboard(cx), Some("mine".to_owned()));

    // A shown password hides itself; a second reveal restarts the wait.
    click(cx, "security.credential.0");
    click(cx, "security.detail.reveal");
    assert!(cx.update(|_window, app| view.read(app).security_password_shown_for_test()));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(20));
    cx.run_until_parked();
    click(cx, "security.detail.reveal");
    click(cx, "security.detail.reveal");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(20));
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).security_password_shown_for_test()),
        "the first reveal's timer does not hide the second reveal"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(11));
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).security_password_shown_for_test()),
        "a shown password hides by itself"
    );
}
