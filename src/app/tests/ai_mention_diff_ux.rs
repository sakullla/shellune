//! Integration and regression tests for T9 (R7, R9, R10):
//! - AI `@` multi-context mention popover in both side panel and full-screen AI workspace
//!   (upward-anchored above bottom composer, searchable across other active sessions' recent
//!   output, current command blocks, Runbook notes, and desensitized host info; redacts
//!   secrets on attached chips; ignores email addresses & SSH targets; dismisses on Escape)
//! - Built-in AI `SftpWriteFile` approval card line-level `SftpWriteDiff` preview (Modified,
//!   NewFile, BinaryOrTooLarge, ReadFailed, live re-diff on inline edit, high-risk `/etc/*`
//!   recheck, and zero writes on Deny)
//! - External MCP `sftp_write_file` approval banner line-level `SftpWriteDiff` preview (all
//!   variants, live re-diff on inline edit, control/bidi sanitization, and Deny -> zero write)
//! - Matrix verification across `1120x720` & `1680x940`, EN & ZH, Dark & Light themes, plus
//!   R10 exclusion checks.

use super::*;
use crate::app::theme::ThemeChoice;
use shellune_core::NoteScope;
use shellune_mcp::{
    ApprovalContext, ApprovalDecision, ApprovalGate as _, ApprovalOperation, ApprovalRequest,
    EditedApprovalPayload, McpCallerInfo, SftpWriteDiff, SftpWritePreview, approval_channel,
};

const MENTION_SECRET: &str = "sk-proj-AbCdEf0123456789XyZaBcDeF";

fn connect_host_index(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    index: usize,
    banner: &[u8],
) -> SessionId {
    click(cx, "nav.hosts");
    let selector = match index {
        0 => "hosts.connect.0",
        1 => "hosts.connect.1",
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

fn focus_ai_prompt(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_ai_prompt_for_test(window, cx);
        });
    });
    cx.run_until_parked();
}

fn refresh_frame(cx: &mut VisualTestContext) {
    cx.refresh().expect("refresh test window");
    cx.run_until_parked();
}

fn set_ai_prompt_text(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, text: &str) {
    focus_ai_prompt(cx, view);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_prompt_for_test(text, cx);
        });
    });
    refresh_frame(cx);
}

fn feed_session(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
    bytes: &[u8],
) {
    cx.update(|_window, app| {
        if let Some(pane) = view.read(app).pane_for_test(session).cloned() {
            pane.update(app, |pane, cx| pane.feed_for_test(bytes, cx));
        }
    });
    redraw(cx);
}

#[gpui::test]
fn ai_mention_menu_anchors_upward_supports_cross_session_block_note_host_and_redacts_secrets(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t9-ai-mention-cross-session");
    let server = shellune_ai::testing::MockAiServer::start();
    let host_a = stored_host("web-a", "10.0.1.10", 22, "deploy", Some("prod"));
    let host_b = stored_host("db-b", "10.0.1.20", 22, "ops", Some("prod"));
    seed(&dir.store(), vec![host_a, host_b]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    // Seed one Runbook note on disk before opening the window.
    let mut note_book = shellune_core::NoteBook::new();
    note_book
        .create(
            "Nginx Incident Runbook",
            vec!["nginx".to_owned()],
            NoteScope::Global,
            "Check upstream keepalive timeouts and reload nginx.",
            1_700_000_000,
        )
        .expect("create note");
    shellune_storage::NoteStore::at(dir.path())
        .save(&note_book)
        .expect("save note store");

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // Connect Host B first, feed recent output containing a secret token.
    let session_b = connect_host_index(cx, &view, 1, b"db-b ready\r\n");
    feed_session(
        cx,
        &view,
        session_b,
        format!("postgres error: upstream auth token {MENTION_SECRET}\r\n").as_bytes(),
    );

    // Connect Host A (becomes active) and feed an OSC 133 command block.
    let session_a = connect_host_index(cx, &view, 0, b"web-a ready\r\n");
    feed_session(
        cx,
        &view,
        session_a,
        &block_bytes(
            "nginx -t",
            "syntax error in /etc/nginx/nginx.conf",
            "133;D;1",
        ),
    );

    // Open AI side panel on Host A.
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);

    // Typing `@` at line start opens the upward-anchored mention popover with all 4 categories.
    set_ai_prompt_text(cx, &view, "@");
    let menu_bounds = bounds_of(cx, "ai.mention_menu");
    let composer_bounds = bounds_of(cx, "ai.composer");
    assert!(
        menu_bounds.bottom() <= composer_bounds.top(),
        "mention menu ({menu_bounds:?}) must anchor upward above bottom composer ({composer_bounds:?})"
    );
    let items = cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        items
            .iter()
            .any(|(sel, title)| sel.starts_with("ai.mention.session.") && title.contains("db-b")),
        "expected other active session db-b in mention items: {items:?}"
    );
    assert!(
        items
            .iter()
            .any(|(sel, title)| sel.starts_with("ai.mention.block.") && title.contains("nginx -t")),
        "expected current command block in mention items: {items:?}"
    );
    assert!(
        items
            .iter()
            .any(|(sel, title)| sel.starts_with("ai.mention.note.")
                && title.contains("Nginx Incident Runbook")),
        "expected Runbook note in mention items: {items:?}"
    );
    assert!(
        items
            .iter()
            .any(|(sel, title)| sel.starts_with("ai.mention.host.") && title.contains("web-a")),
        "expected desensitized host info in mention items: {items:?}"
    );

    // Search for `db-b` and press Enter to attach other session's recent output chip.
    set_ai_prompt_text(cx, &view, "Compare @db-b");
    assert!(cx.debug_bounds("ai.mention_menu").is_some());
    cx.simulate_keystrokes("enter");
    refresh_frame(cx);
    assert!(
        cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app).is_empty()),
        "mention menu closes after selection"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("Compare ".to_owned()),
        "only the trailing @query token is removed"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        1
    );

    // Search for the Runbook note and click it.
    set_ai_prompt_text(cx, &view, "Compare with @Runbook");
    click(cx, "ai.mention.note.0");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        2
    );

    // Also attach desensitized host info via Tab key.
    set_ai_prompt_text(cx, &view, "Compare with @10.0.1.10");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        3
    );

    // Send the prompt to MockAiServer and verify cross-session output + note + host are
    // included while the secret from db-b is redacted and credentials are absent.
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Analyzed both hosts and runbook."],
    ));
    set_ai_prompt_text(cx, &view, "Diagnose this outage");
    click(cx, "ai.send");
    wait_for_ai_stream(cx, &view);
    let body = server
        .recorded_requests()
        .last()
        .map(|req| req.body.clone())
        .expect("model request recorded");
    assert!(
        body.contains("postgres error: upstream auth token"),
        "other session db-b output must be sent: {body}"
    );
    assert!(
        !body.contains(MENTION_SECRET),
        "secret from mentioned session must be redacted before sending: {body}"
    );
    assert!(
        body.contains("Nginx Incident Runbook"),
        "mentioned note must be sent: {body}"
    );
    assert!(
        body.contains("10.0.1.10"),
        "mentioned desensitized host metadata must be sent: {body}"
    );
    assert!(
        !body.contains("\"deploy\""),
        "host username must not leak in desensitized metadata: {body}"
    );

    // Verify `@` mention also anchors upward in Full-Screen AI workspace (`Destination::Ai`).
    click(cx, "ai.side.expand");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(destination_of(&view, cx), Destination::Ai);
    set_ai_prompt_text(cx, &view, "@");
    let fs_menu = bounds_of(cx, "ai.mention_menu");
    let fs_composer = bounds_of(cx, "ai.composer");
    assert!(
        fs_menu.bottom() <= fs_composer.top(),
        "fullscreen mention menu ({fs_menu:?}) must anchor upward above composer ({fs_composer:?})"
    );
}

#[gpui::test]
fn ai_mention_menu_ignores_emails_ssh_targets_and_dismisses_on_escape(cx: &mut TestAppContext) {
    let dir = TempDir::new("t9-ai-mention-emails");
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "ops", None)],
    );
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    let mut note_book = shellune_core::NoteBook::new();
    note_book
        .create("Secret Runbook", vec![], NoteScope::Global, "body", 100)
        .unwrap();
    shellune_storage::NoteStore::at(dir.path())
        .save(&note_book)
        .unwrap();

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let _session = connect_host_index(cx, &view, 0, b"web ready\r\n");

    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);

    // Ordinary emails and SSH targets must NEVER open the `@` mention menu.
    for normal_input in [
        "ops@example.com",
        "email user@example.com",
        "check root@10.0.0.1",
        "connect admin@web.internal:22",
    ] {
        set_ai_prompt_text(cx, &view, normal_input);
        assert!(
            cx.debug_bounds("ai.mention_menu").is_none(),
            "normal text {normal_input:?} must not trigger ai.mention_menu"
        );
    }

    // Bare `@` opens the menu; Escape dismisses only the menu without closing AI panel.
    set_ai_prompt_text(cx, &view, "@");
    assert!(cx.debug_bounds("ai.mention_menu").is_some());
    assert!(
        !cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app).is_empty()),
        "bare @ must populate mention candidates"
    );
    cx.simulate_keystrokes("escape");
    refresh_frame(cx);
    assert!(
        cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app).is_empty()),
        "Escape must dismiss the mention menu"
    );
    assert!(
        cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()),
        "Escape dismissed mention menu without closing AI side panel"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app)),
        Some("@".to_owned())
    );

    // Disabling Notes removes note items from `@` mention candidates.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_notes_enabled(false, cx);
        });
    });
    cx.run_until_parked();
    set_ai_prompt_text(cx, &view, "@Secret");
    let items = cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        items
            .iter()
            .all(|(sel, _)| !sel.starts_with("ai.mention.note.")),
        "disabled Notes module must not expose notes in @ mention menu: {items:?}"
    );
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
}

#[gpui::test]
fn mcp_sftp_write_approval_banner_renders_diff_variants_live_rediff_and_deny_writes_nothing(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = live_remote(cx, &view);

    let (gate, mut receiver) = approval_channel();
    let mut poll = std::task::Context::from_waker(std::task::Waker::noop());

    let push_sftp_approval = |remote_path: &str, content: &str, preview: SftpWritePreview| {
        gate.request_for_session_with_preview(
            ApprovalRequest {
                request_id: uuid::Uuid::new_v4(),
                caller: McpCallerInfo {
                    client_name: "claude-code".to_owned(),
                    client_version: Some("1.0".to_owned()),
                    session_id: "mcp-1".to_owned(),
                },
                operation: ApprovalOperation::SftpWriteFile {
                    session_id: session.to_string(),
                    session_label: "web".to_owned(),
                    remote_path: remote_path.to_owned(),
                    content: content.to_owned(),
                },
                timeout_secs: 120,
            },
            ApprovalContext::default(),
            None,
            Some(preview),
        )
    };

    // 1. Modified file + live edit re-diff + Deny -> zero writes.
    let old_text = "port = 8080\nlog_level = info\n";
    let new_text = "port = 9090\nlog_level = debug\nmetrics = true\n";
    let mut modified_fut = push_sftp_approval(
        "/etc/app/config.toml",
        new_text,
        SftpWritePreview::modified(old_text.to_owned(), new_text),
    );
    assert!(modified_fut.as_mut().poll(&mut poll).is_pending());
    let pending = receiver.try_recv().expect("pending sftp approval");
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending, cx)));
    redraw(cx);

    assert!(cx.debug_bounds("mcp.approval.high_risk").is_some());
    assert!(cx.debug_bounds("mcp.approval.diff").is_some());
    assert!(cx.debug_bounds("mcp.approval.diff.hunk").is_some());
    assert!(cx.debug_bounds("mcp.approval.diff.added").is_some());
    assert!(cx.debug_bounds("mcp.approval.diff.removed").is_some());

    // Enter inline edit mode, modify proposed text back to `old_text`, verify live diff updates.
    click(cx, "mcp.approval.edit");
    redraw(cx);
    assert!(cx.debug_bounds("mcp.approval.edit_input").is_some());
    assert!(cx.debug_bounds("mcp.approval.diff").is_some());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.mcp_set_approval_edit_text_for_test(old_text, cx)
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.debug_bounds("mcp.approval.diff.unchanged").is_some(),
        "live re-diff in MCP banner must reflect edited text immediately"
    );

    // Deny and confirm caller receives Denied (zero write).
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();
    let std::task::Poll::Ready(Ok(ApprovalDecision::Denied { .. })) =
        modified_fut.as_mut().poll(&mut poll)
    else {
        panic!("expected Denied decision on MCP sftp_write_file rejection");
    };

    // 2. NewFile -> approve with edit returns edited content.
    let initial_new = "hello\n";
    let mut new_fut = push_sftp_approval(
        "/tmp/new.txt",
        initial_new,
        SftpWritePreview::new_file(initial_new),
    );
    assert!(new_fut.as_mut().poll(&mut poll).is_pending());
    let pending_new = receiver.try_recv().unwrap();
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending_new, cx)));
    redraw(cx);
    assert!(cx.debug_bounds("mcp.approval.diff.new_file").is_some());
    click(cx, "mcp.approval.edit");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.mcp_set_approval_edit_text_for_test("hello\nworld\n", cx);
        });
    });
    cx.run_until_parked();
    click(cx, "mcp.approval.approve");
    cx.run_until_parked();
    let std::task::Poll::Ready(Ok(ApprovalDecision::ApprovedWithEdit(
        EditedApprovalPayload::SftpWriteFile { content },
    ))) = new_fut.as_mut().poll(&mut poll)
    else {
        panic!("expected ApprovedWithEdit with edited SFTP content");
    };
    assert_eq!(content, "hello\nworld\n");

    // 3. BinaryOrTooLarge & ReadFailed fallbacks.
    let mut bin_fut = push_sftp_approval(
        "/tmp/image.bin",
        "text",
        SftpWritePreview::binary_or_too_large(Some(400_000)),
    );
    assert!(bin_fut.as_mut().poll(&mut poll).is_pending());
    let pending_bin = receiver.try_recv().unwrap();
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending_bin, cx)));
    redraw(cx);
    assert!(
        cx.debug_bounds("mcp.approval.diff.binary_or_large")
            .is_some()
    );
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();

    let mut err_fut = push_sftp_approval(
        "/root/protected.conf",
        "text",
        SftpWritePreview::read_failed("permission denied"),
    );
    assert!(err_fut.as_mut().poll(&mut poll).is_pending());
    let pending_err = receiver.try_recv().unwrap();
    cx.update(|_, app| view.update(app, |v, cx| v.mcp_push_approval_for_test(pending_err, cx)));
    redraw(cx);
    assert!(cx.debug_bounds("mcp.approval.diff.read_failed").is_some());
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();
}

#[gpui::test]
fn mention_and_diff_fit_both_desktop_layouts_languages_and_themes(cx: &mut TestAppContext) {
    let dir = TempDir::new("t9-matrix-layout");
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![
            stored_host("web-a", "10.0.1.1", 22, "ops", None),
            stored_host("db-b", "10.0.1.2", 22, "ops", None),
        ],
    );
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let _session_b = connect_host_index(cx, &view, 1, b"db-b ready\r\n");
    let session_a = connect_host_index(cx, &view, 0, b"web-a ready\r\n");
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();

    let sizes = [
        ("standard", size(px(1120.0), px(720.0))),
        ("wide", wide_representative_window()),
    ];
    let locales = [Locale::English, Locale::Chinese];
    let themes = [ThemeChoice::Dark, ThemeChoice::Light];

    for (size_name, win_size) in sizes {
        cx.simulate_resize(win_size);
        for locale in locales {
            for theme_choice in themes {
                cx.update(|_window, app| {
                    view.update(app, |view, cx| {
                        view.workspace_mut_for_test().set_locale(locale);
                        view.set_theme_choice_for_test(theme_choice, cx);
                    });
                });
                cx.run_until_parked();
                redraw(cx);

                // Verify R10: single left navigation rail, no dual persistent activity bar.
                assert!(
                    cx.debug_bounds("activity_bar.right").is_none(),
                    "R10 violation: no right persistent activity bar"
                );

                // Verify `@` mention popover stays upward and inside viewport.
                set_ai_prompt_text(cx, &view, "@");
                let menu = bounds_of(cx, "ai.mention_menu");
                let composer = bounds_of(cx, "ai.composer");
                assert!(
                    menu.bottom() <= composer.top(),
                    "{size_name}/{locale:?}/{theme_choice:?}: mention menu ({menu:?}) must stay above composer ({composer:?})"
                );
                assert!(
                    menu.left() >= px(-1.0)
                        && menu.right() <= win_size.width + px(1.0)
                        && menu.top() >= px(-1.0),
                    "{size_name}/{locale:?}/{theme_choice:?}: mention menu ({menu:?}) out of viewport ({win_size:?})"
                );
                set_ai_prompt_text(cx, &view, "");

                // Verify SFTP write diff approval card & decision buttons stay inside viewport.
                let preview = SftpWritePreview::modified("old = 1\n".to_owned(), "old = 2\n");
                cx.update(|_window, app| {
                    view.update(app, |view, cx| {
                        view.ai_present_sftp_write_approval_for_test(
                            session_a,
                            "/var/app/cfg.ini",
                            "old = 2\n",
                            preview,
                            cx,
                        );
                    });
                });
                redraw(cx);
                let card = bounds_of(cx, "ai.approval.card");
                let diff = bounds_of(cx, "ai.approval.diff");
                let approve = bounds_of(cx, "ai.approval.approve");
                let deny = bounds_of(cx, "ai.approval.deny");
                assert!(
                    card.right() <= win_size.width + px(1.0)
                        && diff.size.height > px(0.0)
                        && approve.bottom() <= win_size.height + px(1.0)
                        && deny.bottom() <= win_size.height + px(1.0),
                    "{size_name}/{locale:?}/{theme_choice:?}: approval card/buttons clipped: card={card:?} approve={approve:?} deny={deny:?} win={win_size:?}"
                );
                click(cx, "ai.approval.deny");
                cx.run_until_parked();
            }
        }
    }
}

#[gpui::test]
fn ai_mention_keyboard_navigation_scrolls_and_resets_the_popover(cx: &mut TestAppContext) {
    let dir = TempDir::new("t9-ai-mention-scroll");
    let server = shellune_ai::testing::MockAiServer::start();
    let host_a = stored_host("web-a", "10.0.1.10", 22, "deploy", Some("prod"));
    let host_b = stored_host("db-b", "10.0.1.20", 22, "ops", Some("prod"));
    seed(&dir.store(), vec![host_a, host_b]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    // Seed enough Runbook notes so both the full and `@Runbook`-filtered lists overflow the popover height.
    let mut note_book = shellune_core::NoteBook::new();
    for idx in 1..=12 {
        note_book
            .create(
                format!("Runbook Note {idx}"),
                vec!["ops".to_owned()],
                NoteScope::Global,
                format!("Procedure body {idx}"),
                1_700_000_000 + idx as u64,
            )
            .expect("create note");
    }
    shellune_storage::NoteStore::at(dir.path())
        .save(&note_book)
        .expect("save note store");

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();

    let _session_b = connect_host_index(cx, &view, 1, b"db-b ready\r\n");
    let session_a = connect_host_index(cx, &view, 0, b"web-a ready\r\n");
    feed_session(
        cx,
        &view,
        session_a,
        &block_bytes("systemctl status nginx", "active (running)", "133;D;0"),
    );

    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();
    redraw(cx);

    set_ai_prompt_text(cx, &view, "@");
    let items = cx.update(|_window, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        items.len() >= 10,
        "expected >= 10 mention items across categories to overflow the suggestion list, got {}",
        items.len()
    );
    // Child index must account for category header divs (at least 1 header before item 0,
    // and >= 4 headers across Session + CommandBlock + Note + Host before the last item).
    let (first_child, last_child) = cx.update(|_window, app| {
        let v = view.read(app);
        (
            v.ai_mention_child_index_for_test(0, app),
            v.ai_mention_child_index_for_test(items.len() - 1, app),
        )
    });
    assert_eq!(
        first_child, 1,
        "first item sits after the first category header"
    );
    assert!(
        last_child >= items.len() + 3,
        "last item child index ({last_child}) must include preceding category headers for {} items",
        items.len()
    );

    let list_bounds = bounds_of(cx, "ai.mention_menu.list");
    let last_idx = items.len() - 1;
    let initial_last = cx
        .update(|_window, app| {
            view.read(app)
                .ai_mention_item_screen_bounds_for_test(last_idx, app)
        })
        .expect("last mention item bounds");
    assert!(
        initial_last.bottom() > list_bounds.bottom(),
        "precondition: last item ({initial_last:?}) should start below the suggestion list viewport ({list_bounds:?})"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()),
        px(0.0)
    );

    // Navigate down to the last item via keyboard and verify the viewport scrolls to keep it visible.
    for _ in 0..items.len() - 1 {
        cx.simulate_keystrokes("down");
        refresh_frame(cx);
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_highlight_for_test()),
        items.len() - 1
    );
    let scrolled_y = cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test());
    assert!(
        scrolled_y < px(0.0),
        "pressing Down through overflowing mention list must scroll viewport, got {scrolled_y:?}"
    );
    let list_bounds_after_down = bounds_of(cx, "ai.mention_menu.list");
    let visible_last = cx
        .update(|_window, app| {
            view.read(app)
                .ai_mention_item_screen_bounds_for_test(last_idx, app)
        })
        .expect("last mention item bounds after scrolling down");
    assert!(
        visible_last.top() >= list_bounds_after_down.top() - px(1.0)
            && visible_last.bottom() <= list_bounds_after_down.bottom() + px(1.0),
        "highlighted last item ({visible_last:?}) must be scrolled inside mention list viewport ({list_bounds_after_down:?})"
    );

    // Navigate back up to item 0 and verify scroll returns to the top.
    for _ in 0..items.len() - 1 {
        cx.simulate_keystrokes("up");
        refresh_frame(cx);
    }
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_highlight_for_test()),
        0
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()),
        px(0.0),
        "navigating Up back to item 0 must scroll back to top"
    );
    let visible_first = cx
        .update(|_window, app| {
            view.read(app)
                .ai_mention_item_screen_bounds_for_test(0, app)
        })
        .expect("first mention item bounds after scrolling up");
    let list_bounds_after_up = bounds_of(cx, "ai.mention_menu.list");
    assert!(
        visible_first.top() >= list_bounds_after_up.top() - px(1.0)
            && visible_first.bottom() <= list_bounds_after_up.bottom() + px(1.0),
        "item 0 ({visible_first:?}) must be visible in viewport ({list_bounds_after_up:?})"
    );

    // Scroll down again, then verify changing the query resets both highlight and scroll to 0.
    for _ in 0..6 {
        cx.simulate_keystrokes("down");
        refresh_frame(cx);
    }
    assert!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()) < px(0.0)
    );
    set_ai_prompt_text(cx, &view, "@Runbook");
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_highlight_for_test()),
        0
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()),
        px(0.0),
        "changing @ query must reset mention scroll back to item 0"
    );

    // Scroll down inside the filtered note list, press Escape, and verify reset on reopen.
    for _ in 0..10 {
        cx.simulate_keystrokes("down");
        refresh_frame(cx);
    }
    assert!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()) < px(0.0)
    );
    cx.simulate_keystrokes("escape");
    refresh_frame(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()),
        px(0.0),
        "Escape dismissal must reset mention scroll to top"
    );

    // Reopen `@Runbook`, scroll down to a below-the-fold item, press Enter to attach, and verify reset.
    set_ai_prompt_text(cx, &view, "@Runbook ");
    set_ai_prompt_text(cx, &view, "@Runbook");
    for _ in 0..10 {
        cx.simulate_keystrokes("down");
        refresh_frame(cx);
    }
    assert!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()) < px(0.0)
    );
    cx.simulate_keystrokes("enter");
    refresh_frame(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
        1
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).ai_mention_scroll_offset_y_for_test()),
        px(0.0),
        "applying a mention item must reset mention scroll to top"
    );
}

#[gpui::test]
fn sftp_write_short_diff_on_long_file_omits_noop_expand_toggle_in_ai_and_mcp(
    cx: &mut TestAppContext,
) {
    // Build a long file (> 8 lines, > 400 chars) with only a 1-line edit so the diff has <= 24 rows.
    let mut old_lines = Vec::new();
    for i in 1..=30 {
        old_lines.push(format!(
            "setting_{i:02} = \"value_for_long_config_entry_{i:02}\""
        ));
    }
    let old_long_file = format!("{}\n", old_lines.join("\n"));
    let mut short_edit_lines = old_lines.clone();
    short_edit_lines[14] = "setting_15 = \"updated_single_line_value\"".to_owned();
    let short_diff_new_file = format!("{}\n", short_edit_lines.join("\n"));

    // Build a second edit changing all 30 lines so the diff itself has > 24 rows (truly expandable).
    let long_diff_new_file = format!(
        "{}\n",
        (1..=30)
            .map(|i| format!("setting_{i:02} = \"completely_rewritten_entry_{i:02}\""))
            .collect::<Vec<_>>()
            .join("\n")
    );

    // --- 1. Built-in AI approval card ---
    let dir = TempDir::new("t9-sftp-diff-expand-ai");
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

    // Short diff replacing long raw payload -> NO Expand/Collapse button.
    let short_preview = SftpWritePreview::modified(old_long_file.clone(), &short_diff_new_file);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/large.conf",
                &short_diff_new_file,
                short_preview,
                cx,
            );
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.diff").is_some());
    assert!(
        cx.debug_bounds("ai.approval.payload").is_none(),
        "non-truncated Modified diff replaces the raw payload well"
    );
    assert!(
        cx.debug_bounds("ai.approval.expand").is_none(),
        "short Modified diff on a long file must not show a no-op ai.approval.expand button"
    );

    // Long diff (> 24 rows) -> Expand/Collapse button MUST be shown.
    let long_preview = SftpWritePreview::modified(old_long_file.clone(), &long_diff_new_file);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/large.conf",
                &long_diff_new_file,
                long_preview,
                cx,
            );
        });
    });
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.approval.expand").is_some(),
        "long Modified diff (> 24 rows) must render ai.approval.expand"
    );

    // NewFile with long payload (raw payload well visible) -> Expand/Collapse button MUST be shown.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_present_sftp_write_approval_for_test(
                session,
                "/var/app/new_large.conf",
                &short_diff_new_file,
                SftpWritePreview::new_file(&short_diff_new_file),
                cx,
            );
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.payload").is_some());
    assert!(
        cx.debug_bounds("ai.approval.expand").is_some(),
        "NewFile with long payload well must keep ai.approval.expand"
    );

    // --- 2. MCP approval banner + keyboard stops ---
    let (gate, mut receiver) = approval_channel();
    let mut poll = std::task::Context::from_waker(std::task::Waker::noop());
    let push_mcp = |content: &str, preview: SftpWritePreview| {
        gate.request_for_session_with_preview(
            ApprovalRequest {
                request_id: uuid::Uuid::new_v4(),
                caller: McpCallerInfo {
                    client_name: "claude-code".to_owned(),
                    client_version: Some("1.0".to_owned()),
                    session_id: "mcp-expand".to_owned(),
                },
                operation: ApprovalOperation::SftpWriteFile {
                    session_id: session.to_string(),
                    session_label: "web".to_owned(),
                    remote_path: "/var/app/large.conf".to_owned(),
                    content: content.to_owned(),
                },
                timeout_secs: 120,
            },
            ApprovalContext::default(),
            None,
            Some(preview),
        )
    };

    // Short diff on long file -> NO mcp.approval.expand button and NO McpStop::ApprovalExpand stop.
    let mut short_fut = push_mcp(
        &short_diff_new_file,
        SftpWritePreview::modified(old_long_file.clone(), &short_diff_new_file),
    );
    assert!(short_fut.as_mut().poll(&mut poll).is_pending());
    let pending_short = receiver.try_recv().unwrap();
    cx.update(|_, app| {
        view.update(app, |v, cx| v.mcp_push_approval_for_test(pending_short, cx));
    });
    redraw(cx);
    assert!(cx.debug_bounds("mcp.approval.diff").is_some());
    assert!(
        cx.debug_bounds("mcp.approval.expand").is_none(),
        "short Modified diff on a long file must not show a no-op mcp.approval.expand button"
    );
    assert!(
        !cx.update(|_, app| view.read(app).mcp_banner_has_expand_stop_for_test(app)),
        "McpStop::ApprovalExpand must not be included when Expand button is hidden"
    );
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();

    // Long diff (> 24 rows) -> mcp.approval.expand button AND McpStop::ApprovalExpand ARE present.
    let mut long_fut = push_mcp(
        &long_diff_new_file,
        SftpWritePreview::modified(old_long_file, &long_diff_new_file),
    );
    assert!(long_fut.as_mut().poll(&mut poll).is_pending());
    let pending_long = receiver.try_recv().unwrap();
    cx.update(|_, app| {
        view.update(app, |v, cx| v.mcp_push_approval_for_test(pending_long, cx));
    });
    redraw(cx);
    assert!(
        cx.debug_bounds("mcp.approval.expand").is_some(),
        "long Modified diff (> 24 rows) must render mcp.approval.expand"
    );
    assert!(
        cx.update(|_, app| view.read(app).mcp_banner_has_expand_stop_for_test(app)),
        "McpStop::ApprovalExpand must be included when diff is expandable"
    );
    click(cx, "mcp.approval.deny");
    cx.run_until_parked();
}

#[test]
fn diff_text_sanitization_and_r10_dependency_exclusions_hold() {
    // Control characters, ANSI escapes, and Unicode bidi overrides must be neutralized.
    let hostile = "safe\x1b[31mred\u{202E}evil\tindented";
    let sanitized = ShelluneView::sanitize_diff_text_for_test(hostile, 64);
    assert!(!sanitized.contains('\x1b'));
    assert!(!sanitized.contains('\u{202E}'));
    assert!(sanitized.contains("\\x1b"));
    assert!(sanitized.contains('\u{FFFD}'));
    assert!(sanitized.contains("    indented"));

    let long = "a".repeat(500);
    let truncated = ShelluneView::sanitize_diff_text_for_test(&long, 32);
    assert!(truncated.ends_with('…'));
    assert_eq!(truncated.chars().count(), 33);

    // R10: verify workspace and desktop Cargo manifests introduce zero WebView,
    // C-audio (cpal/alsa-sys/rodio), or forbidden heavy protocol dependencies.
    let root_toml =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let desktop_toml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/desktop/Cargo.toml"
    ))
    .unwrap();
    for forbidden in [
        "wry",
        "webview",
        "cpal",
        "rodio",
        "alsa-sys",
        "libpulse-sys",
    ] {
        assert!(
            !root_toml.contains(forbidden) && !desktop_toml.contains(forbidden),
            "R10 exclusion violated: forbidden dependency {forbidden:?} found in Cargo.toml"
        );
    }
}

#[gpui::test]
fn t7_ai_mentions_file_monitor_snippet_redaction_and_live_context_budget(cx: &mut TestAppContext) {
    let dir = TempDir::new("t7-ai-mentions-budget");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    // Seed one saved Snippet for @snippet mention.
    let mut snip_book = shellune_core::SnippetBook::new();
    let snip_id = snip_book
        .create(
            "Reload Nginx",
            "sudo nginx -t && sudo systemctl reload nginx",
        )
        .expect("create snippet");
    shellune_storage::SnippetStore::at(dir.path())
        .save(&snip_book)
        .expect("save snippet store");

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");

    // Seed live monitor data containing a secret token in a process command line.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(session);
            st.apply_processes(vec![shellune_core::monitor::ProcessEntry {
                pid: 412,
                ppid: Some(1),
                user: "www-data".to_owned(),
                state: "S".to_owned(),
                cpu_percent: Some(38.5),
                mem_percent: Some(12.2),
                rss_kib: Some(131_072),
                elapsed: Some("01:22:00".to_owned()),
                command: "worker".to_owned(),
                command_line: format!("worker --api-key={MENTION_SECRET}"),
            }]);
            v.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    // Verify Pure Chat exposes ZERO tools while Assistant exposes built-in + 3 monitor tools.
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(
            v.ai_tool_specs_for_mode(false).is_empty(),
            "Pure Chat must expose zero tools"
        );
        let assistant_tools: Vec<String> = v
            .ai_tool_specs_for_mode(true)
            .into_iter()
            .map(|t| t.name)
            .collect();
        for mon_tool in [
            "read_monitor_metrics",
            "list_monitor_processes",
            "list_monitor_runtime",
        ] {
            assert!(
                assistant_tools.iter().any(|n| n == mon_tool),
                "Assistant mode missing monitor tool {mon_tool}"
            );
        }
    });

    // @snippet mention filters to the seeded snippet and attaches it.
    set_ai_prompt_text(cx, &view, "@snippet");
    let snippet_items = cx.update(|_, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        snippet_items
            .iter()
            .any(|(sel, title)| sel.starts_with("ai.mention.snippet.") && title == "Reload Nginx"),
        "expected @snippet candidate: {snippet_items:?}"
    );
    cx.update(|_, app| {
        view.update(app, |v, cx| v.ai_attach_snippet(snip_id, cx));
    });
    redraw(cx);

    // @monitor mention offers Processes snapshot and attaches a ContextChip::Monitor with redaction!
    set_ai_prompt_text(cx, &view, "@monitor");
    let monitor_items = cx.update(|_, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        monitor_items
            .iter()
            .any(|(sel, _)| sel.starts_with("ai.mention.monitor.")),
        "expected @monitor candidates: {monitor_items:?}"
    );
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_attach_monitor_snapshot(
                Some(session),
                shellune_ai::MonitorContextKind::Processes,
                cx,
            );
        });
    });
    redraw(cx);

    // Attach a @file chip with a secret AND verify binary payloads are rejected cleanly.
    let binary_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let text_with_secret = format!("upstream_key={MENTION_SECRET}\nserver_name prod.example;");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            let before = v.ai_context_len_for_test();
            v.ai_attach_file_bytes_for_test(
                "/tmp/logo.png".to_owned(),
                shellune_ai::FileContextSource::Sftp,
                Some("prod-web".to_owned()),
                binary_bytes,
                cx,
            );
            assert_eq!(
                v.ai_context_len_for_test(),
                before,
                "binary @file must be rejected"
            );
            v.ai_attach_file_bytes_for_test(
                "/etc/nginx/conf.d/app.conf".to_owned(),
                shellune_ai::FileContextSource::Sftp,
                Some("prod-web".to_owned()),
                text_with_secret.as_bytes(),
                cx,
            );
            assert_eq!(v.ai_context_len_for_test(), before + 1);
        });
    });
    redraw(cx);

    // Verify ContextChip::is_redactable() powers redaction preview on BOTH @monitor (chip 1)
    // and @file (chip 2) chips!
    for sel in ["ai.chip.1", "ai.chip.2"] {
        click(cx, sel);
        redraw(cx);
        assert!(
            cx.debug_bounds("ai.chip.preview.redacted").is_some(),
            "redactable chip {sel} must render redaction count row via ContextChip::is_redactable()"
        );
        assert!(
            cx.debug_bounds("ai.chip.preview.unredact").is_some(),
            "redactable chip {sel} must render unredact toggle"
        );
    }

    // Verify live context-window usage meter renders and drops when removing a chip.
    set_ai_prompt_text(cx, &view, "Analyze the attached config and processes");
    assert!(
        cx.debug_bounds("ai.context.budget").is_some(),
        "live context budget meter must render in composer"
    );
    let used_before = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_context_budget_for(&conv, app).used_tokens
    });
    click(cx, "ai.chip.remove.2");
    redraw(cx);
    let used_after = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_context_budget_for(&conv, app).used_tokens
    });
    assert!(
        used_after < used_before,
        "removing a chip must lower live context budget ({used_after} < {used_before})"
    );
}

#[gpui::test]
fn t7_execution_plan_cancel_remaining_and_multi_file_diff_review_flow(cx: &mut TestAppContext) {
    let dir = TempDir::new("t7-plan-multifile-diff");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_present_plan_stream_for_test(session, cx);
        });
    });
    redraw(cx);

    // Execution Plan card with >= 2 steps renders live steps and Cancel Remaining action.
    assert!(cx.debug_bounds("ai.plan.card").is_some());
    assert!(cx.debug_bounds("ai.plan.step.0").is_some());
    assert!(cx.debug_bounds("ai.plan.step.1").is_some());
    assert!(cx.debug_bounds("ai.plan.step.2").is_some());
    assert!(cx.debug_bounds("ai.plan.cancel_remaining").is_some());

    click(cx, "ai.plan.cancel_remaining");
    redraw(cx);

    // Persisted assistant message retains completed step 0 and marks unexecuted steps Skipped!
    let msgs = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let plan = msgs
        .last()
        .and_then(|m| m.plan.as_ref())
        .expect("persisted plan on assistant message");
    assert!(plan.cancelled_remaining);
    assert_eq!(
        plan.steps[0].status,
        shellune_storage::AiPlanStepStatus::Completed
    );
    assert_eq!(
        plan.steps[1].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(
        plan.steps[2].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );

    // Multi-File Diff Review card groups >= 2 contiguous sftp_write_file calls.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_present_multi_file_approval_for_test(
                session,
                vec![
                    (
                        "/tmp/app.conf".to_owned(),
                        "port=8080\nworkers=4\n".to_owned(),
                        SftpWritePreview::modified(
                            "port=8080\nworkers=2\n".to_owned(),
                            "port=8080\nworkers=4\n",
                        ),
                    ),
                    (
                        "/etc/nginx/nginx.conf".to_owned(),
                        "worker_processes auto;\n".to_owned(),
                        SftpWritePreview::modified(
                            "worker_processes 1;\n".to_owned(),
                            "worker_processes auto;\n",
                        ),
                    ),
                ],
                cx,
            );
        });
    });
    redraw(cx);

    assert!(cx.debug_bounds("ai.diff_review.card").is_some());
    assert!(cx.debug_bounds("ai.diff_review.file.0").is_some());
    assert!(cx.debug_bounds("ai.diff_review.file.1").is_some());

    // Toggle file 0 rejected while keeping file 1 approved, then switch to file 1 and edit inline.
    click(cx, "ai.diff_review.toggle.0");
    click(cx, "ai.diff_review.file.1");
    redraw(cx);

    let (selected, summary) = cx
        .update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
        .expect("multi-file batch");
    assert_eq!(selected, 1);
    assert!(!summary[0].0, "file 0 toggled rejected");
    assert!(summary[1].0, "file 1 remains approved");
    assert!(
        summary[1].1,
        "/etc/nginx/nginx.conf must be flagged high-risk"
    );

    // Inline edit recomputes diff live!
    click(cx, "ai.diff_review.edit");
    redraw(cx);
    let editor = cx
        .update(|_, app| view.read(app).ai_multi_file_editor_for_test())
        .expect("multi-file editor");
    cx.update(|_, app| {
        editor.update(app, |area, cx| {
            area.replace_all("worker_processes 8;\nkeepalive_timeout 65;\n", cx);
        });
    });
    redraw(cx);
    let (_, after_edit) = cx
        .update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
        .expect("batch after edit");
    match &after_edit[1].2 {
        SftpWriteDiff::Modified(diff) => {
            assert_eq!(diff.added, 2, "live re-diff must reflect edited lines");
        }
        other => panic!("expected Modified diff after edit, got {other:?}"),
    }

    // Applying a modified high-risk file triggers the mandatory second confirmation (recheck)!
    click(cx, "ai.diff_review.apply_selected");
    redraw(cx);
    assert!(
        cx.debug_bounds("ai.diff_review.recheck").is_some(),
        "edited high-risk file in multi-file batch must trigger recheck before writing"
    );

    // Deny all clears the batch cleanly with zero writes.
    click(cx, "ai.diff_review.deny_all");
    redraw(cx);
    assert!(cx.update(|_, app| {
        view.read(app)
            .ai_multi_file_batch_summary_for_test()
            .is_none()
    }));
}

#[gpui::test]
fn t7_rejecting_one_step_in_multi_step_plan_aborts_remaining_as_skipped(cx: &mut TestAppContext) {
    let dir = TempDir::new("t7-reject-step-aborts-plan");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");

    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_seed_multi_step_rejection_for_test(session, cx);
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("ai.approval.deny").is_some());

    // Explicitly rejecting step 2 must immediately abort step 3 as Skipped while
    // preserving completed step 1!
    click(cx, "ai.approval.deny");
    redraw(cx);

    let msgs = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let msg = msgs.last().expect("persisted assistant message");
    let plan = msg
        .plan
        .as_ref()
        .expect("persisted multi-step execution plan");
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(
        plan.steps[0].status,
        shellune_storage::AiPlanStepStatus::Completed
    );
    assert_eq!(
        plan.steps[1].status,
        shellune_storage::AiPlanStepStatus::Denied
    );
    assert_eq!(
        plan.steps[2].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(msg.tool_records.len(), 3);
    assert_eq!(msg.tool_records[0].status, "ok");
    assert_eq!(msg.tool_records[1].status, "denied");
    assert_eq!(msg.tool_records[2].status, "skipped");
}

#[gpui::test]
fn t7_multi_file_queue_cancel_remaining_skips_unwritten_files_and_stops_preflight(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-multi-file-cancel-remaining");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");

    // 1. Mid-batch queue cancellation skips all remaining unwritten files without writing them.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_run_interrupted_multi_file_queue_for_test(session, true, cx);
        });
    });
    redraw(cx);

    let msgs = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let msg = msgs.last().expect("persisted message after queue cancel");
    let plan = msg.plan.as_ref().expect("persisted plan");
    assert_eq!(
        plan.steps[0].status,
        shellune_storage::AiPlanStepStatus::Completed
    );
    assert_eq!(
        plan.steps[1].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(
        plan.steps[2].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(msg.tool_records[0].status, "ok");
    assert_eq!(msg.tool_records[1].status, "skipped");
    assert_eq!(msg.tool_records[2].status, "skipped");

    // 2. Cancelling remaining steps while multi-file diff preflight is in flight must NEVER
    //    pop up the Multi-File Diff Review card over skipped steps.
    let started = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_start_and_cancel_multi_file_preflight_for_test(session, cx)
        })
    });
    assert!(
        started,
        "contiguous sftp_write_file batch must start preflight"
    );
    cx.run_until_parked();
    redraw(cx);

    assert!(
        cx.update(|_, app| {
            view.read(app)
                .ai_multi_file_batch_summary_for_test()
                .is_none()
        }),
        "cancelled preflight must not present Multi-File Diff Review card"
    );
    let msgs_after = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let plan_after = msgs_after
        .last()
        .and_then(|m| m.plan.as_ref())
        .expect("persisted plan after preflight cancel");
    assert_eq!(
        plan_after.steps[0].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(
        plan_after.steps[1].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
}

#[gpui::test]
fn t7_denying_multi_file_batch_aborts_pending_calls_as_skipped(cx: &mut TestAppContext) {
    let dir = TempDir::new("t7-deny-multi-file-aborts-pending");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");

    // 1. Clicking `Deny` on a Multi-File Diff Review batch inside a multi-step plan
    //    must abort queued subsequent `pending_calls` as `Skipped` (never running them!).
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_seed_multi_file_batch_with_followup_for_test(session, cx);
        });
    });
    redraw(cx);
    click(cx, "ai.diff_review.deny_all");
    redraw(cx);

    let msgs = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let msg = msgs.last().expect("persisted message after deny_all");
    let plan = msg.plan.as_ref().expect("persisted plan after deny_all");
    assert_eq!(plan.steps.len(), 4);
    assert_eq!(
        plan.steps[0].status,
        shellune_storage::AiPlanStepStatus::Completed
    );
    assert_eq!(
        plan.steps[1].status,
        shellune_storage::AiPlanStepStatus::Denied
    );
    assert_eq!(
        plan.steps[2].status,
        shellune_storage::AiPlanStepStatus::Denied
    );
    assert_eq!(
        plan.steps[3].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(msg.tool_records[3].status, "skipped");
    assert!(
        cx.debug_bounds("ai.approval.card").is_none(),
        "subsequent execute_command must NOT open an approval card after batch denial"
    );

    // 2. Rejecting all files individually and clicking `Apply selected (0)` must also abort
    //    remaining `pending_calls` as `Skipped`!
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_seed_multi_file_batch_with_followup_for_test(session, cx);
        });
    });
    redraw(cx);
    click(cx, "ai.diff_review.reject_all");
    click(cx, "ai.diff_review.apply_selected");
    redraw(cx);

    let msgs2 = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let msg2 = msgs2
        .last()
        .expect("persisted message after all-rejected apply");
    let plan2 = msg2.plan.as_ref().expect("persisted plan after reject_all");
    assert_eq!(
        plan2.steps[0].status,
        shellune_storage::AiPlanStepStatus::Completed
    );
    assert_eq!(
        plan2.steps[1].status,
        shellune_storage::AiPlanStepStatus::Denied
    );
    assert_eq!(
        plan2.steps[2].status,
        shellune_storage::AiPlanStepStatus::Denied
    );
    assert_eq!(
        plan2.steps[3].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(msg2.tool_records[3].status, "skipped");
}

#[gpui::test]
fn t7_single_file_sftp_preflight_cancel_remaining_never_presents_approval_card(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-single-preflight-cancel");
    let server = shellune_ai::testing::MockAiServer::start();
    let host = stored_host("prod-web", "10.0.1.10", 22, "deploy", Some("prod"));
    seed(&dir.store(), vec![host]);
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = connect_host_index(cx, &view, 0, b"prod-web ready\r\n");

    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.ai_start_and_cancel_single_sftp_preflight_for_test(session, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);

    assert!(
        cx.update(|_, app| view.read(app).ai_pending_sftp_diff_for_test().is_none()),
        "cancelled single-file SFTP preflight must NOT present an approval card"
    );
    assert!(cx.debug_bounds("ai.approval.approve").is_none());

    let msgs = cx.update(|_, app| {
        let v = view.read(app);
        let conv = v.ai_conversation_id_for_test();
        v.ai_history_messages_for_test(&conv)
    });
    let msg = msgs
        .last()
        .expect("persisted message after single preflight cancel");
    let plan = msg
        .plan
        .as_ref()
        .expect("persisted plan after single preflight cancel");
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(
        plan.steps[0].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(
        plan.steps[1].status,
        shellune_storage::AiPlanStepStatus::Skipped
    );
    assert_eq!(msg.tool_records.len(), 2);
    assert_eq!(msg.tool_records[0].status, "skipped");
    assert_eq!(msg.tool_records[1].status, "skipped");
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

fn show_review_batch(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, session: SessionId) {
    let items = (0..12)
        .map(|n| {
            let body = (0..42)
                .map(|i| format!("item_{n}_{i}=true\n"))
                .collect::<String>();
            let preview = SftpWritePreview::modified("old=true\n".to_owned(), &body);
            (
                format!("/srv/gateway/config/region-{n}.conf"),
                body,
                preview,
            )
        })
        .collect();
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_present_multi_file_approval_for_test(session, items, cx)
        })
    });
    redraw(cx);
}

#[gpui::test]
fn chat_file_review_separates_inspection_selection_and_decision(cx: &mut TestAppContext) {
    let dir = TempDir::new("review-keys");
    let (view, cx, session) = review_window(cx, &dir);
    show_review_batch(cx, &view, session);
    let summary = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
            .unwrap()
    };
    let approved = |cx: &mut VisualTestContext| summary(cx).1.iter().filter(|i| i.0).count();
    click(cx, "ai.diff_review.expand");
    focus_ai_prompt(cx, &view);
    tap(cx, "shift-tab");
    assert!(cx.update(|window, app| view.read(app).ai_deny_focused_for_test(window)));
    let actions = bounds_of(cx, "ai.diff_review.apply_selected");
    let card = bounds_of(cx, "ai.diff_review.card");
    let body = bounds_of(cx, "ai.diff_review.body");
    let hunks = bounds_of(cx, "ai.diff_review.diff.hunks");
    assert_inside_bounds(actions, card, "approve");
    assert!(actions.bottom() <= bounds_of(cx, "ai.composer").top());
    assert!(
        hunks.size.height > body.size.height * 2.,
        "the whole change belongs to the body: {hunks:?} vs {body:?}"
    );
    tap(cx, "end");
    redraw(cx);
    let last = bounds_of(cx, "ai.diff_review.diff.hunks");
    assert!(
        last.bottom() <= body.bottom() + px(1.) && last.bottom() > body.top(),
        "the final line is visible: {last:?} in {body:?}"
    );
    assert_eq!(actions, bounds_of(cx, "ai.diff_review.apply_selected"));
    click(cx, "ai.diff_review.file.1");
    assert_eq!(summary(cx).0, 1);
    assert_eq!(approved(cx), 12);
    let target = bounds_of(cx, "ai.diff_review.target");
    assert_inside_bounds(
        target,
        bounds_of(cx, "ai.diff_review.body"),
        "inspect from the start",
    );
    tap(cx, "end");
    redraw(cx);
    assert_eq!(summary(cx).0, 11);
    assert_inside_bounds(
        bounds_of(cx, "ai.diff_review.file.11"),
        bounds_of(cx, "ai.diff_review.files"),
        "last file",
    );
    tap(cx, "space");
    assert!(!summary(cx).1[11].0);
    assert_eq!(approved(cx), 11);
    tap(cx, "up");
    assert_eq!(summary(cx).0, 10);
    assert!(summary(cx).1[10].0);
    tap(cx, "home");
    assert_eq!(summary(cx).0, 0);
    tap(cx, "escape");
    assert!(
        cx.update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
            .is_some()
    );
}

#[gpui::test]
fn file_review_discards_replaced_requests_same_count_swaps_and_late_edits(cx: &mut TestAppContext) {
    let dir = TempDir::new("file-review-replaced");
    let (view, cx, session) = review_window(cx, &dir);
    show_review_batch(cx, &view, session);
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).displayed_file_decision_for_test())
    };
    let pending = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
            .is_some()
    };
    let earlier = shown(cx);
    show_review_batch(cx, &view, session);
    cx.update(|_, app| view.update(app, earlier));
    assert!(pending(cx), "old request applied to a replacement");
    click(cx, "ai.diff_review.toggle.0");
    let first = shown(cx);
    click(cx, "ai.diff_review.toggle.1");
    click(cx, "ai.diff_review.toggle.0");
    cx.update(|_, app| view.update(app, first));
    assert!(pending(cx), "same approval count, different files");
    let unedited = shown(cx);
    click(cx, "ai.diff_review.edit");
    cx.update(|_, app| {
        let field = view.read(app).ai_multi_file_editor_for_test().unwrap();
        field.update(app, |field, cx| field.replace_all("host=changed\n", cx));
        view.update(app, unedited);
    });
    assert!(pending(cx), "a late edit was never shown in that preview");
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
        assert_eq!(plan.steps[i].status, AiPlanStepStatus::Skipped);
        assert_eq!(answer.tool_records[i].status, "skipped");
        assert_eq!(
            answer.tool_records[i].result_summary.as_deref(),
            Some(stale)
        );
    }
}

#[gpui::test]
fn a_mention_at_the_caret_keeps_following_lines_and_can_choose_an_unopened_host(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-mention-at-caret");
    seed(
        &dir.store(),
        vec![stored_host(
            "edge-api",
            "10.0.1.10",
            22,
            "deploy",
            Some("prod"),
        )],
    );
    let mut notes = shellune_core::NoteBook::new();
    for i in 0..64 {
        notes
            .create(
                format!("Runbook {i}"),
                vec![],
                NoteScope::Global,
                "recovery instructions",
                1234 + i,
            )
            .unwrap();
    }
    shellune_storage::NoteStore::at(dir.path())
        .save(&notes)
        .unwrap();
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    ai_with_replies(cx, &view, &[]);
    set_ai_prompt_text(cx, &view, "@");
    let items = cx.update(|_, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        items.iter().any(|(_, name)| name == "edge-api"),
        "many notes hid saved hosts"
    );
    assert!(items.iter().any(|(_, name)| name.starts_with("Runbook")));
    assert!(items.len() <= 36);
    set_ai_prompt_text(
        cx,
        &view,
        "检查 @edge-api\n下一行的内容必须保留，不得被引用覆盖。",
    );
    assert!(cx.debug_bounds("ai.mention_menu").is_none());
    tap(cx, "up");
    refresh_frame(cx);
    assert!(cx.debug_bounds("ai.mention_menu").is_some());
    tap(cx, "enter");
    refresh_frame(cx);
    type_here(cx, "延迟");
    cx.update(|_,app|{
        let v=view.read(app);
        assert_eq!(v.ai_prompt_text_for_test(app).as_deref(),Some("检查 延迟\n下一行的内容必须保留，不得被引用覆盖。"));
        assert!(matches!(v.ai_context_for_test().chips(),[shellune_ai::ContextChip::HostMetadata(meta)] if meta.name=="edge-api"));
        assert!(!v.ai_is_streaming_for_test());
    });
}

#[gpui::test]
fn chat_file_review_keeps_session_and_name_visible_and_toggles_one_target(cx: &mut TestAppContext) {
    let dir = TempDir::new("review-two-sessions");
    seed(
        &dir.store(),
        vec![
            stored_host("web-cluster-a", "10.0.1.10", 22, "deploy", None),
            stored_host("web-cluster-b", "10.0.1.11", 22, "deploy", None),
        ],
    );
    seed_plain_ai_providers(&dir, &["Local"], "http://127.0.0.1:9/v1");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(size(px(1120.), px(720.)));
    cx.run_until_parked();
    let a = connect_host_index(cx, &view, 0, b"server A\r\n");
    let b = connect_host_index(cx, &view, 1, b"server B\r\n");
    assert_ne!(a, b);
    cx.update(|_, app| view.update(app, |v, cx| v.open_ai_panel(cx)));
    cx.run_until_parked();
    let file = |id, name: &str| {
        (
            id,
            format!("/srv/app/{name}"),
            "new\n".into(),
            SftpWritePreview::new_file("new\n"),
        )
    };
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.ai_present_review_files(
                vec![
                    file(a, "app.conf"),
                    file(a, "log.conf"),
                    file(b, "app.conf"),
                ],
                cx,
            )
        })
    });
    redraw(cx);
    for idx in 0..3 {
        let row = bounds_of(cx, &format!("ai.diff_review.file.{idx}"));
        let host = bounds_of(cx, &format!("ai.diff_review.session.{idx}"));
        let name = bounds_of(cx, &format!("ai.diff_review.name.{idx}"));
        assert_inside_bounds(host, row, "session");
        assert_inside_bounds(name, row, "name");
        assert!(host.right() <= name.left() && name.size.width >= px(70.));
    }
    click(cx, "ai.diff_review.file.2");
    click(cx, "ai.diff_review.toggle.0");
    let (selected, items) = cx
        .update(|_, app| view.read(app).ai_multi_file_batch_summary_for_test())
        .unwrap();
    assert_eq!(selected, 2);
    assert_eq!(
        items.iter().map(|i| i.0).collect::<Vec<_>>(),
        [false, true, true]
    );
}

#[gpui::test]
fn monitor_mentions_keep_the_draft_until_a_current_sample_is_chosen(cx: &mut TestAppContext) {
    let dir = TempDir::new("chat-monitor-samples");
    let (view, cx, session) = review_window(cx, &dir);
    let prompt = "检查负载 @monitor";
    set_ai_prompt_text(cx, &view, prompt);
    click(cx, "ai.mention.monitor.open");
    assert!(cx.update(|_, app| view.read(app).monitor_side_panel_open_for_test()));
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(session)
                .apply_processes(Vec::new());
            cx.notify();
        })
    });
    refresh_frame(cx);
    assert!(cx.debug_bounds("ai.side_panel").is_some());
    focus_ai_prompt(cx, &view);
    let text = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .unwrap()
    };
    assert_eq!(text(cx), prompt);
    assert!(cx.debug_bounds("ai.mention.monitor.overview").is_none());
    click(cx, "ai.mention.monitor.processes");
    assert_eq!(text(cx).trim_end(), "检查负载");
    cx.update(|_, app| {
        let context = view.read(app).ai_context_for_test();
        assert!(matches!(context.chips(), [shellune_ai::ContextChip::Monitor(m)] if m.scope == shellune_ai::MonitorContextKind::Processes && m.captured_at_ms.is_some()));
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(session).begin_restart(shellune_core::monitor::now_unix_ms());
            cx.notify();
        });
    });
    set_ai_prompt_text(cx, &view, prompt);
    assert!(cx.debug_bounds("ai.mention.monitor.processes").is_none());
    assert!(cx.debug_bounds("ai.mention.monitor.open").is_some());
    assert_eq!(text(cx), prompt);
    set_ai_prompt_text(cx, &view, "/");
    let menu = bounds_of(cx, "ai.slash_menu");
    let composer = bounds_of(cx, "ai.composer");
    assert!(
        menu.bottom() <= composer.top() || menu.top() >= composer.bottom(),
        "split menu {menu:?}, input {composer:?}"
    );
    click(cx, "ai.slash.explain");
    assert!(!text(cx).is_empty() && text(cx) != "/");
    let split = bounds_of(cx, "right_dock.stacked");
    set_ai_prompt_text(cx, &view, "");
    show_review_batch(cx, &view, session);
    assert!(cx.debug_bounds("right_dock.tab.monitor").is_some());
    let panel = bounds_of(cx, "ai.side_panel");
    assert_inside_bounds(bounds_of(cx, "ai.diff_review.card"), panel, "review");
    assert_inside_bounds(bounds_of(cx, "ai.cancel"), panel, "composer action");
    click(cx, "ai.diff_review.deny_all");
    assert_eq!(bounds_of(cx, "right_dock.stacked"), split);
}
