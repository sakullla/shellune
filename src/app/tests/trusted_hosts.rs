//! The list of trusted host keys.

//! Trust decisions as seen from Settings, with two independent sources.
use super::*;
use shellune_storage::{
    HostKey, HostTrust, KdfParams, MemorySecrets, TrustStore, UnsealSource, VaultContent,
    VaultStore,
};

fn key(algorithm: &str, byte: u8) -> HostKey {
    HostKey::new(
        algorithm,
        shellune_core::sha256_fingerprint(&[byte; 32]).unwrap(),
        format!("AAAAfixture{byte}"),
    )
    .unwrap()
}

fn fixtures(count: usize) -> HostTrust {
    let mut records = HostTrust::new();
    for i in 0..count {
        records
            .accept(
                &format!("edge-{i:03}.example.org"),
                22,
                &key("ssh-ed25519", i as u8),
                1_700_000_000 + i as u64,
            )
            .unwrap();
    }
    records
}

fn save(dir: &TempDir, secrets: &Arc<MemorySecrets>, records: HostTrust) {
    let mut content = VaultContent::new();
    content.set_trust(records);
    VaultStore::at(dir.path())
        .save_records(
            &content,
            &[],
            &[UnsealSource::LocalMachine],
            KdfParams::new(8, 1, 1).unwrap(),
            secrets.as_ref(),
        )
        .unwrap();
}

fn reopen(dir: &TempDir, secrets: &Arc<MemorySecrets>) -> HostTrust {
    VaultStore::at(dir.path())
        .open(&UnsealSource::LocalMachine, secrets.as_ref())
        .unwrap()
        .trust()
        .clone()
}

fn trust_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    secrets: &Arc<MemorySecrets>,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let (view, cx) = vault_window(cx, dir, secrets);
    cx.simulate_resize(size(px(1120.), px(720.)));
    click(cx, "settings.category.security");
    click(cx, "settings.security.nav.host-trust");
    (view, cx)
}

#[gpui::test]
async fn trust_rechecks_the_vault_after_verification_without_touching_either_local_key(
    cx: &mut TestAppContext,
) {
    use shellune_storage::{BiometricCapability, LockPolicy, ScriptedAuthenticator};
    let dir = TempDir::new("trust-changes-during-verification");
    let secrets = Arc::new(MemorySecrets::new());
    let local = TrustStore::at(dir.path());
    let original = fixtures(2);
    local.save(&original).unwrap();
    save(&dir, &secrets, original.clone());
    let (view, cx) = trust_window(cx, &dir, &secrets);
    let auth =
        Arc::new(ScriptedAuthenticator::new(BiometricCapability::Biometrics).script([Ok(())]));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.security_lock_settings_for_test(LockPolicy::EverySensitiveOperation, cx);
            view.security_set_authenticator_for_test(auth.clone());
            view.security_hold_verify_for_test(true);
        })
    });
    // The two commands stay on the page in the smallest window with the largest text.
    for locale in [Locale::English, Locale::Chinese] {
        for zoom in Zoom::ALL {
            let window = size(px(720.), px(480.));
            cx.simulate_resize(window);
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                })
            });
            redraw(cx);
            let what = format!("{locale:?} {zoom:?}");
            let toolbar = bounds_of(cx, "security.trust.toolbar");
            assert_within_width(toolbar, window, &what);
            for part in ["search", "import", "export"] {
                let part = format!("security.trust.{part}");
                assert_inside_bounds(bounds_of(cx, &part), toolbar, &format!("{what}: {part}"));
            }
        }
    }
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::English);
            view.set_zoom_for_test(Zoom::Regular, cx);
        })
    });
    redraw(cx);
    // The right button and Shift+F10 open the same row menu, and Escape leaves the
    // keyboard on the list.
    let selected =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).trust_selection_for_test());
    right_click(cx, "security.trust.row.1");
    click(cx, "security.trust.menu.select");
    assert_eq!(selected(cx), 1);
    cx.simulate_keystrokes("shift-f10");
    assert!(cx.debug_bounds("security.trust.menu.delete").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("security.trust.menu.delete").is_none());
    cx.simulate_keystrokes("shift-f10");
    click(cx, "security.trust.menu.select");
    assert_eq!(selected(cx), 0);
    click(cx, "security.trust.select-all");
    click(cx, "security.trust.batch-delete");
    click(cx, "security.dialog.submit");
    assert!(cx.update(|_, app| view.read(app).security_verifying()));
    let mut changed = fixtures(1);
    changed
        .accept(
            "edge-001.example.org",
            22,
            &key("ssh-ed25519", 55),
            1_701_000_000,
        )
        .unwrap();
    save(&dir, &secrets, changed.clone());
    cx.update(|_, app| view.update(app, |v, cx| v.security_release_verify_for_test(cx)));
    cx.run_until_parked();
    assert_eq!(auth.verify_calls(), 1);
    assert_eq!(local.load().unwrap(), original);
    assert_eq!(reopen(&dir, &secrets), changed);
    assert!(cx.debug_bounds("security.notice").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).trust_selection_for_test()),
        0
    );
    click(cx, "security.trust.details.1");
    assert!(
        cx.debug_bounds("security.dialog.trust-details.local")
            .is_some()
    );
}

fn public_key(byte: u8) -> String {
    use base64::Engine as _;
    let data = [&b"\0\0\0\x0bssh-ed25519\0\0\0\x20"[..], &[byte; 32]].concat();
    format!(
        "ssh-ed25519 {}",
        base64::engine::general_purpose::STANDARD.encode(data)
    )
}

#[gpui::test]
async fn trust_changes_in_another_window_invalidate_import_and_removal(cx: &mut TestAppContext) {
    let dir = TempDir::new("trusted-concurrent-local");
    let secrets = Arc::new(MemorySecrets::new());
    let store = TrustStore::at(dir.path());
    store.save(&fixtures(1)).unwrap();
    let (view, cx) = trust_window(cx, &dir, &secrets);
    click(cx, "security.trust.delete.0");
    let mut changed = HostTrust::new();
    changed
        .accept(
            "edge-000.example.org",
            22,
            &key("ssh-ed25519", 50),
            1_712_222_222,
        )
        .unwrap();
    store.save(&changed).unwrap();
    click(cx, "security.dialog.submit");
    assert_eq!(store.load().unwrap(), changed);
    assert!(cx.debug_bounds("security.notice").is_some());
    let text = format!(
        "new.example.org {a}\nnext.example.org {b}",
        a = public_key(20),
        b = public_key(30)
    );
    cx.update(|_, app| view.update(app, |view, cx| view.preview_known_hosts_text(&text, cx)));
    cx.run_until_parked();
    changed
        .accept(
            "next.example.org",
            22,
            &key("ssh-ed25519", 51),
            1_713_333_333,
        )
        .unwrap();
    store.save(&changed).unwrap();
    click(cx, "security.dialog.submit");
    assert!(cx.debug_bounds("security.dialog.refusal").is_some());
    assert_eq!(store.load().unwrap(), changed, "no partial import");
    click(cx, "security.dialog.cancel");
    click(cx, "security.trust.select-all");
    click(cx, "security.trust.batch-delete");
    click(cx, "security.dialog.submit");
    assert!(store.load().unwrap().is_empty());
    assert!(cx.debug_bounds("security.trust.empty").is_some());
    assert!(!VaultStore::at(dir.path()).exists());
}
