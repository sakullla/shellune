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
async fn trust_filter_keeps_hidden_selections_and_the_last_review_row_reachable(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("review-entire-trust-list");
    let secrets = Arc::new(MemorySecrets::new());
    save(&dir, &secrets, fixtures(256));
    let (view, cx) = trust_window(cx, &dir, &secrets);
    assert!(cx.debug_bounds("security.trust.host.0").is_some());
    assert!(cx.debug_bounds("security.trust.host.255").is_none());
    click(cx, "security.trust.select-all");
    let selected =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).trust_selection_for_test());
    assert_eq!(selected(cx), 256);
    type_into(cx, "security.trust.search", "edge-23 ssh-ed");
    assert_eq!(
        cx.update(|_, app| view.read(app).security_trust_rows_for_test(app).len()),
        10
    );
    assert!(cx.debug_bounds("security.trust.outside").is_some());
    click(cx, "security.trust.select-all");
    assert_eq!(selected(cx), 246);
    click(cx, "security.trust.select-all");
    assert_eq!(selected(cx), 256);
    type_into(cx, "security.trust.search", "not-found");
    assert!(cx.debug_bounds("security.trust.empty").is_some());
    assert!(cx.debug_bounds("security.trust.outside").is_some());
    click(cx, "security.trust.batch-delete");
    assert_eq!(
        cx.update(|_, app| view.read(app).trust_review_size_for_test()),
        Some(256)
    );
    assert!(cx.debug_bounds("security.dialog.trust.row.0").is_some());
    assert!(cx.debug_bounds("security.dialog.trust.row.255").is_none());
    let review = bounds_of(cx, "security.dialog.trust.review");
    let submit = bounds_of(cx, "security.dialog.submit");
    cx.simulate_mouse_move(review.center(), None, Modifiers::default());
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: review.center(),
        delta: gpui::ScrollDelta::Lines(point(0., -2000.)),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(review, bounds_of(cx, "security.dialog.trust.review"));
    assert_inside_bounds(
        bounds_of(cx, "security.dialog.trust.row.255"),
        review,
        "last reviewed host",
    );
    assert_eq!(submit, bounds_of(cx, "security.dialog.submit"));
    click(cx, "security.dialog.cancel");
    assert_eq!(reopen(&dir, &secrets).entries().len(), 256);
    click(cx, "security.trust.clear-selection");
    assert_eq!(selected(cx), 0);
    click(cx, "security.trust.reset");
    assert!(cx.debug_bounds("security.trust.host.0").is_some());
}

#[gpui::test]
async fn trust_keyboard_respects_marked_text_and_navigates_the_virtual_list(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("trust-keyboard-virtual");
    let secrets = Arc::new(MemorySecrets::new());
    save(&dir, &secrets, fixtures(180));
    let (view, cx) = trust_window(cx, &dir, &secrets);
    click(cx, "security.trust.search");
    let field = cx.update(|window, app| {
        let field = view.read(app).trust_search_for_test();
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "abc", None, window, cx)
        });
        field
    });
    cx.run_until_parked();
    for key in ["down", "tab", "enter", "escape"] {
        tap(cx, key);
        cx.update(|window, app| {
            assert!(field.read(app).focus_handle().is_focused(window));
            assert_eq!(view.read(app).security_trust_rows_for_test(app).len(), 180);
            assert!(!view.read(app).security_dialog_open());
        });
    }
    cx.update(|window, app| {
        field.update(app, |field, cx| {
            field.unmark_text(window, cx);
            field.set_text("", cx);
        })
    });
    cx.run_until_parked();
    tap(cx, "down");
    tap(cx, "end");
    assert_inside_bounds(
        bounds_of(cx, "security.trust.host.179"),
        bounds_of(cx, "security.trust.scroll"),
        "last host",
    );
    tap(cx, "space");
    assert_eq!(
        cx.update(|_, app| view.read(app).trust_selection_for_test()),
        1
    );
    tap(cx, &command_key("c"));
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|c| c.text())),
        Some(key("ssh-ed25519", 179).fingerprint)
    );
    tap(cx, "enter");
    assert!(cx.debug_bounds("security.dialog.trust-details").is_some());
    assert!(
        cx.debug_bounds("security.dialog.trust-details.randomart")
            .is_some()
    );
    tap(cx, "escape");
    assert!(!cx.update(|_, app| view.read(app).security_dialog_open()));
    tap(cx, "delete");
    assert_eq!(
        cx.update(|_, app| view.read(app).trust_review_size_for_test()),
        Some(1)
    );
    click(cx, "security.dialog.cancel");
    assert_eq!(reopen(&dir, &secrets).entries().len(), 180);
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

#[gpui::test]
async fn trust_removes_both_reviewed_keys_but_keeps_another_algorithm(cx: &mut TestAppContext) {
    let dir = TempDir::new("trust-different-copies");
    let secrets = Arc::new(MemorySecrets::new());
    let local = TrustStore::at(dir.path());
    let host = "edge-000.example.org";
    let other = key("ssh-ed25519", 56);
    let mut book = HostTrust::new();
    book.accept(host, 22, &other, 1_700_000_000).unwrap();
    book.accept(host, 22, &key("ssh-rsa", 57), 1_700_000_000)
        .unwrap();
    local.save(&book).unwrap();
    let mut vault = fixtures(1);
    vault
        .accept(host, 22, &key("ssh-rsa", 57), 1_700_000_000)
        .unwrap();
    save(&dir, &secrets, vault);
    let (view, cx) = trust_window(cx, &dir, &secrets);
    type_into(cx, "security.trust.search", &other.fingerprint);
    let rows = cx.update(|_, app| view.read(app).security_trust_rows_for_test(app));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3, key("ssh-ed25519", 0).fingerprint);
    click(cx, "security.trust.delete.0");
    assert!(cx.debug_bounds("security.dialog.trust.conflict").is_some());
    assert!(
        cx.debug_bounds("security.dialog.trust.alternate.0")
            .is_some()
    );
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    for remaining in [local.load().unwrap(), reopen(&dir, &secrets)] {
        assert_eq!(remaining.entries().len(), 1);
        assert!(remaining.entry_for(host, 22, "ssh-rsa").is_some());
    }
    assert!(cx.debug_bounds("security.trust.empty").is_some());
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
async fn trust_import_preview_groups_conflicts_and_only_commits_the_new_keys(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("known-hosts-preview");
    let secrets = Arc::new(MemorySecrets::new());
    save(&dir, &secrets, fixtures(1));
    let local = TrustStore::at(dir.path());
    let (view, cx) = trust_window(cx, &dir, &secrets);
    let text = format!(
        "new.example.org {key}\nnew.example.org {key}\nedge-000.example.org {other}\n@revoked blocked.example.org {blocked}\n*.org {key}\ninvalid",
        key = public_key(12),
        other = public_key(77),
        blocked = public_key(88)
    );
    let preview = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.update(app, |view, cx| view.preview_known_hosts_text(&text, cx)));
        cx.run_until_parked();
    };
    preview(cx);
    for selector in [
        "security.trust.import.new",
        "security.trust.import.duplicate",
        "security.trust.import.conflict",
        "security.trust.import.skipped",
    ] {
        assert_inside_bounds(
            bounds_of(cx, selector),
            bounds_of(cx, "security.dialog.known-hosts"),
            selector,
        );
        click(cx, selector);
        assert_inside_bounds(
            bounds_of(cx, "security.trust.import.row.0"),
            bounds_of(cx, "security.trust.import.rows"),
            selector,
        );
    }
    click(cx, "security.dialog.cancel");
    assert!(local.load().unwrap().is_empty());
    assert_eq!(reopen(&dir, &secrets), fixtures(1));
    preview(cx);
    click(cx, "security.dialog.submit");
    cx.run_until_parked();
    let result = local.load().unwrap();
    assert_eq!(result.entries().len(), 1);
    assert_eq!(result.entries()[0].host(), "new.example.org");
    let result = reopen(&dir, &secrets);
    assert_eq!(result.entries().len(), 2);
    assert_eq!(
        result.entry("edge-000.example.org", 22),
        fixtures(1).entry("edge-000.example.org", 22)
    );
    assert!(cx.debug_bounds("security.notice").is_some());
    preview(cx);
    assert!(cx.debug_bounds("security.trust.import.new").is_none());
    assert!(cx.debug_bounds("security.dialog.cancel").is_none());
    click(cx, "security.dialog.submit");
    assert!(cx.debug_bounds("security.dialog.known-hosts").is_none());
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

#[gpui::test]
async fn trust_export_failure_is_visible_and_a_malformed_file_cannot_clear_the_list(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("known-hosts-errors");
    let secrets = Arc::new(MemorySecrets::new());
    save(&dir, &secrets, fixtures(2));
    let (view, cx) = trust_window(cx, &dir, &secrets);
    let missing = dir.path().join("missing").join("known_hosts");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            assert!(view.security_export_known_hosts_to(missing, cx).is_err());
            assert!(view.security_notice_for_test().unwrap().1);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.notice").is_some());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.preview_known_hosts_text("# comment only\n", cx)
        })
    });
    cx.run_until_parked();
    assert!(!cx.update(|_, app| view.read(app).security_dialog_open()));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.preview_known_hosts_text("malformed\n", cx)
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("security.trust.import.skipped").is_some());
    assert!(cx.debug_bounds("security.trust.import.new").is_none());
    tap(cx, "escape");
    assert_eq!(reopen(&dir, &secrets), fixtures(2));
}
