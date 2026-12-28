//! Reviewing the files the assistant wants to write.

use super::*;
use shellune_mcp::{SftpWriteDiff, SftpWritePreview};

fn connect_host_index(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    index: usize,
    banner: &[u8],
) -> SessionId {
    click(cx, "nav.hosts");
    let selector = match index {
        0 => "hosts.row.0",
        1 => "hosts.row.1",
        _ => panic!("unsupported host index {index}"),
    };
    click(cx, selector);
    let data = banner.to_vec();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(data),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.pump_remote_once(cx);
        });
    });
    cx.run_until_parked();
    let session = cx
        .update(|_window, app| view.read(app).active_session())
        .expect("connected session");
    cx.update(|_window, app| {
        if let Some(pane) = view.read(app).pane_for_test(session).cloned() {
            pane.update(app, |pane, cx| {
                pane.set_presentation(TerminalMode::Integrated, cx);
            });
        }
    });
    cx.run_until_parked();
    session
}

fn refresh_frame(cx: &mut VisualTestContext) {
    cx.refresh().expect("refresh test window");
    cx.run_until_parked();
}

#[gpui::test]
fn builtin_ai_sftp_write_approval_renders_all_diff_variants_live_rediff_and_deny_writes_nothing(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t9-ai-sftp-diff");
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "ops", None)],
    );
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"web ready\r\n");

    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);

    // 1. Modified file: line-level hunks, added/removed counters, live inline edit re-diff, Deny -> zero write.
    let old_cfg = "worker_processes 1;\nkeepalive_timeout 30;\n";
    let new_cfg = "worker_processes 4;\nkeepalive_timeout 65;\nserver_tokens off;\n";
    let preview = SftpWritePreview::modified(old_cfg.to_owned(), new_cfg);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/nginx.conf",
                new_cfg,
                preview,
                cx,
            );
        });
    });
    redraw(cx);

    assert!(cx.debug_bounds("ai.approval.card").is_some());
    assert!(cx.debug_bounds("ai.approval.diff").is_some());
    assert!(cx.debug_bounds("ai.approval.diff.hunk").is_some());
    assert!(cx.debug_bounds("ai.approval.diff.added").is_some());
    assert!(cx.debug_bounds("ai.approval.diff.removed").is_some());
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_pending_approval_risk_high_for_test()),
        Some(false)
    );

    // Edit inline and confirm SftpWriteDiff recomputes live.
    click(cx, "ai.approval.edit");
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.payload_editor").is_some());
    assert!(
        cx.debug_bounds("ai.approval.diff").is_some(),
        "live diff preview remains visible while editing inline"
    );
    let editor = cx
        .update(|_window, app| view.read(app).ai_pending_payload_editor_for_test())
        .expect("payload editor");
    cx.update(|_window, app| {
        editor.update(app, |area, cx| {
            area.replace_all(old_cfg, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    let live_diff = cx
        .update(|_window, app| view.read(app).ai_pending_sftp_diff_for_test())
        .expect("recomputed diff");
    assert!(
        matches!(live_diff, SftpWriteDiff::Modified(ref td) if td.is_empty()),
        "editing back to original must recompute an unchanged diff live, got {live_diff:?}"
    );
    assert!(cx.debug_bounds("ai.approval.diff.unchanged").is_some());

    // Deny -> clears approval with zero write.
    click(cx, "ai.approval.deny");
    refresh_frame(cx);
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .ai_pending_approval_risk_high_for_test()
            .is_none()),
        "deny must clear pending approval card"
    );
    assert!(
        cx.update(|_window, app| view.read(app).ai_pending_sftp_diff_for_test().is_none()),
        "deny must clear pending SFTP write diff"
    );

    // 2. NewFile summary + payload visible.
    let created = "export ENV=staging\nexport PORT=8080\n";
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/.env.staging",
                created,
                SftpWritePreview::new_file(created),
                cx,
            );
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.diff.new_file").is_some());
    assert!(cx.debug_bounds("ai.approval.payload").is_some());

    // 3. BinaryOrTooLarge warning (never fabricates empty diff).
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/blob.dat",
                "replacement",
                SftpWritePreview::binary_or_too_large(Some(512 * 1024)),
                cx,
            );
        });
    });
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.approval.diff.binary_or_large")
            .is_some()
    );
    assert!(
        matches!(
            cx.update(|_window, app| view.read(app).ai_pending_sftp_diff_for_test()),
            Some(SftpWriteDiff::BinaryOrTooLarge {
                remote_bytes: Some(524_288)
            })
        ),
        "BinaryOrTooLarge must never fabricate an empty/unchanged diff"
    );

    // 4. ReadFailed warning + high-risk `/etc/*` target.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/etc/nginx/nginx.conf",
                "user www-data;\n",
                SftpWritePreview::read_failed("permission denied"),
                cx,
            );
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.high_risk").is_some());
    assert!(cx.debug_bounds("ai.approval.diff.read_failed").is_some());
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_pending_approval_risk_high_for_test()),
        Some(true)
    );

    // 5. Everything that will be written is there without a press, however long: the body
    // scrolls, and the decision stays in the smallest window with the largest text (R9).
    let long = "listen 8080;\n".repeat(120);
    cx.simulate_resize(size(px(720.), px(480.)));
    for (path, preview) in [
        ("/var/app/new.conf", SftpWritePreview::new_file(&long)),
        (
            "/var/app/old.conf",
            SftpWritePreview::modified("listen 80;\n".to_owned(), &long),
        ),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_zoom_for_test(Zoom::Comfortable, cx);
                view.ai_present_sftp_write_approval_for_test(session, path, &long, preview, cx);
            });
        });
        redraw(cx);
        redraw(cx);
        let text = if path.ends_with("new.conf") {
            "ai.approval.payload"
        } else {
            "ai.approval.diff.hunks"
        };
        let body = bounds_of(cx, "ai.approval.body");
        let text = bounds_of(cx, text);
        assert!(
            text.size.height > px(120. * 14.),
            "{path}: every line: {text:?}"
        );
        assert_inside_bounds(bounds_of(cx, "ai.approval.target"), body, "target");
        let card = bounds_of(cx, "ai.approval.card");
        assert_inside_bounds(bounds_of(cx, "ai.approval.risk"), card, "risk");
        for button in ["ai.approval.deny", "ai.approval.approve"] {
            let button_bounds = bounds_of(cx, button);
            assert_fits_inside(button_bounds, size(px(720.), px(480.)), button);
            assert_inside_bounds(button_bounds, bounds_of(cx, "ai.approval.card"), button);
        }
    }

    // 6. On the full page, messages neither cover the decision nor move it, and Reject
    // takes its press (R9).
    cx.simulate_resize(size(px(1120.), px(720.)));
    refresh_frame(cx);
    click(cx, "nav.hosts");
    click(cx, "nav.ai");
    for (viewport, zoom) in [
        (size(px(1120.), px(720.)), Zoom::Regular),
        (size(px(720.), px(480.)), Zoom::Regular),
        (size(px(720.), px(480.)), Zoom::Comfortable),
    ] {
        for (files, card, buttons) in [
            (
                1,
                "ai.approval.card",
                ["ai.approval.deny", "ai.approval.approve"],
            ),
            (
                2,
                "ai.diff_review.card",
                ["ai.diff_review.deny_all", "ai.diff_review.apply_selected"],
            ),
        ] {
            for messages in 0..=3 {
                let case = format!("{card}, {viewport:?}, {zoom:?}, {messages} messages");
                cx.simulate_resize(viewport);
                cx.update(|_, app| {
                    view.update(app, |view, cx| {
                        view.set_zoom_for_test(zoom, cx);
                        view.clear_toasts_for_test(cx);
                        let preview = || SftpWritePreview::new_file(&long);
                        if files == 1 {
                            view.ai_present_sftp_write_approval_for_test(
                                session,
                                "/var/app/new.conf",
                                &long,
                                preview(),
                                cx,
                            );
                        } else {
                            let files = (0..files)
                                .map(|n| (format!("/var/app/{n}.conf"), long.clone(), preview()))
                                .collect();
                            view.ai_present_multi_file_approval_for_test(session, files, cx);
                        }
                    });
                });
                redraw(cx);
                redraw(cx);
                assert!(cx.debug_bounds("ai.fullscreen").is_some(), "{case}");
                let still = buttons.map(|button| bounds_of(cx, button));
                for bounds in still {
                    assert_fits_inside(bounds, viewport, &case);
                }
                for n in 0..messages {
                    cx.update(|_, app| {
                        view.update(app, |view, cx| {
                            let detail = Some("Connection lost. ".repeat(8));
                            view.toast_with_action(
                                Tone::Danger,
                                format!("Lost {n}"),
                                detail,
                                None,
                                cx,
                            );
                        });
                    });
                    redraw(cx);
                    redraw(cx);
                    if files == 1 {
                        // The target and the first lines of a command are read at once.
                        let body = bounds_of(cx, "ai.approval.body");
                        assert!(body.size.height >= px(48.0), "{case}: {body:?}");
                    }
                    // Half a pixel is the layout rounding to the screen's grid.
                    for (button, still) in buttons.into_iter().zip(still) {
                        let now = bounds_of(cx, button);
                        let moved = (now.origin - still.origin).magnitude();
                        assert!(
                            moved <= 0.5 && now.size == still.size,
                            "{case}, after {n}: {still:?} became {now:?}"
                        );
                    }
                }
                cx.simulate_click(still[0].center(), Modifiers::default());
                cx.run_until_parked();
                refresh_frame(cx);
                assert!(cx.debug_bounds(card).is_none(), "{case}: Reject answers");
            }
        }
    }
}

fn review_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    let host = stored_host("File review", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(dir, &["Local"], "http://127.0.0.1:9/v1");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"review terminal\r\n");
    cx.update(|_, app| view.update(app, |v, cx| v.open_ai_panel(cx)));
    cx.run_until_parked();
    (view, cx, session)
}

#[gpui::test]
fn file_review_never_resumes_approved_writes_on_a_new_session_generation(cx: &mut TestAppContext) {
    use shellune_storage::AiPlanStepStatus;
    let dir = TempDir::new("file-review-session-replaced");
    let (view, cx, session) = review_window(cx, &dir);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_run_interrupted_multi_file_queue_for_test(session, false, cx)
        })
    });
    redraw(cx);
    let messages = cx.update(|_, app| {
        let v = view.read(app);
        v.ai_history_messages_for_test(&v.ai_conversation_id_for_test())
    });
    let answer = messages.last().unwrap();
    let plan = answer.plan.as_ref().unwrap();
    assert_eq!(plan.steps[0].status, AiPlanStepStatus::Completed);
    let stale = crate::app::copy::tool_policy_ux::tool_policy_for(Locale::English).approval_stale;
    for i in 1..=2 {
        assert_eq!(plan.steps[i].status, AiPlanStepStatus::Skipped, "step {i}");
        assert_eq!(answer.tool_records[i].status, "skipped", "step {i}");
        assert_eq!(
            answer.tool_records[i].result_summary.as_deref(),
            Some(stale),
            "step {i}"
        );
    }
}
