//! Before a connection is trusted: host keys, sign-in questions and trusted X11.

use super::*;

fn host_prompt(host: &HostConfig, byte: u8) -> shellune_ssh::HostKeyPrompt {
    shellune_ssh::HostKeyPrompt {
        host: host.address().to_owned(),
        port: host.port().get(),
        presented: presented_key(byte),
    }
}

#[gpui::test]
async fn accepting_an_identity_writes_it_and_rejecting_writes_nothing(cx: &mut TestAppContext) {
    let accepted_dir = TempDir::new("remote-accept");
    let book = seed(
        &accepted_dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let host = book.hosts()[0].clone();
    let (view, cx) = hosts_view_with_trust(cx, &accepted_dir);
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_trust_prompt(host_prompt(&host, 4), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "remote.trust.accept");

    cx.update(|_window, app| {
        let trust = view.read(app).trust();
        let entry = trust
            .entry("10.0.0.5", 22)
            .expect("the accepted identity is stored");
        assert_eq!(entry.fingerprint(), presented_key(4).fingerprint);
        assert_eq!(entry.algorithm(), "ssh-ed25519");
    });
    let written = TrustStore::at(accepted_dir.path())
        .load()
        .expect("the trust file is readable");
    let comparable = HostKey::new(
        "ssh-ed25519",
        presented_key(4).fingerprint,
        presented_key(4).public_key,
    )
    .expect("a comparable identity");
    assert_eq!(
        written.verdict("10.0.0.5", 22, &comparable),
        shellune_storage::TrustVerdict::Trusted,
        "the decision survives a reload, which is what makes it a decision"
    );

    // The record was written because the attempt that asked the question used the
    // answer, so the answer must have reached it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let answers = cx.update(|_window, app| view.read(app).scripted_answers());
        if !answers.is_empty() {
            assert_eq!(
                answers,
                vec![shellune_ssh::TrustAnswer::Accept],
                "the decision reached the attempt that asked the question"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the acceptance never reached the attempt, so the record would be a claim              nothing used"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // The same question, answered with a refusal, must leave no record.
    let refused_dir = TempDir::new("remote-reject");
    let book = seed(
        &refused_dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let host = book.hosts()[0].clone();
    let (view, cx) = hosts_view_with_trust(cx, &refused_dir);
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_trust_prompt(host_prompt(&host, 5), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "remote.trust.reject");

    assert!(
        !refused_dir
            .path()
            .join(shellune_storage::TRUST_FILE_NAME)
            .exists(),
        "a refusal writes no trust record"
    );
    assert!(cx.debug_bounds("remote.failure").is_some());
    cx.update(|_window, app| {
        let view = view.read(app);
        assert!(
            view.pane().is_none(),
            "a refused identity opens no terminal"
        );
        let sessions = view.workspace().sessions();
        let session = sessions.items().last().expect("the attempt was recorded");
        assert!(
            matches!(
                session.state(),
                SessionState::Failed(shellune_core::SessionFailure::HostKeyRejected)
            ),
            "the session says the identity was rejected, got {:?}",
            session.state()
        );
    });
}

#[gpui::test]
async fn an_identity_accepted_after_the_attempt_ended_stores_nothing(cx: &mut TestAppContext) {
    let dir = TempDir::new("remote-undelivered");
    let book = seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let host = book.hosts()[0].clone();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_trust_prompt(host_prompt(&host, 9), cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("remote.trust").is_some(),
        "the question is on screen before it is answered"
    );

    // The attempt ends while the question is still up: the answer can no longer reach
    // a connection, so accepting must not leave a record behind.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.end_scripted_attempt(cx));
    });
    click(cx, "remote.trust.accept");
    cx.run_until_parked();

    let stored = TrustStore::at(dir.path())
        .load()
        .expect("the trust file, if it was written at all, is readable");
    assert!(
        stored.entry("10.0.0.5", 22).is_none(),
        "an answer nothing could use must not leave a trust record"
    );
    cx.update(|_window, app| {
        let view = view.read(app);
        assert!(
            view.trust().is_empty(),
            "the identity is not in the trust book either"
        );
        assert!(
            view.pane().is_none(),
            "an attempt that ended opens no terminal"
        );
        assert!(
            view.remote_state()
                .and_then(|state| state.status().failure().cloned())
                .is_some(),
            "the form says the decision could not be delivered"
        );
        let sessions = view.workspace().sessions();
        let session = sessions.items().last().expect("the attempt was recorded");
        assert!(
            matches!(
                session.state(),
                SessionState::Failed(shellune_core::SessionFailure::ConnectionFailed { .. })
            ),
            "an attempt that ended is not a refused identity, got {:?}",
            session.state()
        );
    });
    assert!(cx.debug_bounds("remote.failure").is_some());
}

#[gpui::test]
async fn a_changed_identity_can_be_forgotten_and_verified_again(cx: &mut TestAppContext) {
    let dir = TempDir::new("remote-changed-replace");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let old = presented_key(6);
    let mut trust = shellune_storage::HostTrust::new();
    trust
        .accept(
            "10.0.0.5",
            22,
            &shellune_storage::HostKey::new(old.algorithm, old.fingerprint.clone(), old.public_key)
                .expect("a well-formed identity"),
            1_700_000_000,
        )
        .expect("accepted");
    TrustStore::at(dir.path())
        .save(&trust)
        .expect("trust saved");
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.fail_remote_for_test(
                shellune_ssh::ConnectError::HostKeyChanged {
                    stored: old.fingerprint.clone(),
                    presented: presented_key(7),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();

    // Both fingerprints are on the card, so they can be compared before anything else.
    assert!(cx.debug_bounds("remote.identity.stored").is_some());
    assert!(cx.debug_bounds("remote.identity.presented").is_some());
    let change = cx.update(|_window, app| {
        view.read(app)
            .remote_state()
            .and_then(|panel| panel.status().failure())
            .and_then(|failure| failure.identity_change().cloned())
            .expect("the failure names the changed identity")
    });
    assert_eq!(change.address, "10.0.0.5");
    assert_eq!(change.port, 22);
    assert_eq!(change.presented, presented_key(7).fingerprint);

    click(cx, "remote.identity.replace");
    assert!(cx.debug_bounds("remote.identity.review").is_some());
    assert!(cx.debug_bounds("remote.identity.replace").is_none());
    let already_trusted = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(
                v.trust().entry("10.0.0.5", 22).unwrap().fingerprint(),
                old.fingerprint
            );
            assert!(v.remote_state().unwrap().status().failure().is_some());
        });
    };
    already_trusted(cx);
    click(cx, "remote.identity.keep");
    already_trusted(cx);
    assert!(cx.debug_bounds("remote.identity.confirm").is_none());
    click(cx, "remote.identity.replace");
    press_key(cx, "escape");
    already_trusted(cx);
    assert!(cx.debug_bounds("remote.identity.confirm").is_none());
    click(cx, "remote.identity.replace");
    click(cx, "remote.identity.confirm");
    cx.run_until_parked();
    cx.update(|_window, app| {
        let view = view.read(app);
        assert!(
            view.trust().entry("10.0.0.5", 22).is_none(),
            "the old record is gone, so the next attempt asks afresh"
        );
        assert!(
            view.trust().is_empty(),
            "nothing was trusted on the user's behalf"
        );
        assert!(
            view.remote_state()
                .is_some_and(|panel| panel.status().failure().is_none()),
            "the form connects again instead of staying on the failure"
        );
    });
}

#[gpui::test]
async fn remote_auth_challenge_honors_echo_flags_submits_cancels_and_wipes_fields(
    cx: &mut TestAppContext,
) {
    let (view, cx, _dir) =
        dialog_view(cx, vec![stored_host("web", "127.0.0.1", 1, "deploy", None)]);

    // 1. Submit path: 2 prompts (echo=true unmasked, echo=false masked).
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "MFA Check".to_owned(),
                        instructions: "Provide tag and TOTP code.".to_owned(),
                        prompts: vec![
                            shellune_ssh::AuthChallengePrompt {
                                prompt: "Tag:".to_owned(),
                                echo: true,
                            },
                            shellune_ssh::AuthChallengePrompt {
                                prompt: "Code:".to_owned(),
                                echo: false,
                            },
                        ],
                    },
                )],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("remote.challenge").is_some(),
        "inline interactive challenge card is shown"
    );
    let (count, echo_masked, secret_masked) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.auth_challenge_field_count_for_test(),
            v.auth_challenge_field_masked_for_test(0, app),
            v.auth_challenge_field_masked_for_test(1, app),
        )
    });
    assert_eq!(count, 2);
    assert_eq!(
        echo_masked,
        Some(false),
        "echo=true prompt must be clear text"
    );
    assert_eq!(
        secret_masked,
        Some(true),
        "echo=false prompt must be masked"
    );

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auth_challenge_field_for_test(0, "ops", cx);
            view.set_auth_challenge_field_for_test(1, "123456", cx);
            view.submit_auth_challenge_for_test(cx);
        });
    });
    cx.run_until_parked();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let submitted = loop {
        let answers = cx.update(|_window, app| view.read(app).scripted_challenge_answers());
        if !answers.is_empty() {
            break answers;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(
        submitted,
        vec![Some(vec!["ops".to_owned(), "123456".to_owned()])]
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).auth_challenge_field_count_for_test()),
        0,
        "challenge fields are wiped and dropped immediately after submit"
    );

    // 2. Cancel path: delivers None and clears fields.
    click(cx, "nav.hosts");
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "MFA".to_owned(),
                        instructions: String::new(),
                        prompts: vec![shellune_ssh::AuthChallengePrompt {
                            prompt: "Code:".to_owned(),
                            echo: false,
                        }],
                    },
                )],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auth_challenge_field_for_test(0, "never-sent", cx);
            view.cancel_auth_challenge_for_test(cx);
        });
    });
    cx.run_until_parked();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let cancelled = loop {
        let answers = cx.update(|_window, app| view.read(app).scripted_challenge_answers());
        if !answers.is_empty() {
            break answers;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(cancelled, vec![None]);
    assert_eq!(
        cx.update(|_window, app| view.read(app).auth_challenge_field_count_for_test()),
        0
    );
}

#[gpui::test]
async fn auth_challenge_fields_stay_isolated_across_background_events_and_tab_switches(
    cx: &mut TestAppContext,
) {
    let (view, cx, _dir) = dialog_view(
        cx,
        vec![
            stored_host("web-a", "127.0.0.1", 1, "deploy", None),
            stored_host("web-b", "127.0.0.2", 1, "deploy", None),
            stored_host("web-c", "127.0.0.3", 1, "deploy", None),
        ],
    );

    // 1. Start Host A with a 1-prompt masked challenge and type a secret into it.
    click(cx, "hosts.row.0");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "Host A MFA".to_owned(),
                        instructions: String::new(),
                        prompts: vec![shellune_ssh::AuthChallengePrompt {
                            prompt: "Code A:".to_owned(),
                            echo: false,
                        }],
                    },
                )],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let session_a = cx.update(|_window, app| view.read(app).active_session().expect("session A"));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auth_challenge_field_for_test(0, "secret-for-a", cx);
        });
    });

    // 2. Hide/park Host A and open Host B. Host A's typed secret must be wiped and never leak into B.
    click(cx, "remote.hide");
    assert_eq!(
        cx.update(|_window, app| view.read(app).auth_challenge_field_count_for_test()),
        0,
        "parking Host A must wipe and clear its challenge fields"
    );
    click(cx, "hosts.row.1");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "Host B MFA".to_owned(),
                        instructions: String::new(),
                        prompts: vec![
                            shellune_ssh::AuthChallengePrompt {
                                prompt: "Tag B:".to_owned(),
                                echo: true,
                            },
                            shellune_ssh::AuthChallengePrompt {
                                prompt: "Code B:".to_owned(),
                                echo: false,
                            },
                        ],
                    },
                )],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let session_b = cx.update(|_window, app| view.read(app).active_session().expect("session B"));
    assert_ne!(session_a, session_b);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auth_challenge_field_for_test(0, "tag-b", cx);
            view.set_auth_challenge_field_for_test(1, "otp-b", cx);
        });
    });

    // 3. Background Host A receives another AuthChallenge and then fails.
    // Focused Host B's challenge fields and in-progress input must remain completely intact.
    cx.update(|_window, app| {
        let v = view.read(app);
        assert!(v.push_scripted_for_test(
            session_a,
            shellune_ssh::RemoteEvent::AuthChallenge(shellune_ssh::AuthChallenge {
                name: "Host A Round 2".to_owned(),
                instructions: String::new(),
                prompts: vec![shellune_ssh::AuthChallengePrompt {
                    prompt: "Bg:".to_owned(),
                    echo: false,
                }],
            }),
        ));
    });
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let (count, t0, t1, m0, m1) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.auth_challenge_field_count_for_test(),
            v.auth_challenge_field_text_for_test(0, app),
            v.auth_challenge_field_text_for_test(1, app),
            v.auth_challenge_field_masked_for_test(0, app),
            v.auth_challenge_field_masked_for_test(1, app),
        )
    });
    assert_eq!(
        count, 2,
        "background challenge must not overwrite focused fields"
    );
    assert_eq!(t0.as_deref(), Some("tag-b"));
    assert_eq!(t1.as_deref(), Some("otp-b"));
    assert_eq!(m0, Some(false));
    assert_eq!(m1, Some(true));

    cx.update(|_window, app| {
        assert!(view.read(app).push_scripted_for_test(
            session_a,
            shellune_ssh::RemoteEvent::Failed(shellune_ssh::ConnectError::AuthRejected),
        ));
    });
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let (count, t0, t1) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.auth_challenge_field_count_for_test(),
            v.auth_challenge_field_text_for_test(0, app),
            v.auth_challenge_field_text_for_test(1, app),
        )
    });
    assert_eq!(count, 2, "background failure must not wipe focused fields");
    assert_eq!(t0.as_deref(), Some("tag-b"));
    assert_eq!(t1.as_deref(), Some("otp-b"));

    // 4. Open Host C waiting on a 1-prompt masked challenge, then switch tabs between C and B.
    click(cx, "remote.hide");
    click(cx, "hosts.row.2");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![shellune_ssh::RemoteEvent::AuthChallenge(
                    shellune_ssh::AuthChallenge {
                        name: "Host C MFA".to_owned(),
                        instructions: String::new(),
                        prompts: vec![shellune_ssh::AuthChallengePrompt {
                            prompt: "Code C:".to_owned(),
                            echo: false,
                        }],
                    },
                )],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let session_c = cx.update(|_window, app| view.read(app).active_session().expect("session C"));
    assert_ne!(session_c, session_b);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auth_challenge_field_for_test(0, "secret-for-c", cx);
        });
    });

    // Directly switch from focused Host C to parked Host B via the in-modal attempt switcher:
    // must wipe Host C's secret and rebuild Host B's 2 fresh empty fields with (false, true) masking.
    click(cx, "attempt.row.1");
    cx.run_until_parked();
    let (count, t0, t1, m0, m1) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.auth_challenge_field_count_for_test(),
            v.auth_challenge_field_text_for_test(0, app),
            v.auth_challenge_field_text_for_test(1, app),
            v.auth_challenge_field_masked_for_test(0, app),
            v.auth_challenge_field_masked_for_test(1, app),
        )
    });
    assert_eq!(
        count, 2,
        "focusing parked Host B must rebuild its 2 challenge fields"
    );
    assert_eq!(
        t0.as_deref(),
        Some(""),
        "Host C secret must not leak into Host B"
    );
    assert_eq!(t1.as_deref(), Some(""));
    assert_eq!(m0, Some(false));
    assert_eq!(m1, Some(true));
    assert!(cx.debug_bounds("remote.challenge.prompt.0").is_some());
    assert!(cx.debug_bounds("remote.challenge.prompt.1").is_some());

    // Hide Host B and switch to Host C via the tab strip: must rebuild 1 fresh empty masked field.
    click(cx, "remote.hide");
    assert_eq!(
        cx.update(|_window, app| view.read(app).auth_challenge_field_count_for_test()),
        0,
        "hiding Host B must clear its challenge fields"
    );
    click(cx, "session.tab.2");
    cx.run_until_parked();
    let (count, t0, m0) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.auth_challenge_field_count_for_test(),
            v.auth_challenge_field_text_for_test(0, app),
            v.auth_challenge_field_masked_for_test(0, app),
        )
    });
    assert_eq!(
        count, 1,
        "focusing parked Host C must rebuild its 1 challenge field"
    );
    assert_eq!(t0.as_deref(), Some(""));
    assert_eq!(m0, Some(true));

    // Closing focused Host C clears its challenge fields immediately.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.close_session(session_c, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).auth_challenge_field_count_for_test()),
        0,
        "closing a focused session in ChallengingAuth must clear challenge fields"
    );
}

#[gpui::test]
async fn a_trusted_x11_connection_asks_before_it_dials(cx: &mut TestAppContext) {
    let (view, cx, _dir) =
        dialog_view(cx, vec![stored_host("web", "127.0.0.1", 1, "deploy", None)]);
    // The connection dialog has to show its whole form for a test to click the parts
    // of it that a small window puts below the fold.
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    click(cx, "hosts.row.0");
    let mode = cx.update(|_window, app| {
        view.read(app)
            .remote_state()
            .expect("the form is open")
            .x11()
    });
    assert_eq!(
        mode,
        X11Forwarding::Off,
        "a host saved without a choice forwards nothing"
    );

    // Changing the mode here is for this connection only.
    click(cx, "remote.more");
    click(cx, "remote.x11.trusted");
    assert!(
        cx.debug_bounds("remote.x11.warning").is_some(),
        "the form says what the trusted mode allows"
    );
    type_into(cx, "remote.password", "hunter2");
    click(cx, "remote.connect");
    assert!(
        cx.debug_bounds("remote.x11").is_some(),
        "the risks are asked about before anything is dialled"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        0,
        "nothing is connected until the question is answered"
    );

    // Closing the question connects nothing and keeps the mode out of the record.
    click(cx, "remote.x11.answer.cancel");
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .remote_state()
            .is_some_and(|panel| panel.status().x11_question().is_none())),
        "the question is gone once it was answered"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).book().hosts()[0].x11()),
        X11Forwarding::Off,
        "a per-connection choice does not change the saved host"
    );

    // The question comes back for the next attempt; accepting it dials once.
    type_into(cx, "remote.password", "hunter2");
    click(cx, "remote.connect");
    assert!(
        cx.debug_bounds("remote.x11").is_some(),
        "every trusted attempt asks again"
    );
    click(cx, "remote.x11.answer.trusted");
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        1,
        "accepting the risks starts the attempt that uses them"
    );
    // Its tab can already be closed during the loading delay.
    click(cx, "session.tab.close.0");
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        0
    );
}
