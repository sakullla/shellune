//! The identity question while its attempt changes under it.

use super::*;

#[gpui::test]
async fn identity_review_expires_on_a_new_prompt_and_preserves_trust_on_write_failure(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("review-failed-write");
    let book = seed(
        &dir.store(),
        vec![stored_host("web", "192.0.2.19", 22, "deploy", None)],
    );
    let host = &book.hosts()[0];
    let old = presented_key(4);
    let mut trust = shellune_storage::HostTrust::new();
    let key =
        shellune_storage::HostKey::new(old.algorithm, old.fingerprint.clone(), old.public_key)
            .unwrap();
    trust
        .accept(host.address(), 22, &key, 1_700_000_000)
        .unwrap();
    let store = TrustStore::at(dir.path());
    store.save(&trust).unwrap();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    click(cx, "hosts.row.0");
    let replace_prompt = |cx: &mut VisualTestContext, byte| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.show_remote_failure_for_test(
                    host,
                    &shellune_ssh::ConnectError::HostKeyChanged {
                        stored: old.fingerprint.clone(),
                        presented: presented_key(byte),
                    },
                    cx,
                );
            })
        });
        cx.run_until_parked();
    };
    replace_prompt(cx, 5);
    click(cx, "remote.identity.replace");
    assert!(cx.debug_bounds("remote.identity.confirm").is_some());
    replace_prompt(cx, 6);
    assert!(cx.debug_bounds("remote.identity.confirm").is_none());
    assert!(cx.debug_bounds("remote.retry").is_none());
    click(cx, "remote.identity.presented.copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(presented_key(6).fingerprint)
    );
    click(cx, "remote.identity.replace");

    // A directory at the destination reliably prevents an atomic rename,
    // including when these tests run under a privileged CI account.
    let path = store.path();
    let backup = dir.path().join("saved-keys");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    let toast = cx.debug_bounds("toast.0").unwrap();
    assert!(!toast.intersects(&cx.debug_bounds("remote.identity.confirm").unwrap()));
    assert!(cx.update(|_, app| {
        view.read(app)
            .toasts_for_test()
            .last()
            .is_some_and(|(_, detail)| detail.is_none())
    }));
    click(cx, "remote.identity.confirm");
    assert!(cx.debug_bounds("remote.identity.error").is_some());
    assert!(cx.debug_bounds("remote.identity.replace").is_some());
    assert!(cx.debug_bounds("remote.identity.confirm").is_none());
    cx.update(|_, app| {
        let view = view.read(app);
        assert_eq!(
            view.trust()
                .entry(host.address(), 22)
                .unwrap()
                .fingerprint(),
            old.fingerprint
        );
        assert!(view.remote_state().unwrap().status().failure().is_some());
        assert!(view.pane().is_none());
    });
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&backup, &path).unwrap();
}
