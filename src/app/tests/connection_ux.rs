//! Exercises the connection card using the same window events as the user.
//! No network connection or personal trust database is used.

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
    click(cx, "hosts.connect.0");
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

#[gpui::test]
async fn remote_challenge_reveals_each_prompt_and_keeps_the_footer_in_place(
    cx: &mut TestAppContext,
) {
    let (view, cx, _dir) = dialog_view(
        cx,
        vec![stored_host("web", "192.0.2.21", 22, "deploy", None)],
    );
    click(cx, "hosts.connect.0");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "Sign-in verification".into(),
                        instructions: "Answer each prompt in order".into(),
                        prompts: (0..16)
                            .map(|i| shellune_ssh::AuthChallengePrompt {
                                prompt: format!("One-time response {}", i + 1),
                                echo: false,
                            })
                            .collect(),
                    },
                )],
                cx,
            );
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    // Measure scrolling independently of the card entrance animation.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            if view.workspace().motion() != Motion::Reduced {
                view.cycle_motion(cx);
            }
        })
    });
    cx.run_until_parked();
    let footer = cx.debug_bounds("remote.actions").unwrap();
    let header = cx.debug_bounds("remote.header").unwrap();
    let cancel = cx.debug_bounds("remote.challenge.cancel").unwrap();
    let submit = cx.debug_bounds("remote.challenge.submit").unwrap();
    assert!(submit.left() > cancel.right());
    let assert_current = |cx: &mut VisualTestContext, i| {
        let focused = cx.update(|window, app| window.focused_bounds(app)).unwrap();
        if i == 0 || i == 15 {
            let row = cx
                .debug_bounds(if i == 0 {
                    "remote.challenge.prompt.0"
                } else {
                    "remote.challenge.prompt.15"
                })
                .unwrap();
            assert!(
                row.contains(&focused.center()),
                "Field {i} expected. Row {row:?}, focused {focused:?}"
            );
        }
        assert!(
            focused.top() >= header.bottom(),
            "Field {i} scrolled above header"
        );
        assert!(focused.bottom() <= footer.top(), "Field {i} under footer");
        for (selector, expected) in [("remote.header", header), ("remote.actions", footer)] {
            let actual = cx.debug_bounds(selector).unwrap();
            assert!(
                (actual.top() - expected.top()).abs() <= px(1.0),
                "{selector} moved on row {i}: {actual:?} vs {expected:?}"
            );
            assert!((actual.bottom() - expected.bottom()).abs() <= px(1.0));
        }
        cx.update(|window, app| window.focused(app)).unwrap()
    };
    let mut forward = vec![assert_current(cx, 0)];
    for i in 1..16 {
        press_key(cx, if i % 2 == 0 { "tab" } else { "enter" });
        let current = assert_current(cx, i);
        assert!(!forward.contains(&current), "focus repeated at prompt {i}");
        forward.push(current);
    }
    for i in (0..15).rev() {
        press_key(cx, "shift-tab");
        assert_eq!(assert_current(cx, i), forward[i]);
    }
    click(cx, "remote.challenge.cancel");
    theme::set_motion(Motion::Full);
    assert_eq!(
        cx.update(|_, app| view.read(app).auth_challenge_field_count_for_test()),
        0
    );
}

#[gpui::test]
async fn remote_keyboard_walk_includes_credentials_disclosure_and_actions(cx: &mut TestAppContext) {
    let (_view, cx, _dir) = dialog_view(
        cx,
        vec![stored_host("web", "192.0.2.21", 22, "deploy", None)],
    );
    click(cx, "hosts.connect.0");
    click(cx, "remote.method.key-passphrase");
    let check = |cx: &mut VisualTestContext, selector: &'static str| {
        let row = cx.debug_bounds(selector).unwrap();
        let focused = cx.update(|window, app| window.focused_bounds(app)).unwrap();
        assert!(
            row.contains(&focused.center()),
            "Expected {selector} {row:?}, focused {focused:?}"
        );
    };
    check(cx, "remote.key");
    for field in [
        "remote.passphrase",
        "remote.more",
        "remote.cancel",
        "remote.connect",
        "remote.close",
    ] {
        press_key(cx, "tab");
        check(cx, field);
    }
    press_key(cx, "shift-tab");
    check(cx, "remote.connect");
}

fn show_quick_dialog(cx: &mut VisualTestContext) {
    click(cx, "header.primary");
    click(cx, "menu.quick");
    assert!(cx.debug_bounds("quick.dialog").is_some());
}

fn quick_field_focused(cx: &mut VisualTestContext, selector: &'static str) {
    let field = cx.debug_bounds(selector).unwrap();
    let focused = cx.update(|window, app| window.focused_bounds(app)).unwrap();
    assert!(
        field.contains(&focused.center()),
        "expected focus inside {selector} {field:?}, got {focused:?}"
    );
}

#[gpui::test]
async fn quick_connect_understands_combined_addresses_and_does_not_reuse_passwords(
    cx: &mut TestAppContext,
) {
    let (view, cx, _dir) = dialog_view(cx, Vec::new());
    show_quick_dialog(cx);
    type_into(cx, "quick.address", "ssh://ops@[2001:db8::13]:2222");
    press_key(cx, "tab");
    quick_field_focused(cx, "quick.port");
    assert_eq!(
        cx.update(|_, app| view.read(app).quick_address_text(app)),
        "2001:db8::13"
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).quick_user_text(app)),
        "ops"
    );
    press_key(cx, "tab");
    quick_field_focused(cx, "quick.user");
    press_key(cx, "tab");
    quick_field_focused(cx, "quick.password");
    type_here(cx, "first-attempt");
    click(cx, "quick.cancel");

    show_quick_dialog(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).quick_address_text(app)),
        ""
    );
    type_into(
        cx,
        "quick.address",
        "ssh -l deploy -p 2200 build.example.net",
    );
    // Preparing alone does not dial. A password remaining after cancel
    // would make this succeed.
    let prepare = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.update(app, |v, cx| v.prepare_quick_connection(cx)))
    };
    assert!(!prepare(cx));
    cx.run_until_parked();
    quick_field_focused(cx, "quick.password");
    assert!(cx.debug_bounds("quick.error").is_some());
    type_here(cx, "second-attempt");
    assert!(cx.debug_bounds("quick.error").is_none());
    assert!(prepare(cx));
    cx.run_until_parked();
    cx.update(|_, app| {
        let v = view.read(app);
        let panel = v.remote_state().unwrap();
        assert_eq!(panel.host().user(), "deploy");
        assert_eq!(panel.host().address(), "build.example.net");
        assert_eq!(panel.host().port().get(), 2200);
        assert_eq!(panel.password(), "second-attempt");
        assert!(v.book().hosts().is_empty());
    });
}

#[gpui::test]
async fn quick_connect_rejects_ambiguous_or_invalid_inputs_in_place(cx: &mut TestAppContext) {
    let (view, cx, _dir) = dialog_view(cx, Vec::new());
    show_quick_dialog(cx);
    type_into(cx, "quick.user", "deploy");
    type_into(cx, "quick.address", "other@host.internal:22");
    click(cx, "quick.connect");
    quick_field_focused(cx, "quick.address");
    assert_eq!(
        cx.update(|_, app| view.read(app).quick_address_text(app)),
        "other@host.internal:22"
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).quick_user_text(app)),
        "deploy"
    );
    assert!(cx.debug_bounds("quick.error").is_some());
    clear_field(cx, "quick.address", "other@host.internal:22".len());
    type_into(cx, "quick.address", "host.internal");
    clear_field(cx, "quick.port", 2);
    type_into(cx, "quick.port", "65536");
    click(cx, "quick.connect");
    quick_field_focused(cx, "quick.port");
    let error = bounds_of(cx, "quick.error");
    let port = bounds_of(cx, "quick.port");
    let user = bounds_of(cx, "quick.user");
    assert!(error.top() >= port.bottom() && error.bottom() <= user.top());
    press_key(cx, "backspace");
    assert!(cx.debug_bounds("quick.error").is_none());
    click(cx, "quick.method.key-passphrase");
    click(cx, "quick.connect");
    quick_field_focused(cx, "quick.key");
    type_here(cx, "/example/key");
    click(cx, "quick.connect");
    quick_field_focused(cx, "quick.passphrase");
    assert_eq!(
        cx.update(|_, app| view.read(app).pending_attempt_count()),
        0
    );
    press_key(cx, "escape");
    assert!(cx.debug_bounds("quick.dialog").is_none());
}

#[test]
fn quick_targets_cannot_expose_an_inline_password_as_a_user_name() {
    use crate::app::hosts::{
        QuickTargetParse, QuickTargetRejectReason, parse_quick_target_detailed,
    };
    for address in [
        "ssh://deploy:example@host",
        "deploy:example@host:22",
        "ssh deploy:example@host",
    ] {
        assert_eq!(
            parse_quick_target_detailed(address),
            QuickTargetParse::Rejected(QuickTargetRejectReason::InlinePassword)
        );
    }
}

#[gpui::test]
async fn direct_options_prefill_a_temporary_session_and_cancel_back_to_search(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("home-quick-options");
    seed(
        &dir.store(),
        vec![stored_host("edge", "192.0.2.24", 22, "ops", None)],
    );
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let query = "ops@192.0.2.24";
    type_into(cx, "hosts.search", query);
    let row = bounds_of(cx, "hosts.direct");
    for selector in [
        "hosts.direct.edit",
        "hosts.direct.connect",
        "hosts.direct.target",
        "hosts.direct.parsed",
    ] {
        assert_inside_bounds(bounds_of(cx, selector), row, selector);
    }
    click(cx, "hosts.direct.edit");
    quick_field_focused(cx, "quick.address");
    cx.update(|_, app| {
        let view = view.read(app);
        assert_eq!(view.quick_address_text(app), "192.0.2.24");
        assert_eq!(view.quick_user_text(app), "ops");
        assert_eq!(view.workspace().destination(), Destination::Hosts);
        assert_eq!(view.pending_attempt_count(), 0);
        assert_eq!(view.book().hosts().len(), 1);
    });
    click(cx, "quick.method.password");
    type_here(cx, "never-carry-across-addresses");
    click(cx, "quick.cancel");
    redraw(cx);
    quick_field_focused(cx, "hosts.search");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().search().to_owned()),
        query
    );

    clear_field(cx, "hosts.search", query.len());
    type_here(cx, "ssh -l deploy -p 2222 build.example.net");
    press_key(cx, "f2");
    quick_field_focused(cx, "quick.address");
    cx.update(|_, app| {
        assert!(view.update(app, |v, cx| v.prepare_quick_connection(cx)));
        let view = view.read(app);
        let form = view.remote_state().unwrap();
        assert_eq!(form.host().address(), "build.example.net");
        assert_eq!(form.host().user(), "deploy");
        assert_eq!(form.host().port().get(), 2222);
        assert!(form.password().is_empty());
        assert_eq!(view.pending_attempt_count(), 0);
        assert_eq!(view.book().hosts().len(), 1);
    });
}

#[gpui::test]
async fn a_rejected_ssh_string_cannot_implicitly_open_a_matching_record(cx: &mut TestAppContext) {
    let dir = TempDir::new("rejected-home-address");
    let query = "ssh ops@server.invalid echo";
    seed(
        &dir.store(),
        vec![stored_host(query, "192.0.2.5", 22, "ops", None)],
    );
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    type_into(cx, "hosts.search", query);
    assert!(cx.debug_bounds("hosts.direct.rejected").is_some());
    assert!(cx.debug_bounds("hosts.direct.edit").is_none());
    assert!(cx.debug_bounds("hosts.list.1").is_some());
    press_key(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).remote_state().is_none()));
    assert_eq!(
        cx.update(|_, app| view.read(app).pending_attempt_count()),
        0
    );
}
