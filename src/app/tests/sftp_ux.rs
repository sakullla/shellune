//! Editing a remote file in an external editor.

use super::*;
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

    // 7. R7: Built-in syntax-highlighted light viewer & quick inline editor
    //    (LF/CRLF preservation, find, undo/redo, diff review, unsaved guard,
    //     UploadFromTemp conflict interception, and 1 MiB / binary guards).
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/etc/nginx",
        vec![
            DirEntry::new("nginx.conf", FileKind::File, Some(64)).unwrap(),
            DirEntry::new("blob.bin", FileKind::File, Some(16)).unwrap(),
            DirEntry::new(
                "huge.log",
                FileKind::File,
                Some((crate::app::files::preview::INLINE_EDIT_MAX_BYTES + 128) as u64),
            )
            .unwrap(),
        ],
    );
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(id, "nginx.conf", cx);
        });
    });
    vcx.run_until_parked();
    let (prev_req, prev_temp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected preview DownloadToTemp, got {other:?}"),
    };
    let crlf_original = "server {\r\n    listen 80;\r\n    # main\r\n}\r\n";
    std::fs::write(&prev_temp, crlf_original.as_bytes()).expect("seed crlf nginx.conf");
    let nginx_meta = RemoteFileMeta {
        size: crlf_original.len() as u64,
        modified_unix: Some(1_700_000_200),
        permissions: Some(0o640),
    };
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: prev_req,
        remote_path: "/etc/nginx/nginx.conf".to_owned(),
        local_temp_path: prev_temp.clone(),
        meta: nginx_meta.clone(),
    });
    pump_files(vcx, &view);
    let hl = vcx
        .update(|_w, app| view.read(app).files_preview_highlight_info_for_test(id))
        .expect("highlighted preview");
    assert_eq!(hl.0, Some("nginx"));
    assert_eq!(hl.1, "CRLF");
    assert!(hl.2 > 0, "nginx.conf preview carries syntax-colored spans");
    assert!(vcx.debug_bounds("files.preview.inline_edit").is_some());

    // Enter inline edit mode.
    click(vcx, "files.preview.inline_edit");
    assert!(vcx.debug_bounds("files.inline.editor").is_some());
    assert!(vcx.debug_bounds("files.inline.gutter").is_some());
    assert!(vcx.debug_bounds("files.inline.tabs").is_some());

    // Edit text, verify dirty + diff counts, test undo/redo, and test in-file find.
    let editor = vcx
        .update(|_w, app| view.read(app).files_inline_editor_for_test(id))
        .expect("inline editor TextArea");
    vcx.update(|_w, app| {
        editor.update(app, |area, cx| {
            area.replace_all("server {\n    listen 443;\n    # main\n}\n", cx);
        });
    });
    vcx.run_until_parked();
    let summary = vcx
        .update(|_w, app| view.read(app).files_inline_edit_summary_for_test(id, app))
        .expect("inline summary");
    assert!(summary.0, "edited draft is dirty");
    assert_eq!(summary.1, "CRLF");
    assert_eq!((summary.2, summary.3), (1, 1));

    // Undo restores clean baseline; Redo restores edit.
    click(vcx, "files.inline.undo");
    let after_undo = vcx
        .update(|_w, app| view.read(app).files_inline_edit_summary_for_test(id, app))
        .expect("summary after undo");
    assert!(!after_undo.0, "undo returns to clean baseline");
    click(vcx, "files.inline.redo");
    let after_redo = vcx
        .update(|_w, app| view.read(app).files_inline_edit_summary_for_test(id, app))
        .expect("summary after redo");
    assert!(after_redo.0, "redo restores dirty edit");

    // In-file find counts matches.
    click(vcx, "files.inline.find.toggle");
    assert!(vcx.debug_bounds("files.inline.find.bar").is_some());
    let find_field = vcx
        .update(|_w, app| view.read(app).files_inline_find_field_for_test(id))
        .expect("inline find field");
    vcx.update(|_w, app| {
        find_field.update(app, |field, cx| field.set_text("listen", cx));
    });
    vcx.run_until_parked();
    let after_find = vcx
        .update(|_w, app| view.read(app).files_inline_edit_summary_for_test(id, app))
        .expect("summary after find");
    assert_eq!(after_find.4, 1, "find locates matching occurrence");

    // Review diff tab renders diff summary & hunks.
    click(vcx, "files.inline.tab.diff");
    assert!(vcx.debug_bounds("files.inline.diff").is_some());
    assert!(vcx.debug_bounds("files.inline.diff.summary").is_some());

    // Closing while dirty triggers unsaved-changes confirmation instead of silent discard.
    click(vcx, "files.edit.discard");
    assert!(vcx.debug_bounds("files.inline.unsaved_confirm").is_some());
    click(vcx, "files.inline.unsaved_cancel");
    assert!(vcx.debug_bounds("files.inline.unsaved_confirm").is_none());

    // Save to remote uses UploadFromTemp with conflict check and preserves CRLF line endings.
    click(vcx, "files.inline.save");
    let (inline_up_req, inline_up_force) = match remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp {
            request,
            force,
            expected,
            ..
        }) => {
            assert_eq!(expected.permissions, Some(0o640));
            (*request, *force)
        }
        other => panic!("expected inline UploadFromTemp, got {other:?}"),
    };
    assert!(
        !inline_up_force,
        "normal inline save enforces conflict guard"
    );
    let saved_bytes = std::fs::read(&prev_temp).expect("read staged inline save");
    assert_eq!(
        std::str::from_utf8(&saved_bytes).unwrap(),
        "server {\r\n    listen 443;\r\n    # main\r\n}\r\n",
        "inline save preserves original CRLF line endings"
    );

    // Simulate remote conflict -> blocks overwrite, offers diff/reload/force overwrite.
    remote.reply_op(FileOpResponse::Conflict {
        request: inline_up_req,
        remote_path: "/etc/nginx/nginx.conf".to_owned(),
        expected: nginx_meta,
        actual: RemoteFileMeta {
            size: 50,
            modified_unix: Some(1_700_000_250),
            permissions: Some(0o640),
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.edit.conflict").is_some());
    assert!(vcx.debug_bounds("files.inline.conflict_diff").is_some());
    assert!(vcx.debug_bounds("files.edit.reload_remote").is_some());
    assert!(vcx.debug_bounds("files.edit.force_upload").is_some());

    // Force overwrite sends UploadFromTemp with force=true and clears dirty on reply.
    click(vcx, "files.edit.force_upload");
    let force_req = match remote.op_requests().last() {
        Some(FileOpRequest::UploadFromTemp { request, force, .. }) => {
            assert!(*force, "explicit overwrite sets force=true");
            *request
        }
        other => panic!("expected forced UploadFromTemp, got {other:?}"),
    };
    remote.reply_op(FileOpResponse::UploadedFromTemp {
        request: force_req,
        remote_path: "/etc/nginx/nginx.conf".to_owned(),
        meta: RemoteFileMeta {
            size: saved_bytes.len() as u64,
            modified_unix: Some(1_700_000_300),
            permissions: Some(0o640),
        },
    });
    pump_files(vcx, &view);
    let after_save = vcx
        .update(|_w, app| view.read(app).files_inline_edit_summary_for_test(id, app))
        .expect("summary after save");
    assert!(!after_save.0, "save clears dirty state");
    click(vcx, "files.edit.discard");

    // Binary file & >1 MiB file are guarded against inline edit and offer safe fallback.
    // Re-populate listing after the post-save directory refresh.
    set_remote_dir(
        vcx,
        &view,
        id,
        &remote,
        "/etc/nginx",
        vec![
            DirEntry::new("nginx.conf", FileKind::File, Some(64)).unwrap(),
            DirEntry::new("blob.bin", FileKind::File, Some(16)).unwrap(),
            DirEntry::new(
                "huge.log",
                FileKind::File,
                Some((crate::app::files::preview::INLINE_EDIT_MAX_BYTES + 128) as u64),
            )
            .unwrap(),
        ],
    );
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(id, "blob.bin", cx);
        });
    });
    vcx.run_until_parked();
    let (bin_req, bin_temp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected binary DownloadToTemp, got {other:?}"),
    };
    std::fs::write(&bin_temp, [0u8, 1, 2, 3, 255]).expect("seed binary");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: bin_req,
        remote_path: "/etc/nginx/blob.bin".to_owned(),
        local_temp_path: bin_temp,
        meta: RemoteFileMeta {
            size: 5,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.fallback").is_some());
    assert!(vcx.debug_bounds("files.preview.inline_edit").is_none());

    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.files_open_remote_preview(id, "huge.log", cx);
        });
    });
    vcx.run_until_parked();
    let (huge_req, huge_temp) = match remote.op_requests().last() {
        Some(FileOpRequest::DownloadToTemp {
            request,
            local_temp_path,
            ..
        }) => (*request, local_temp_path.clone()),
        other => panic!("expected oversized preview DownloadToTemp, got {other:?}"),
    };
    std::fs::write(
        &huge_temp,
        "x".repeat(crate::app::files::preview::INLINE_EDIT_MAX_BYTES + 128),
    )
    .expect("seed >1 MiB text");
    remote.reply_op(FileOpResponse::DownloadedToTemp {
        request: huge_req,
        remote_path: "/etc/nginx/huge.log".to_owned(),
        local_temp_path: huge_temp,
        meta: RemoteFileMeta {
            size: (crate::app::files::preview::INLINE_EDIT_MAX_BYTES + 128) as u64,
            modified_unix: None,
            permissions: None,
        },
    });
    pump_files(vcx, &view);
    assert!(vcx.debug_bounds("files.preview.inline_edit").is_none());
    assert!(vcx.debug_bounds("files.preview.inline_oversized").is_some());
    assert!(vcx.debug_bounds("files.preview.download").is_some());
    assert!(vcx.debug_bounds("files.edit.switch_external").is_some());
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
