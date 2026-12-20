//! GPUI integration tests for T7: SFTP external-edit auto-upload watching, conflict &
//! disconnect protection (R3), multi-format read-only preview, newest-first transfer queue
//! scroll-follow, send-path-to-terminal, and draggable column widths (R4).

use super::*;
use crate::app::files::columns::DEFAULT_SIZE_WIDTH;
use crate::app::files::preview::ImageZoom;
use shellune_core::{BrowseResponse, DirEntry, FileKind};
use shellune_ssh::{FileOpRequest, FileOpResponse, RemoteFileMeta};

fn set_remote_dir(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    channel: &FileAnswers,
    path: &str,
    entries: Vec<DirEntry>,
) {
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_list_at_for_test(id, FileSource::Remote, path, cx);
        });
    });
    vcx.run_until_parked();
    let req = channel.requests().last().expect("list request").request();
    channel
        .0
        .lock()
        .expect("lock")
        .answers
        .push(BrowseResponse::Listed {
            request: req,
            path: path.to_owned(),
            entries,
        });
    pump_files(vcx, view);
}

fn tiny_png_bytes() -> Vec<u8> {
    let mut img = image::RgbaImage::new(4, 3);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 40) as u8, (y * 60) as u8, 200, 255]);
    }
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode png");
    cursor.into_inner()
}

fn atomic_replace(target: &std::path::Path, content: &[u8]) {
    let staged = target.with_extension("atomic_tmp");
    std::fs::write(&staged, content).expect("write staged");
    std::fs::rename(&staged, target).expect("atomic rename");
}

#[gpui::test]
async fn r3_external_edit_auto_upload_noop_skip_pause_manual_and_conflict_paths(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/etc/app",
        vec![DirEntry::new("config.toml", FileKind::File, Some(12)).unwrap()],
    );

    // 1. Start external edit.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_external_edit(id, "config.toml", cx);
        });
    });
    vcx.run_until_parked();
    let (dl_req, temp_path) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&temp_path, b"port = 8080\n").expect("seed initial temp");
    let meta1 = RemoteFileMeta {
        size: 12,
        modified_unix: Some(1_700_000_000),
        permissions: Some(0o644),
    };
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: dl_req,
        remote_path: "/etc/app/config.toml".to_owned(),
        local_temp_path: temp_path.clone(),
        meta: meta1.clone(),
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.edit.bar").is_some());
    let ops_after_open = remote.op_requests().len();

    // 2. Atomic rename save with IDENTICAL bytes -> SHA-256 unchanged -> NO upload triggered.
    atomic_replace(&temp_path, b"port = 8080\n");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            assert!(v.poll_external_edits_for_test(cx));
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        remote.op_requests().len(),
        ops_after_open,
        "saving without content change must not upload"
    );

    // 3. Atomic rename save with MODIFIED content -> auto-uploads with conflict check (`force: false`).
    atomic_replace(&temp_path, b"port = 9090\n");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.poll_external_edits_for_test(cx);
        });
    });
    vcx.run_until_parked();
    let auto_up_req = match remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp {
            request,
            force,
            remote_path,
            ..
        }) => {
            assert!(!force, "auto-upload must enforce remote conflict guard");
            assert_eq!(remote_path, "/etc/app/config.toml");
            *request
        }
        other => panic!("expected auto UploadFromTemp, got {other:?}"),
    };
    let meta2 = RemoteFileMeta {
        size: 12,
        modified_unix: Some(1_700_000_010),
        permissions: Some(0o644),
    };
    remote.reply_op(FileOpResponse::UploadedFromTemp {
        request: auto_up_req,
        remote_path: "/etc/app/config.toml".to_owned(),
        meta: meta2.clone(),
    });
    pump_files(vcx, &view);
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/etc/app/config.toml")
        })
        .expect("watch stays active after auto-upload");
    assert!(!flags.0, "dirty clears after successful auto-upload");

    // 4. Pause auto-upload -> local save marks dirty but does NOT auto-upload.
    click(vcx, "files.edit.toggle_pause");
    let ops_before_paused_save = remote.op_requests().len();
    atomic_replace(&temp_path, b"port = 9191\n");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.poll_external_edits_for_test(cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        remote.op_requests().len(),
        ops_before_paused_save,
        "paused watch must not auto-upload"
    );
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/etc/app/config.toml")
        })
        .expect("still active");
    assert!(flags.0, "paused save still records dirty state");

    // 5. Manual Upload Now -> server reports remote conflict -> verify 3 conflict actions.
    click(vcx, "files.edit.upload");
    let conflict_req = match remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp { request, force, .. }) => {
            assert!(!force);
            *request
        }
        other => panic!("expected UploadFromTemp, got {other:?}"),
    };
    remote.reply_op(FileOpResponse::Conflict {
        request: conflict_req,
        remote_path: "/etc/app/config.toml".to_owned(),
        expected: meta2.clone(),
        actual: RemoteFileMeta {
            size: 42,
            modified_unix: Some(1_700_000_099),
            permissions: Some(0o644),
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.edit.conflict").is_some());
    assert!(vcx.debug_bounds("files.edit.force_upload").is_some());
    assert!(vcx.debug_bounds("files.edit.reload_remote").is_some());
    assert!(vcx.debug_bounds("files.edit.keep_local").is_some());

    // 5a. Keep Local clears conflict banner, pauses auto-upload, and preserves local file.
    click(vcx, "files.edit.keep_local");
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/etc/app/config.toml")
        })
        .expect("still active after keep_local");
    assert!(
        flags.0 && !flags.3,
        "keep_local clears conflict while keeping dirty local edits"
    );
    assert!(temp_path.exists());

    // 5b. Trigger conflict again and choose Reload Remote -> downloads remote version & clears dirty.
    click(vcx, "files.edit.upload");
    let conflict_req2 = match remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp { request, .. }) => *request,
        other => panic!("expected UploadFromTemp, got {other:?}"),
    };
    remote.reply_op(FileOpResponse::Conflict {
        request: conflict_req2,
        remote_path: "/etc/app/config.toml".to_owned(),
        expected: meta2,
        actual: RemoteFileMeta {
            size: 42,
            modified_unix: Some(1_700_000_120),
            permissions: Some(0o644),
        },
    });
    pump_files(vcx, &view);
    click(vcx, "files.edit.reload_remote");
    let reload_req = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp { request, .. }) => *request,
        other => panic!("expected reload DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&temp_path, b"port = 7777 # from remote\n").expect("write reloaded");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: reload_req,
        remote_path: "/etc/app/config.toml".to_owned(),
        local_temp_path: temp_path.clone(),
        meta: RemoteFileMeta {
            size: 26,
            modified_unix: Some(1_700_000_120),
            permissions: Some(0o644),
        },
    });
    pump_files(vcx, &view);
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/etc/app/config.toml")
        })
        .expect("active");
    assert!(!flags.0 && !flags.3, "reload clears dirty and conflict");

    // 6. Stop Watching on a clean file deletes temp file and dismisses bar.
    click(vcx, "files.edit.discard");
    assert!(!vcx.update(|_w, app| view.read(app).has_active_remote_edits_for_test()));
    assert!(
        !temp_path.exists(),
        "clean temp file cleaned on stop watching"
    );
}

#[gpui::test]
async fn r3_external_edit_disconnect_preserves_edits_and_reconnect_requires_confirmation(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/srv/app",
        vec![DirEntry::new("deploy.sh", FileKind::File, Some(10)).unwrap()],
    );

    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_external_edit(id, "deploy.sh", cx);
        });
    });
    vcx.run_until_parked();
    let (dl_req, temp_path) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&temp_path, b"echo v1\n").expect("seed");
    let meta = RemoteFileMeta {
        size: 8,
        modified_unix: Some(1_700_000_000),
        permissions: Some(0o755),
    };
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: dl_req,
        remote_path: "/srv/app/deploy.sh".to_owned(),
        local_temp_path: temp_path.clone(),
        meta: meta.clone(),
    });
    pump_files(vcx, &view);

    // Disconnect while terminal pane stays open for reconnect.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.simulate_files_disconnect_for_test(id, cx));
    });
    vcx.run_until_parked();
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/srv/app/deploy.sh")
        })
        .expect("external edit survives disconnect");
    assert!(flags.1, "marked pending_reconnect on disconnect");

    // Edit local file while disconnected -> preserved, no upload attempted.
    atomic_replace(&temp_path, b"echo v2 offline\n");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.poll_external_edits_for_test(cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(&temp_path).expect("local preserved"),
        "echo v2 offline\n"
    );
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/srv/app/deploy.sh")
        })
        .expect("still tracked");
    assert!(flags.0 && flags.1, "dirty + pending_reconnect");

    // Reconnect with a fresh SFTP channel -> MUST NOT silently upload!
    let reconnected_remote = FileAnswers::accepting();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.simulate_files_reconnect_for_test(
                id,
                "web",
                "deploy@10.0.0.5",
                Box::new(reconnected_remote.clone()),
                cx,
            );
            v.poll_external_edits_for_test(cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        reconnected_remote.op_requests().is_empty(),
        "reconnect must NEVER silently overwrite remote"
    );
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/srv/app/deploy.sh")
        })
        .expect("tracked after reconnect");
    assert!(
        !flags.1 && flags.2,
        "pending_reconnect cleared and reconnected_needs_confirm set"
    );

    // Explicit manual Upload Now after reconnect succeeds.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.files_upload_remote_edit_for_test(id, "/srv/app/deploy.sh", false, cx);
        });
    });
    vcx.run_until_parked();
    let up_req = match reconnected_remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp { request, force, .. }) => {
            assert!(
                !force,
                "explicit post-reconnect upload still checks remote conflict"
            );
            *request
        }
        other => panic!("expected UploadFromTemp after explicit confirmation, got {other:?}"),
    };
    reconnected_remote.reply_op(FileOpResponse::UploadedFromTemp {
        request: up_req,
        remote_path: "/srv/app/deploy.sh".to_owned(),
        meta,
    });
    pump_files(vcx, &view);
    let flags = vcx
        .update(|_w, app| {
            view.read(app)
                .remote_edit_watch_flags_for_test(id, "/srv/app/deploy.sh")
        })
        .expect("active");
    assert!(
        !flags.0 && !flags.2,
        "dirty and confirm banner cleared after upload"
    );
    let _ = std::fs::remove_file(&temp_path);
}

#[gpui::test]
async fn r4_multiformat_preview_image_markdown_json_csv_fallback_and_cancel_on_switch(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("preview-switch");
    seed(
        &dir.store(),
        vec![
            stored_host("web", "10.0.0.5", 22, "deploy", None),
            stored_host("db", "10.0.0.6", 22, "deploy", None),
        ],
    );
    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    let s1 = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, s1);
    set_remote_dir(
        vcx,
        &view,
        s1,
        &remote,
        "/srv/docs",
        vec![
            DirEntry::new("app.json", FileKind::File, Some(24)).unwrap(),
            DirEntry::new("metrics.csv", FileKind::File, Some(30)).unwrap(),
            DirEntry::new("README.md", FileKind::File, Some(30)).unwrap(),
            DirEntry::new("logo.png", FileKind::File, Some(120)).unwrap(),
            DirEntry::new("broken.png", FileKind::File, Some(20)).unwrap(),
            DirEntry::new("blob.bin", FileKind::File, Some(16)).unwrap(),
            DirEntry::new("huge.log", FileKind::File, Some(5 * 1024 * 1024)).unwrap(),
            DirEntry::new("slow.txt", FileKind::File, Some(128)).unwrap(),
        ],
    );

    // 1. Oversized file (> 2 MiB text cap) -> immediate fallback WITHOUT downloading.
    let ops_before = remote.op_requests().len();
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(s1, "huge.log", cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        remote.op_requests().len(),
        ops_before,
        "oversized file must not download"
    );
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());
    assert!(
        vcx.debug_bounds("files.preview.fallback.download")
            .is_some()
    );
    assert!(
        vcx.debug_bounds("files.preview.fallback.open_external")
            .is_some()
    );

    // 2. JSON preview with pretty formatting + line numbers.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(s1, "app.json", cx));
    });
    vcx.run_until_parked();
    let (req, tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&tmp, br#"{"service":"api","ok":true}"#).expect("write json");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/app.json".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: 27,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.json").is_some());

    // 3. CSV structured table preview.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(s1, "metrics.csv", cx)
        });
    });
    vcx.run_until_parked();
    let (req, tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&tmp, b"host,cpu\nweb,12%\ndb,34%\n").expect("write csv");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/metrics.csv".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: 24,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.csv").is_some());

    // 4. Safe Markdown preview.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(s1, "README.md", cx)
        });
    });
    vcx.run_until_parked();
    let (req, tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&tmp, b"# Runbook\n\n- Check logs\n").expect("write md");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/README.md".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: 24,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.markdown").is_some());

    // 5. Image preview: background decode + zoom controls (Fit -> 100% -> 200%).
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(s1, "logo.png", cx));
    });
    vcx.run_until_parked();
    let (req, tmp, limit) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            max_bytes,
            ..
        }) => (*request, local_temp_path.clone(), *max_bytes),
        other => panic!("expected image DownloadToTemp, got {other:?}"),
    };
    assert_eq!(
        limit,
        Some(shellune_ssh::DEFAULT_PREVIEW_IMAGE_MAX_BYTES as u64),
        "images use 10 MiB preview budget"
    );
    let png = tiny_png_bytes();
    std::fs::write(&tmp, &png).expect("write png");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/logo.png".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: png.len() as u64,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("files.preview.image").is_some(),
        "decoded PNG renders in image preview"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).preview_image_zoom_for_test(s1)),
        Some(ImageZoom::Fit)
    );
    click(vcx, "files.preview.zoom.100");
    assert_eq!(
        vcx.update(|_w, app| view.read(app).preview_image_zoom_for_test(s1)),
        Some(ImageZoom::Percent100)
    );
    click(vcx, "files.preview.zoom.200");
    assert_eq!(
        vcx.update(|_w, app| view.read(app).preview_image_zoom_for_test(s1)),
        Some(ImageZoom::Percent200)
    );

    // 6. Corrupt image -> safe fallback notice without panic.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(s1, "broken.png", cx)
        });
    });
    vcx.run_until_parked();
    let (req, tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&tmp, b"not valid png bytes").expect("write corrupt");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/broken.png".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: 19,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());

    // 7. Binary file -> safe fallback notice.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(s1, "blob.bin", cx));
    });
    vcx.run_until_parked();
    let (req, tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&tmp, [0x00, 0x01, 0x02, 0xff]).expect("write bin");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req,
        remote_path: "/srv/docs/blob.bin".to_owned(),
        local_temp_path: tmp.clone(),
        meta: RemoteFileMeta {
            size: 4,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());

    // 8. In-flight preview is cancelled when switching connections, and late responses are discarded.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(s1, "slow.txt", cx));
    });
    vcx.run_until_parked();
    let (slow_req, slow_tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected slow DownloadToTemp, got {other:?}"),
    };
    let s2 = live_remote_other(vcx, &view, s1, "hosts.connect.1");
    assert_ne!(s1, s2);
    assert!(
        remote.cancelled_ops().contains(&slow_req),
        "switching sessions cancels old in-flight preview read"
    );
    std::fs::write(&slow_tmp, b"late stale data").expect("write stale");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: slow_req,
        remote_path: "/srv/docs/slow.txt".to_owned(),
        local_temp_path: slow_tmp.clone(),
        meta: RemoteFileMeta {
            size: 15,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(
        vcx.update(|_w, app| view
            .read(app)
            .active_remote_edit_bar_path_for_test(s1)
            .is_none()),
        "stale late preview response is discarded after cancellation"
    );
    assert!(!slow_tmp.exists(), "stale temp file removed");
}

#[gpui::test]
async fn r4_send_remote_path_to_terminal_via_menu_and_middle_click_with_guards(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/srv/项目/app's dir",
        vec![DirEntry::new("report final.txt", FileKind::File, Some(42)).unwrap()],
    );

    // 1. Right-click menu -> "Send Path to Terminal" quotes spaces, CJK, and single quotes WITHOUT Enter.
    let row = bounds_of(vcx, "files.row.0");
    vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("files.menu.send_path_terminal").is_some());
    click(vcx, "files.menu.send_path_terminal");
    let after_menu = sent_text(vcx, &view, id);
    assert_eq!(
        after_menu, "'/srv/项目/app'\\''s dir/report final.txt'",
        "path must be POSIX-escaped and NOT followed by Enter"
    );
    assert!(!after_menu.contains('\r') && !after_menu.contains('\n'));

    // 2. Middle-click on remote row inserts escaped path without Enter.
    let row = bounds_of(vcx, "files.row.0");
    vcx.simulate_mouse_down(row.center(), MouseButton::Middle, Modifiers::none());
    vcx.run_until_parked();
    let after_middle = sent_text(vcx, &view, id);
    assert_eq!(
        after_middle,
        "'/srv/项目/app'\\''s dir/report final.txt''/srv/项目/app'\\''s dir/report final.txt'"
    );

    // 3. Full-screen alternate screen program (e.g. vim/top) blocks path insertion cleanly.
    let len_before_alt = after_middle.len();
    vcx.update(|_w, app| {
        let pane = view.read(app).pane_for_test(id).expect("pane").clone();
        pane.update(app, |p, cx| p.feed_for_test(b"\x1b[?1049h", cx));
    });
    vcx.run_until_parked();
    let row = bounds_of(vcx, "files.row.0");
    vcx.simulate_mouse_down(row.center(), MouseButton::Middle, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        sent_text(vcx, &view, id).len(),
        len_before_alt,
        "alt-screen terminal must skip inserting path"
    );
}

#[gpui::test]
async fn r4_transfer_queue_newest_first_scroll_preserve_column_resize_and_drop_fallback(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let (remote, transfers) = open_transfers(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/srv/out",
        vec![DirEntry::new("notes.txt", FileKind::File, Some(100)).unwrap()],
    );

    // 1. Draggable column width resize + double-click reset.
    let before_widths = vcx.update(|_w, app| view.read(app).files_column_widths_for_test());
    assert_eq!(before_widths.2, DEFAULT_SIZE_WIDTH);
    let handle = bounds_of(vcx, "files.col_resize.size");
    let start = handle.center();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(start.x - px(30.0), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(start.x - px(30.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let resized = vcx.update(|_w, app| view.read(app).files_column_widths_for_test());
    assert!(
        resized.2 > before_widths.2 + 15.0,
        "dragging size handle left widens size column: before={before_widths:?}, after={resized:?}"
    );
    // Double-click resets back to default.
    let handle2 = bounds_of(vcx, "files.col_resize.size");
    vcx.simulate_event(gpui::MouseDownEvent {
        position: handle2.center(),
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    vcx.run_until_parked();
    let reset = vcx.update(|_w, app| view.read(app).files_column_widths_for_test());
    assert_eq!(reset.2, DEFAULT_SIZE_WIDTH);

    // 2. Unresolvable external drop source refuses gracefully without starting transfers.
    let starts_before = transfers.starts().len();
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_upload_paths_for_test(
                id,
                &[PathBuf::from("/nonexistent/shellune/virtual-drop-source")],
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert_eq!(transfers.starts().len(), starts_before);

    // 3. Transfer queue newest-first + scroll preservation when viewing history in Transfer Center.
    let start_upload = |vcx: &mut VisualTestContext, name: &str| {
        vcx.update(|_w, app| {
            view.update(app, |v, cx| {
                v.files_question_set_text_for_test(name);
                v.submit_files_change_for_test(cx);
            });
        });
        vcx.run_until_parked();
    };
    for idx in 0..8 {
        click(vcx, "files.upload");
        start_upload(vcx, &format!("C:/tmp/history_{idx}.bin"));
    }
    let started = transfers.starts();
    assert_eq!(started.len(), 8);
    let newest_before = started.last().unwrap().transfer;
    let first_listed = vcx.update(|_w, app| view.read(app).workspace().transfers().items()[0].id());
    assert_eq!(
        first_listed, newest_before,
        "newest transfer must be placed at top (index 0)"
    );

    // Open Transfer Center in a compact height so the list scrolls, scroll down into history.
    click(vcx, "files.close");
    go(vcx, crate::app::actions::GoToTransfers);
    vcx.simulate_resize(size(px(900.0), px(480.0)));
    vcx.run_until_parked();
    let scroll = vcx.update(|_w, app| view.read(app).transfers_center_scroll_for_test());
    let max_y = f32::from(scroll.max_offset().height);
    assert!(
        max_y > 20.0,
        "transfer center should overflow vertically: max_y={max_y}"
    );
    scroll.set_offset(point(px(0.0), px(-max_y.min(120.0))));
    vcx.run_until_parked();
    let scrolled_y = f32::from(scroll.offset().y);
    assert!(
        scrolled_y < -10.0,
        "scrolled down into history: {scrolled_y}"
    );

    // Enqueue a new transfer while scrolled down -> must NOT force scroll back to 0.0!
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.start_upload_for_test(id, "C:/tmp/new_top.bin", "/srv/out", cx);
        });
    });
    vcx.run_until_parked();
    let after_prepend_y = f32::from(scroll.offset().y);
    assert!(
        after_prepend_y <= scrolled_y,
        "new task while browsing history must not jump back to top: before={scrolled_y}, after={after_prepend_y}"
    );

    // Scroll back to top -> enqueue another transfer -> auto-follows at y = 0.0!
    scroll.set_offset(point(px(0.0), px(0.0)));
    vcx.run_until_parked();
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.start_upload_for_test(id, "C:/tmp/new_top_follow.bin", "/srv/out", cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        f32::from(scroll.offset().y),
        0.0,
        "when already at top, newly prepended transfer stays visible at y = 0.0"
    );
}
