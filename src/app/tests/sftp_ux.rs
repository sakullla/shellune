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
    let sftp_ux = crate::app::copy::sftp_ux::sftp_ux_for(Locale::English);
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
    let toasts = vcx.update(|_w, app| view.read(app).toast_entries());
    assert!(
        toasts
            .iter()
            .any(|(tone, title)| *tone == Tone::Warning && title == sftp_ux.toast_edit_disconnected),
        "disconnecting with an active external edit must emit a warning toast: {toasts:?}"
    );

    // Edit local file while disconnected -> preserved, no upload attempted, warning toast emitted.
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
    let toasts = vcx.update(|_w, app| view.read(app).toast_entries());
    assert!(
        toasts.iter().any(|(tone, title)| {
            *tone == Tone::Warning && title == sftp_ux.toast_edit_saved_offline
        }),
        "saving locally while disconnected must emit a warning toast: {toasts:?}"
    );

    // Reconnect with a fresh SFTP channel -> MUST NOT silently upload, and MUST warn user!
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
    let toasts = vcx.update(|_w, app| view.read(app).toast_entries());
    assert!(
        toasts.iter().any(|(tone, title)| {
            *tone == Tone::Warning && title == sftp_ux.toast_edit_reconnected_confirm
        }),
        "reconnecting with offline edits must emit a warning toast: {toasts:?}"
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
    let s2 = live_remote_other(vcx, &view, s1, "hosts.row.1");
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

#[gpui::test]
async fn r3_close_session_cleans_clean_temp_files_and_preserves_dirty_ones(
    cx: &mut TestAppContext,
) {
    // 1. Live session with one clean synced edit and one dirty (unpolled) edit -> close_session
    //    MUST delete the clean temp file and preserve the dirty temp file.
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/etc/app",
        vec![
            DirEntry::new("clean.conf", FileKind::File, Some(8)).unwrap(),
            DirEntry::new("dirty.conf", FileKind::File, Some(8)).unwrap(),
        ],
    );

    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_external_edit(id, "clean.conf", cx);
            v.files_open_remote_external_edit(id, "dirty.conf", cx);
        });
    });
    vcx.run_until_parked();
    let ops = remote.op_requests();
    let (clean_req, clean_tmp) = match &ops[ops.len() - 2] {
        FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        } => (*request, local_temp_path.clone()),
        other => panic!("expected clean DownloadToTemp, got {other:?}"),
    };
    let (dirty_req, dirty_tmp) = match &ops[ops.len() - 1] {
        FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        } => (*request, local_temp_path.clone()),
        other => panic!("expected dirty DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&clean_tmp, b"v1=clean").expect("write clean");
    std::fs::write(&dirty_tmp, b"v1=dirty").expect("write dirty");
    let meta = RemoteFileMeta {
        size: 8,
        modified_unix: Some(1_700_000_000),
        permissions: Some(0o644),
    };
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: clean_req,
        remote_path: "/etc/app/clean.conf".to_owned(),
        local_temp_path: clean_tmp.clone(),
        meta: meta.clone(),
    });
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: dirty_req,
        remote_path: "/etc/app/dirty.conf".to_owned(),
        local_temp_path: dirty_tmp.clone(),
        meta: meta.clone(),
    });
    pump_files(vcx, &view);

    // Mutate dirty_tmp on disk WITHOUT running poll_external_edits_for_test to verify live SHA check.
    atomic_replace(&dirty_tmp, b"v2=unsaved_local");
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.close_session(id, cx));
    });
    vcx.run_until_parked();
    assert!(
        !clean_tmp.exists(),
        "closing a session MUST delete clean external-edit temp files (R3)"
    );
    assert!(
        dirty_tmp.exists(),
        "closing a session MUST preserve external-edit temp files with unsynced local changes (R3)"
    );
    assert_eq!(
        std::fs::read_to_string(&dirty_tmp).expect("read dirty"),
        "v2=unsaved_local"
    );
    let _ = std::fs::remove_file(&dirty_tmp);

    // 2. Disconnecting with zero local edits and then closing the session MUST still delete
    //    the clean temp file (pending_reconnect alone must not poison cleanup).
    let (view2, vcx2) = remote_view(cx);
    let id2 = live_remote(vcx2, &view2);
    let remote2 = open_files(vcx2, &view2, id2);
    set_remote_dir(
        vcx2,
        &view2,
        id2,
        &remote2,
        "/etc/app",
        vec![DirEntry::new("clean_dc.conf", FileKind::File, Some(8)).unwrap()],
    );
    vcx2.update(|_w, app| {
        view2.update(app, |v, cx| {
            v.files_open_remote_external_edit(id2, "clean_dc.conf", cx);
        });
    });
    vcx2.run_until_parked();
    let (dc_req, dc_tmp) = match remote2.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&dc_tmp, b"v1=clean").expect("write clean_dc");
    remote2.reply_op(FileOpResponse::DownloadedToTemp {
        request: dc_req,
        remote_path: "/etc/app/clean_dc.conf".to_owned(),
        local_temp_path: dc_tmp.clone(),
        meta,
    });
    pump_files(vcx2, &view2);
    vcx2.update(|_w, app| {
        view2.update(app, |v, cx| v.simulate_files_disconnect_for_test(id2, cx));
    });
    vcx2.run_until_parked();
    vcx2.update(|_w, app| {
        view2.update(app, |v, cx| v.close_session(id2, cx));
    });
    vcx2.run_until_parked();
    assert!(
        !dc_tmp.exists(),
        "closing a disconnected session with zero local edits MUST clean up its temp file (R3)"
    );
}

#[gpui::test]
async fn r4_oversized_and_corrupt_preview_open_externally_and_full_path_download(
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
        "/srv/docs",
        vec![
            DirEntry::new("huge.log", FileKind::File, Some(5 * 1024 * 1024)).unwrap(),
            DirEntry::new("corrupt_big.png", FileKind::File, Some(4 * 1024 * 1024)).unwrap(),
        ],
    );

    // 1. Oversized text file (> 2 MiB) -> fallback offers working "Open Externally" without 2 MiB cap.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(id, "huge.log", cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());

    // Clicking Download from fallback pre-fills the exact full remote path.
    click(vcx, "files.preview.fallback.download");
    assert_eq!(
        vcx.update(|_w, app| view.read(app).files_download_dialog_remote_for_test()),
        Some("/srv/docs/huge.log".to_owned())
    );
    press_key(vcx, "escape");

    // Clicking Open Externally from fallback streams to temp with max_bytes == None (bypasses 2 MiB cap).
    let ops_before = remote.op_requests().len();
    click(vcx, "files.preview.fallback.open_external");
    assert_eq!(
        remote.op_requests().len(),
        ops_before + 1,
        "oversized Open Externally must start an unbounded temp download instead of failing on 2 MiB cap"
    );
    let (ext_req, ext_tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            remote_path,
            local_temp_path,
            max_bytes,
        }) => {
            assert_eq!(remote_path, "/srv/docs/huge.log");
            assert_eq!(
                *max_bytes, None,
                "read-only external open must not enforce the 2 MiB preview/edit cap"
            );
            (*request, local_temp_path.clone())
        }
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&ext_tmp, b"large log payload").expect("write huge temp");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: ext_req,
        remote_path: "/srv/docs/huge.log".to_owned(),
        local_temp_path: ext_tmp.clone(),
        meta: RemoteFileMeta {
            size: 5 * 1024 * 1024,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    let sftp_ux = crate::app::copy::sftp_ux::sftp_ux_for(Locale::English);
    let toasts = vcx.update(|_w, app| view.read(app).toast_entries());
    assert!(
        toasts.iter().any(|(tone, title)| {
            *tone == Tone::Positive && title == sftp_ux.toast_opened_external_readonly
        }),
        "oversized Open Externally must succeed with read-only external-open toast: {toasts:?}"
    );
    assert!(
        ext_tmp.exists(),
        "read-only external temp copy remains available while session is open"
    );

    // 2. Corrupt image between 2 MiB and 10 MiB: both header and fallback Open Externally
    //    reuse the downloaded temp copy without failing on the 2 MiB cap.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(id, "corrupt_big.png", cx)
        });
    });
    vcx.run_until_parked();
    let (img_req, img_tmp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp for corrupt_big.png, got {other:?}"),
    };
    std::fs::write(&img_tmp, b"corrupt png payload").expect("write corrupt img");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: img_req,
        remote_path: "/srv/docs/corrupt_big.png".to_owned(),
        local_temp_path: img_tmp.clone(),
        meta: RemoteFileMeta {
            size: 4 * 1024 * 1024,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());
    let ops_before_fallback_ext = remote.op_requests().len();
    click(vcx, "files.preview.fallback.open_external");
    assert_eq!(
        remote.op_requests().len(),
        ops_before_fallback_ext,
        "already-downloaded corrupt image opens directly without re-downloading or failing on 2 MiB cap"
    );
    let toasts_after = vcx.update(|_w, app| view.read(app).toast_entries());
    assert!(
        !toasts_after
            .iter()
            .any(|(tone, title)| *tone == Tone::Warning && title.contains("2 MiB")),
        "fallback Open Externally must not reject corrupt 2-10 MiB images on 2 MiB cap: {toasts_after:?}"
    );

    // Closing the session cleans up read-only external-open temp files.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.close_session(id, cx));
    });
    vcx.run_until_parked();
    assert!(
        !ext_tmp.exists() && !img_tmp.exists(),
        "closing session cleans up read-only external-open temp files"
    );
}

#[gpui::test]
async fn r4_preview_cancels_on_directory_navigation_and_browse_failure(cx: &mut TestAppContext) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/srv/docs",
        vec![
            DirEntry::new("slow.txt", FileKind::File, Some(64)).unwrap(),
            DirEntry::new("sub", FileKind::Directory, None).unwrap(),
        ],
    );

    // 1. Navigating to another remote directory cancels in-flight preview reads.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(id, "slow.txt", cx));
    });
    vcx.run_until_parked();
    let (req1, tmp1) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected DownloadToTemp, got {other:?}"),
    };
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_go_for_test(id, FileSource::Remote, "/srv/other", cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        remote.cancelled_ops().contains(&req1),
        "navigating remote directory must cancel in-flight preview download"
    );
    std::fs::write(&tmp1, b"late stale text").expect("write stale");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req1,
        remote_path: "/srv/docs/slow.txt".to_owned(),
        local_temp_path: tmp1.clone(),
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
            .active_remote_edit_bar_path_for_test(id)
            .is_none()),
        "late preview reply after directory change must be discarded"
    );
    assert!(!tmp1.exists());

    // Complete listing of /srv/other, start a preview, then fail the remote directory listing.
    let list_req = remote.requests().last().expect("list req").request();
    remote
        .0
        .lock()
        .expect("lock")
        .answers
        .push(BrowseResponse::Listed {
            request: list_req,
            path: "/srv/other".to_owned(),
            entries: vec![DirEntry::new("notes.md", FileKind::File, Some(64)).unwrap()],
        });
    pump_files(vcx, &view);

    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.files_open_remote_preview(id, "notes.md", cx));
    });
    vcx.run_until_parked();
    let (req2, tmp2) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected second DownloadToTemp, got {other:?}"),
    };
    // Trigger refresh and reply with BrowseResponse::Failed -> BrowseState::Failed cancels preview.
    click(vcx, "files.refresh");
    let fail_list_req = remote.requests().last().expect("refresh req").request();
    remote
        .0
        .lock()
        .expect("lock")
        .answers
        .push(BrowseResponse::Failed {
            request: fail_list_req,
            failure: shellune_core::BrowseFailure::NotFound {
                path: "/srv/other".to_owned(),
            },
        });
    pump_files(vcx, &view);
    assert!(
        remote.cancelled_ops().contains(&req2),
        "remote directory entering BrowseState::Failed must cancel in-flight preview read"
    );
    std::fs::write(&tmp2, b"# stale").expect("write stale 2");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: req2,
        remote_path: "/srv/other/notes.md".to_owned(),
        local_temp_path: tmp2.clone(),
        meta: RemoteFileMeta {
            size: 7,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(
        vcx.update(|_w, app| view
            .read(app)
            .active_remote_edit_bar_path_for_test(id)
            .is_none()),
        "late preview reply after directory invalidation must be discarded"
    );
    assert!(!tmp2.exists());
}

#[gpui::test]
async fn r4_column_resize_handles_keep_header_and_row_columns_pixel_aligned(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    vcx.simulate_resize(size(px(1280.0), px(720.0)));
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.set_files_dock_width_for_test(Some(560.0), cx);
        });
    });
    vcx.run_until_parked();
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/srv/aligned",
        vec![
            DirEntry::new("readme.txt", FileKind::File, Some(128))
                .unwrap()
                .with_permissions(Some(0o644)),
        ],
    );
    let hdr_perms = bounds_of(vcx, "files.header.permissions");
    let cell_perms = bounds_of(vcx, "files.perms.0");
    assert!(
        (f32::from(hdr_perms.origin.x) - f32::from(cell_perms.origin.x)).abs() <= 1.5,
        "Permissions header must align pixel-for-pixel with row cells: header={:?}, cell={:?}",
        hdr_perms,
        cell_perms
    );
    assert!(
        (f32::from(hdr_perms.size.width) - f32::from(cell_perms.size.width)).abs() <= 1.5,
        "Permissions header width must match row cell width: header={:?}, cell={:?}",
        hdr_perms,
        cell_perms
    );

    // Drag the Permissions resize handle left to widen it, and re-verify alignment.
    let handle = bounds_of(vcx, "files.col_resize.permissions");
    let start = handle.center();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(start.x - px(24.0), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(start.x - px(24.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let hdr_perms_after = bounds_of(vcx, "files.header.permissions");
    let cell_perms_after = bounds_of(vcx, "files.perms.0");
    assert!(
        f32::from(hdr_perms_after.size.width) > f32::from(hdr_perms.size.width) + 10.0,
        "dragging permissions handle widens column"
    );
    assert!(
        (f32::from(hdr_perms_after.origin.x) - f32::from(cell_perms_after.origin.x)).abs() <= 1.5,
        "Permissions header stays pixel-aligned after resize: header={:?}, cell={:?}",
        hdr_perms_after,
        cell_perms_after
    );
}

#[gpui::test]
async fn t5_r6_sftp_dual_placement_bottom_drawer_and_osc7_follow_pill(cx: &mut TestAppContext) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let _remote = open_files(vcx, &view, id);
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);

    // 1. Starts in Right Dock with interactive OSC 7 follow pill and >=24px hit targets.
    assert!(
        !vcx.update(|_, app| view.read(app).files_in_bottom_drawer_for_test()),
        "SFTP opens in Right Dock by default"
    );
    let follow_bounds = bounds_of(vcx, "files.follow");
    assert!(
        f32::from(follow_bounds.size.height) >= 24.0,
        "OSC 7 follow pill meets >=24px hit target floor: {follow_bounds:?}"
    );
    let dock_toggle_bounds = bounds_of(vcx, "files.dock.toggle");
    assert!(
        f32::from(dock_toggle_bounds.size.height) >= 24.0
            && f32::from(dock_toggle_bounds.size.width) >= 24.0,
        "SFTP dock toggle meets >=24px hit target floor: {dock_toggle_bounds:?}"
    );

    // 2. Clicking OSC 7 follow pill toggles Following <-> Manual cleanly.
    assert!(vcx.update(|_, app| view.read(app).files_follows(id)));
    click(vcx, "files.follow");
    vcx.run_until_parked();
    assert!(!vcx.update(|_, app| view.read(app).files_follows(id)));
    click(vcx, "files.follow");
    vcx.run_until_parked();
    assert!(vcx.update(|_, app| view.read(app).files_follows(id)));

    // 3. 1-click dock toggle moves SFTP into Bottom Drawer (BottomDrawerTab::Files).
    click(vcx, "files.dock.toggle");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.update(|_, app| view.read(app).files_in_bottom_drawer_for_test()),
        "1-click dock toggle moves SFTP into bottom drawer"
    );
    assert_eq!(
        vcx.update(|_, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Files)
    );
    assert!(
        vcx.debug_bounds("drawer.files.body").is_some(),
        "bottom drawer renders the SFTP workspace body"
    );
    assert!(
        vcx.debug_bounds("drawer.tab.files").is_some(),
        "bottom drawer header exposes Files tab"
    );

    // 4. 1-click dock toggle moves SFTP cleanly back to Right Dock.
    click(vcx, "files.dock.toggle");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).files_in_bottom_drawer_for_test()),
        "1-click dock toggle returns SFTP to Right Dock"
    );
    assert!(
        vcx.debug_bounds("files.panel").is_some(),
        "SFTP remote panel stays rendered in Right Dock"
    );
}

#[gpui::test]
async fn t5_r6_sftp_local_pane_preview_external_edit_and_attach_to_ai_parity(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("sftp-local-parity");
    let text_path = dir.path().join("notes.md");
    let bin_path = dir.path().join("blob.bin");
    let big_path = dir.path().join("huge.log");
    let img_path = dir.path().join("thumb.png");
    std::fs::write(&text_path, "# Runbook\nAPI_KEY=sk-test-secret-1234567890\n").expect("text");
    std::fs::write(&bin_path, b"\x00\x01\x02\xff\xfe").expect("bin");
    std::fs::write(&big_path, vec![b'a'; 256 * 1024 + 32]).expect("big");
    std::fs::write(&img_path, tiny_png_bytes()).expect("png");
    let dir_str = dir.path().to_string_lossy().replace('\\', "/");

    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let (_remote, _local) = open_both_sources(
        vcx,
        &view,
        id,
        &dir_str,
        &[
            ("notes.md", FileKind::File),
            ("blob.bin", FileKind::File),
            ("huge.log", FileKind::File),
            ("thumb.png", FileKind::File),
        ],
    );

    // 1. Local preview renders inline preview bar with Reveal (not remote Download) and never deletes file.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_open_local_preview(id, "notes.md", cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("files.edit.bar").is_some(),
        "local file preview opens the preview bar"
    );
    assert!(
        vcx.debug_bounds("files.preview.reveal").is_some(),
        "local preview shows Reveal in Folder instead of remote Download"
    );
    click(vcx, "files.edit.discard");
    vcx.run_until_parked();
    assert!(
        text_path.exists(),
        "closing a local file preview must never delete the user's real local file"
    );

    // 2. Local image preview decodes cleanly in background.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_open_local_preview(id, "thumb.png", cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("files.preview.zoom.100").is_some(),
        "local PNG preview decodes and shows image zoom controls"
    );
    click(vcx, "files.edit.discard");
    vcx.run_until_parked();
    assert!(img_path.exists(), "local image stays intact after preview");

    // 3. Local Edit Externally launches configured external editor / system open on real path.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_open_local_external_edit(id, "notes.md", cx);
        });
    });
    vcx.run_until_parked();
    let opened = vcx.update(|_, app| view.read(app).opened_paths_for_test().to_vec());
    assert!(
        opened.iter().any(|plan| matches!(
            plan,
            crate::app::path_open::OpenPlan::System(p) if p == &text_path
        )),
        "local Edit Externally opens the real local path: {opened:?}"
    );

    // 4. Local Attach to AI enforces 256 KiB cap, binary rejection, and default secret redaction.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_attach_entry_to_ai(id, FileSource::Local, "notes.md", cx);
        });
    });
    vcx.run_until_parked();
    let chips = vcx.update(|_, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert_eq!(
        chips.len(),
        1,
        "local text file attaches as AI context chip"
    );
    match &chips[0] {
        shellune_ai::ContextChip::File(file_ctx) => {
            assert_eq!(file_ctx.source, shellune_ai::FileContextSource::Local);
            assert!(
                !file_ctx.unredacted,
                "local file attached to AI must keep secret redaction enabled by default"
            );
        }
        other => panic!("expected ContextChip::File, got {other:?}"),
    }

    // Binary file rejected.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_attach_entry_to_ai(id, FileSource::Local, "blob.bin", cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, app| view.read(app).ai_context_len_for_test()),
        1,
        "binary local file must be rejected from AI attach"
    );
    let wb = crate::app::copy::workbench_ux::workbench_ux_for(crate::app::copy::Locale::English);
    assert!(
        !toasts_titled(&view, vcx, wb.ai_file_binary_rejected).is_empty(),
        "binary local file triggers rejection toast"
    );

    // Oversized (>256 KiB) file rejected.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_attach_entry_to_ai(id, FileSource::Local, "huge.log", cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, app| view.read(app).ai_context_len_for_test()),
        1,
        "oversized (>256 KiB) local file must be rejected from AI attach"
    );
    assert!(
        !toasts_titled(&view, vcx, wb.ai_file_too_large).is_empty(),
        "oversized local file triggers size-limit toast"
    );
}

#[gpui::test]
async fn t5_a2_p0_ssh_disconnect_preserves_local_preview_and_fallback_uses_reveal(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("sftp-local-disconnect-safety");
    let text_path = dir.path().join("important.txt");
    let bin_path = dir.path().join("raw.bin");
    let same_name = dir.path().join("shared.conf");
    std::fs::write(&text_path, "precious local data\n").expect("text");
    std::fs::write(&bin_path, b"\x00\x01\x02\x03binary").expect("bin");
    std::fs::write(&same_name, "LOCAL_SECRET_CONTENT\n").expect("same_name");
    let dir_str = dir.path().to_string_lossy().replace('\\', "/");

    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let (_remote, _local) = open_both_sources(
        vcx,
        &view,
        id,
        &dir_str,
        &[
            ("important.txt", FileKind::File),
            ("raw.bin", FileKind::File),
            ("shared.conf", FileKind::File),
        ],
    );

    // 1. Local PreviewBody::Fallback renders Reveal in Folder, never remote Download.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_open_local_preview(id, "raw.bin", cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("files.preview.fallback").is_some(),
        "binary local file renders PreviewBody::Fallback"
    );
    assert!(
        vcx.debug_bounds("files.preview.fallback.reveal").is_some(),
        "local fallback card renders Reveal in Folder"
    );
    assert!(
        vcx.debug_bounds("files.preview.fallback.download")
            .is_none(),
        "local fallback card must never render remote Download"
    );
    assert!(
        bin_path.exists(),
        "local binary file remains intact on disk"
    );

    // 2. Open local preview of a real local file, then simulate SSH disconnect.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_open_local_preview(id, "important.txt", cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.debug_bounds("files.edit.bar").is_some());

    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.simulate_files_disconnect_for_test(id, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        text_path.exists(),
        "SSH disconnect while a local preview is open must NEVER delete the user's real local file"
    );
    assert_eq!(
        std::fs::read_to_string(&text_path).unwrap(),
        "precious local data\n"
    );

    // 3. FileSource::Remote AI attach must ignore local preview cache entries even if paths match.
    let (view2, vcx2) = remote_view(cx);
    let id2 = live_remote(vcx2, &view2);
    let (remote2, _local2) = open_both_sources(
        vcx2,
        &view2,
        id2,
        &dir_str,
        &[("shared.conf", FileKind::File)],
    );
    // Navigate remote browser to the exact same directory path string as local so paths collide.
    vcx2.update(|_, app| {
        view2.update(app, |v, cx| {
            v.open_files_at_remote_path(id2, &dir_str, cx);
        });
    });
    let req_dir = match remote2.requests().last().unwrap() {
        shellune_core::BrowseRequest::List { request, .. } => *request,
        other => panic!("expected list request, got {other:?}"),
    };
    remote2.reply(req_dir, &dir_str, &[("shared.conf", FileKind::File)]);
    pump_files(vcx2, &view2);

    vcx2.update(|_, app| {
        view2.update(app, |v, cx| {
            v.files_open_local_preview(id2, "shared.conf", cx);
            v.files_attach_entry_to_ai(id2, FileSource::Remote, "shared.conf", cx);
        });
    });
    vcx2.run_until_parked();
    assert_eq!(
        vcx2.update(|_, app| view2.read(app).ai_context_len_for_test()),
        0,
        "remote AI attach must NOT reuse an is_local preview cache entry as SFTP bytes"
    );
}

#[gpui::test]
async fn t5_a2_p1_bottom_drawer_sftp_pref_restore_remote_jump_and_escape_layering(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);

    // 1. Restoring preferences with bottom_drawer_open=true and bottom_drawer_tab="files"
    //    hands SFTP ownership exclusively to the bottom drawer (no dual Right Dock + Drawer SFTP).
    let prefs = shellune_storage::Preferences {
        bottom_drawer_open: Some(true),
        bottom_drawer_tab: Some("files".to_owned()),
        ..Default::default()
    };
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.apply_preferences_for_test(prefs, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);

    assert!(
        vcx.update(|_, app| view.read(app).files_in_bottom_drawer_for_test()),
        "restoring bottom_drawer_tab='files' syncs SFTP ownership to bottom drawer"
    );
    assert!(
        !vcx.update(|_, app| {
            view.read(app)
                .right_dock_slots_for_test()
                .contains(&crate::app::workbench::DockTool::Files)
        }),
        "Right Dock must not simultaneously host DockTool::Files when Bottom Drawer owns SFTP"
    );
    assert!(
        vcx.debug_bounds("drawer.files.body").is_some(),
        "Bottom Drawer renders SFTP body after preference restore"
    );

    // 2. Switching bottom drawer to Transfers then jumping to a remote path brings SFTP back
    //    visibly in the bottom drawer instead of hiding it behind an inactive tab.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_bottom_drawer_tab_for_test(
                crate::app::workbench::BottomDrawerTab::Transfers,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Transfers)
    );

    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            assert!(v.open_files_at_remote_path(id, "/var/log", cx));
        });
    });
    let jump_req = match remote.requests().last().unwrap() {
        shellune_core::BrowseRequest::List { request, path } => {
            assert_eq!(path, "/var/log");
            *request
        }
        other => panic!("expected list /var/log, got {other:?}"),
    };
    remote.reply(jump_req, "/var/log", &[("syslog", FileKind::File)]);
    pump_files(vcx, &view);
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Files),
        "open_files_at_remote_path activates BottomDrawerTab::Files when hosted in bottom drawer"
    );
    assert!(vcx.debug_bounds("drawer.files.body").is_some());

    // 3. Pressing Escape inside bottom-drawer inline remote search dismisses inline search first
    //    WITHOUT closing the bottom drawer or SFTP.
    files_more(vcx, "files.menu.search");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("files.search.panel").is_some()
            && vcx.update(|_, app| view.read(app).files_search_open_for_test(id)),
        "inline search opens inside bottom-drawer SFTP"
    );

    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).files_search_open_for_test(id)),
        "first Escape dismisses inline search"
    );
    assert!(
        vcx.update(|_, app| view.read(app).bottom_drawer_open_for_test()),
        "first Escape inside bottom-drawer inline search must NOT close the bottom drawer"
    );
    assert_eq!(
        vcx.update(|_, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Files),
        "SFTP stays active in bottom drawer after dismissing inline search"
    );
    assert_eq!(
        files_stop(vcx, &view),
        Some((FileSource::Remote, FilesStop::Body)),
        "focus returns to SFTP body after dismissing inline search"
    );

    // Second Escape closes the bottom drawer cleanly once no inner SFTP layer remains.
    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).bottom_drawer_open_for_test()),
        "second Escape closes the bottom drawer cleanly"
    );
}

#[gpui::test]
async fn a_remote_attachment_stays_with_its_draft_and_can_be_cancelled(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let remote = open_files(cx, &view, session);
    set_remote_dir(
        cx,
        &view,
        session,
        &remote,
        "/srv",
        vec![DirEntry::new("health.log", FileKind::File, None).unwrap()],
    );
    let begin = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.files_attach_entry_to_ai(session, FileSource::Remote, "health.log", cx)
            })
        });
        redraw(cx);
        assert!(cx.debug_bounds("ai.attach.cancel.0").is_some());
        let FileOpRequest::DownloadToTemp {
            request,
            remote_path,
            local_temp_path,
            max_bytes,
            ..
        } = remote.op_requests().last().unwrap().clone()
        else {
            panic!("expected pending attachment")
        };
        assert_eq!(max_bytes, Some(256 * 1024));
        (request, remote_path, local_temp_path)
    };
    let finish = |cx: &mut VisualTestContext,
                  (request, remote_path, local_temp_path): (u64, String, std::path::PathBuf),
                  data: &[u8]| {
        std::fs::write(&local_temp_path, data).unwrap();
        remote.reply_op(FileOpResponse::DownloadedToTemp {
            request,
            remote_path,
            local_temp_path: local_temp_path.clone(),
            meta: RemoteFileMeta {
                size: data.len() as u64,
                modified_unix: None,
                permissions: None,
            },
        });
        pump_files(cx, &view);
        redraw(cx);
        assert!(
            !local_temp_path.exists(),
            "temporary attachment was left on disk"
        );
    };
    let first = begin(cx);
    let first_id = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_ai_prompt_for_test("please inspect", cx);
            v.ai_send_prompt(cx);
            assert_eq!(
                v.ai_prompt_text_for_test(cx).as_deref(),
                Some("please inspect")
            );
            v.ai_conversation_id_for_test()
        })
    });
    click(cx, "ai.attach.cancel.0");
    assert!(cx.debug_bounds("ai.attach.cancel.0").is_none());
    let second = begin(cx);
    finish(cx, first, b"cancelled result");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        0
    );
    assert!(cx.debug_bounds("ai.attach.cancel.0").is_some());
    let new_id = cx.update(|_, app| view.update(app, |v, cx| v.ai_new_thread(cx)));
    assert_ne!(new_id, first_id);
    redraw(cx);
    assert!(cx.debug_bounds("ai.attach.cancel.0").is_none());
    finish(cx, second, b"late file for previous thread");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        0
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_conversation_id_for_test()),
        new_id
    );
    let third = begin(cx);
    finish(cx, third, &vec![b'a'; 256 * 1024 + 1]);
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        0
    );
    let fourth = begin(cx);
    finish(cx, fourth, b"health=ok");
    let chips = cx.update(|_, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert_eq!(chips.len(), 1);
    let shellune_ai::ContextChip::File(file) = &chips[0] else {
        panic!("expected file")
    };
    assert_eq!(file.path, "/srv/health.log");
    assert_eq!(file.content, "health=ok");
    assert!(!file.unredacted);
    let changed = begin(cx);
    finish(cx, changed, b"health=degraded");
    let latest = cx.update(|_, app| view.read(app).ai_context_for_test().chips().to_vec());
    assert!(
        matches!(latest.as_slice(), [shellune_ai::ContextChip::File(new)] if new.content == "health=degraded" && !new.unredacted)
    );
    let (req, _, path) = begin(cx);
    std::fs::write(&path, b"partial download").unwrap();
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.simulate_files_disconnect_for_test(session, cx)
        })
    });
    redraw(cx);
    assert!(remote.cancelled_ops().contains(&req));
    assert!(
        !path.exists(),
        "a detached channel cannot report a late completion"
    );
    assert!(cx.debug_bounds("ai.attach.cancel.0").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_context_len_for_test()),
        1
    );
}

#[gpui::test]
async fn remote_file_suggestions_search_the_whole_directory_before_limiting_results(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let remote = open_files(cx, &view, session);
    set_remote_dir(
        cx,
        &view,
        session,
        &remote,
        "/srv",
        (0..160)
            .map(|index| {
                DirEntry::new(format!("worker-{index:03}.log"), FileKind::File, None).unwrap()
            })
            .collect(),
    );
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.open_ai_panel(cx);
            v.focus_ai_prompt_for_test(window, cx);
            v.set_ai_prompt_for_test("Inspect @worker-146", cx);
        })
    });
    cx.run_until_parked();
    let items = cx.update(|_, app| view.read(app).ai_mention_items_for_test(app));
    assert!(
        items.iter().any(|(_, name)| name == "worker-146.log"),
        "{items:?}"
    );
    assert!(
        remote.op_requests().is_empty(),
        "filtering the directory never downloads a file"
    );
    tap(cx, "enter");
    cx.run_until_parked();
    assert!(
        matches!(remote.op_requests().last(),Some(FileOpRequest::DownloadToTemp{remote_path,..}) if remote_path == "/srv/worker-146.log")
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("Inspect ")
    );
    click(cx, "ai.attach.cancel.0");
    click(cx, "ai.attach.trigger");
    type_here(cx, "worker-119");
    tap(cx, "enter");
    cx.run_until_parked();
    assert!(
        matches!(remote.op_requests().last(),Some(FileOpRequest::DownloadToTemp{remote_path,..}) if remote_path == "/srv/worker-119.log")
    );
    click(cx, "ai.attach.cancel.0");
}
