use super::*;
use shellune_storage::session_logs::{LogEntry, LogOutcome, SessionLogs};

#[gpui::test]
async fn session_logs_can_be_found_from_home_previewed_and_forgotten_without_deleting_files(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("local-session-log-palette");
    let path = dir.path().join("example.log");
    std::fs::write(
        &path,
        format!("\x1b[31mred\x1b[0m\r\n{}中文", "x".repeat(4096)),
    )
    .unwrap();
    SessionLogs::update(&dir.path(), |logs| {
        for name in ["alpha", "beta"] {
            logs.entries.push(LogEntry {
                proxy_host_id: None,
                source: name.into(),
                target: format!("user@{name}:22"),
                started_at: 1_700_000_000,
                path: if name == "alpha" {
                    dir.path().join("missing.log")
                } else {
                    path.clone()
                },
                raw: true,
                outcome: LogOutcome::Saved,
            });
        }
    })
    .unwrap();
    let mut workspace = Workspace::new();
    workspace.set_locale(Locale::Chinese);
    workspace.select(Destination::Hosts);
    let store = dir.store();
    let (view, cx) =
        cx.add_window_view(move |_, cx| ShelluneView::with_store(cx, workspace, store));
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    cx.update(|window, app| view.update(app, |view, cx| view.toggle_palette(window, cx)));
    cx.run_until_parked();
    cx.simulate_input("会话记录");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).session_logs_for_test().map(|x| x.0)),
        Some(2)
    );
    assert_fits_inside(bounds_of(cx, "logs.browser"), narrow_window(), "logs");
    click(cx, "logs.row.0");
    assert!(
        cx.debug_bounds("logs.open").is_none(),
        "a missing file cannot be opened"
    );
    click(cx, "logs.back");
    type_into(cx, "logs.search", "user@beta");
    assert_eq!(
        cx.update(|_, app| view.read(app).session_logs_for_test().map(|x| x.0)),
        Some(1)
    );
    press_key(cx, "enter");
    // Continuous virtualized viewer shows both the ANSI-stripped start and trailing CJK
    // without manual 4 KiB paging buttons (R4).
    assert!(cx.debug_bounds("logs.next").is_none());
    assert!(cx.update(|_, app| {
        view.read(app)
            .session_logs_for_test()
            .unwrap()
            .1
            .is_some_and(|text| {
                text.starts_with("red\n") && !text.contains('\x1b') && text.ends_with("中文")
            })
    }));
    // The file can disappear between preview and Open. A fresh error
    // must remain readable without blocking Back or Forget.
    let moved = path.with_extension("moved");
    std::fs::rename(&path, &moved).unwrap();
    click(cx, "logs.open");
    assert!(bounds_of(cx, "logs.notice.0").bottom() <= bounds_of(cx, "logs.forget").top());
    std::fs::rename(moved, &path).unwrap();
    click(cx, "logs.forget");
    assert_eq!(SessionLogs::load(&dir.path()).unwrap().entries.len(), 1);
    assert!(path.exists());
    press_key(cx, "escape");
    assert!(cx.update(|_, app| view.read(app).session_logs_for_test().is_none()));
}

#[gpui::test]
async fn session_logs_fit_both_languages_themes_and_all_text_sizes(cx: &mut TestAppContext) {
    let corners = [
        (
            Locale::Chinese,
            theme::ThemeChoice::Light,
            narrow_window(),
            Zoom::Comfortable,
        ),
        (
            Locale::English,
            theme::ThemeChoice::Dark,
            narrow_window(),
            Zoom::Comfortable,
        ),
        (
            Locale::English,
            theme::ThemeChoice::Light,
            design_window(),
            Zoom::Regular,
        ),
        (
            Locale::Chinese,
            theme::ThemeChoice::Dark,
            design_window(),
            Zoom::Compact,
        ),
    ];
    for (locale, theme, size, zoom) in corners {
        {
            let mut workspace = Workspace::new();
            workspace.set_locale(locale);
            let (view, vcx) =
                cx.add_window_view(move |_, cx| ShelluneView::with_workspace(cx, workspace));
            let root = vcx.update(|_, app| view.read(app).data_root_for_test());
            SessionLogs::update(&root, |logs| {
                for index in 0..6 {
                    logs.entries.push(LogEntry {
                        proxy_host_id: None,
                        source: format!("server {index} {}", "long name ".repeat(15)),
                        target: format!("user@{}org:22", "edge-network.".repeat(17)),
                        started_at: 1_700_000_000,
                        path: root.join(format!("missing{index}.log")),
                        raw: index % 2 == 0,
                        outcome: LogOutcome::Unfinished,
                    });
                }
            })
            .unwrap();
            vcx.simulate_resize(size);
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme, cx);
                    view.set_zoom_for_test(zoom, cx);
                    view.open_session_logs(None, cx);
                })
            });
            redraw(vcx);
            for id in [
                "logs.browser",
                "logs.close",
                "logs.search",
                "logs.options",
                "logs.row.0",
                "logs.time.0",
            ] {
                assert_fits_inside(bounds_of(vcx, id), size, id);
            }
            let time = bounds_of(vcx, "logs.time.0");
            assert!(time.size.width > time.size.height * 3.0, "{time:?}");
            let row = bounds_of(vcx, "logs.row.0");
            assert!(row.size.height < px(100.0), "{row:?}");
            for _ in 0..5 {
                press_key(vcx, "down");
            }
            press_key(vcx, "up");
            redraw(vcx);
            let area = bounds_of(vcx, "logs.browser.body");
            let last = bounds_of(vcx, "logs.row.4");
            assert!(
                last.top() >= area.top() - px(1.0) && last.bottom() <= area.bottom() + px(1.0),
                "{last:?} in {area:?}"
            );
            press_key(vcx, "enter");
            let target = bounds_of(vcx, "logs.target");
            assert!(target.size.height > time.size.height, "{target:?}");
            assert!(target.right() <= area.right());
            press_key(vcx, "escape");
            for _ in 0..4 {
                press_key(vcx, "up");
            }
            click(vcx, "logs.options");
            for id in [
                "logs.browser",
                "logs.choose",
                "logs.plain",
                "logs.raw",
                "logs.back",
            ] {
                assert_fits_inside(bounds_of(vcx, id), size, id);
            }
            click(vcx, "logs.back");
        }
        close_test_windows(cx);
    }
}

#[gpui::test]
async fn session_logs_isolation_filtering_fail_closed_and_paging(cx: &mut TestAppContext) {
    // 1) Local shells: default off, fail-closed on missing directory, per-session isolation,
    //    scope toggle, format options, and finalize on close.
    {
        let Some((view, vcx)) = two_shells(cx) else {
            return;
        };
        let root = vcx.update(|_, app| view.read(app).data_root_for_test());
        assert!(!root.join("session_logs.json").exists());
        let tabs = vcx.update(|_, app| view.read(app).open_tabs());
        let id = tabs[0];

        // Fail closed when target log directory does not exist.
        let missing = root.join("unmounted");
        SessionLogs::update(&root, |logs| logs.directory = Some(missing.clone())).unwrap();
        vcx.update(|_, app| view.update(app, |view, cx| view.start_session_log(id, cx)));
        assert!(!missing.exists());
        assert!(SessionLogs::load(&root).unwrap().entries.is_empty());
        assert!(vcx.update(|_, app| {
            view.read(app)
                .pane_of(id)
                .unwrap()
                .read(app)
                .logging()
                .is_none()
        }));

        // Reset directory, add an unrelated entry, start logging idempotently, and isolate output.
        SessionLogs::update(&root, |logs| {
            logs.directory = None;
            logs.entries.push(LogEntry {
                proxy_host_id: None,
                source: "other".into(),
                target: "other@other:22".into(),
                started_at: 0,
                path: root.join("other.log"),
                raw: false,
                outcome: LogOutcome::Saved,
            });
        })
        .unwrap();
        vcx.update(|_, app| {
            view.update(app, |view, cx| {
                view.start_session_log(id, cx);
                view.start_session_log(id, cx);
            })
        });
        let records = SessionLogs::load(&root).unwrap();
        assert_eq!(records.entries.len(), 2);
        assert!(!records.entries[0].raw);
        assert_eq!(records.entries[0].outcome, LogOutcome::Unfinished);
        feed_session(vcx, &view, id, b"recorded\r\n");
        feed_session(vcx, &view, tabs[1], b"never include this\r\n");

        // Scope toggle filters to active session vs all, and format options persist.
        vcx.update(|_, app| view.update(app, |view, cx| view.open_session_logs(Some(id), cx)));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, app| view.read(app).session_logs_for_test().unwrap().0),
            1
        );
        click(vcx, "logs.scope");
        assert_eq!(
            vcx.update(|_, app| view.read(app).session_logs_for_test().unwrap().0),
            2
        );
        click(vcx, "logs.options");
        click(vcx, "logs.raw");
        assert!(SessionLogs::load(&root).unwrap().raw);
        click(vcx, "logs.plain");
        assert!(!SessionLogs::load(&root).unwrap().raw);
        press_key(vcx, "escape");

        vcx.update(|_, app| view.update(app, |view, cx| view.close_session(id, cx)));
        let records = SessionLogs::load(&root).unwrap();
        assert_eq!(records.entries[0].outcome, LogOutcome::Saved);
        let text = std::fs::read_to_string(&records.entries[0].path).unwrap();
        assert!(text.contains("recorded"));
        assert!(!text.contains("never include this"));
    }
    close_test_windows(cx);

    // 2) Long OSC control strings stay hidden in the continuous virtualized viewer,
    //    and SSH logs keep original endpoint.
    let dir = TempDir::new("logs-osc-and-ssh-edit");
    let path = dir.path().join("raw.log");
    std::fs::write(
        &path,
        format!("before\x1b]0;{}\x07visible", "x".repeat(9000)),
    )
    .unwrap();
    SessionLogs::update(&dir.path(), |logs| {
        logs.entries.push(LogEntry {
            proxy_host_id: None,
            source: "example".into(),
            target: "user@example.org:22".into(),
            started_at: 1_700_000_000,
            path,
            raw: true,
            outcome: LogOutcome::Saved,
        });
    })
    .unwrap();
    let mut host = stored_host("console", "server.example.org", 22, "user", None);
    let mut book = seed(&dir.store(), vec![host.clone()]);
    let (view, vcx) = snippet_view(cx, &dir);
    vcx.update(|_, app| view.update(app, |view, cx| view.open_session_logs(None, cx)));
    vcx.run_until_parked();
    click(vcx, "logs.row.0");
    assert!(
        vcx.debug_bounds("logs.next").is_none() && vcx.debug_bounds("logs.previous").is_none(),
        "4 KiB manual paging buttons are replaced by continuous virtualized viewing"
    );
    assert_eq!(
        vcx.update(|_, app| view
            .read(app)
            .session_logs_for_test()
            .unwrap()
            .1
            .unwrap()
            .to_owned()),
        "beforevisible"
    );
    press_key(vcx, "escape");

    let id = live_remote(vcx, &view);
    host.set_address("other.example.org").unwrap();
    book.update_connection(
        shellune_core::ConnectionRecord::Ssh(host.clone()),
        host.id(),
    )
    .unwrap();
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.adopt_hosts_for_test(book, cx);
            assert_eq!(
                view.book_for_test().host(host.id()).unwrap().target(),
                host.target()
            );
            view.start_session_log(id, cx);
            view.stop_session_log(id, cx);
            view.open_session_logs(Some(id), cx);
            assert_eq!(view.session_logs_for_test().unwrap().0, 1);
        })
    });
    let logs = SessionLogs::load(&dir.path()).unwrap();
    assert_eq!(logs.entries[0].target, "user@server.example.org:22");
}

#[gpui::test]
async fn session_logs_finish_on_serial_switch_and_disconnect_and_follow_the_device(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("logs-serial-reopen");
    let mut book = HostBook::new();
    let record = serial_record("console", "COM3");
    let original_target = record.target();
    let host = record.id();
    book.insert_connection(record).unwrap();
    dir.store().save(&book).unwrap();
    let (view, cx) = snippet_view(cx, &dir);
    let (link, _port, _peer) = scripted_serial();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.queue_scripted_serial_for_test("COM3", link);
            view.connect_saved_connection_for_test(host, cx);
        })
    });
    cx.run_until_parked();
    let id = cx.update(|_, app| view.read(app).active_session().unwrap());
    let (next, _port2, _peer2) = scripted_serial();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.start_session_log(id, cx);
            view.queue_scripted_serial_for_test("COM4", next);
            view.switch_serial_device_for_test(id, "COM4".into(), cx);
        })
    });
    cx.run_until_parked();
    let logs = SessionLogs::load(&dir.path()).unwrap();
    assert_eq!(logs.entries[0].target, original_target);
    assert_eq!(logs.entries[0].outcome, LogOutcome::Saved);
    let pane = cx.update(|_, app| view.read(app).pane_of(id).unwrap().clone());
    assert!(cx.update(|_, app| pane.read(app).logging().is_none()));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.start_session_log(id, cx);
            view.open_session_logs(Some(id), cx);
            assert_eq!(view.session_logs_for_test().unwrap().0, 1);
        })
    });
    cx.run_until_parked();
    press_key(cx, "escape");
    assert!(cx.update(|_, app| view.read(app).session_logs_for_test().is_none()));
    let logs = SessionLogs::load(&dir.path()).unwrap();
    assert!(logs.entries[0].target.starts_with("COM4@"));
    let failed = logs.entries[0].path.clone();
    std::fs::remove_file(&failed).unwrap();
    let (next, _port3, _peer3) = scripted_serial();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.queue_scripted_serial_for_test("COM4", next);
            view.switch_serial_baud_for_test(id, 9600, cx);
        })
    });
    cx.run_until_parked();
    let logs = SessionLogs::load(&dir.path()).unwrap();
    assert_eq!(logs.entries[0].outcome, LogOutcome::Failed);
    assert!(cx.update(|_, app| pane.read(app).logging().is_none()));
    assert!(
        cx.update(|_, app| view.read(app).toast_titles())
            .iter()
            .any(|title| title.contains(failed.file_name().unwrap().to_str().unwrap()))
    );
    cx.update(|_, app| view.update(app, |view, cx| view.start_session_log(id, cx)));
    cx.run_until_parked();
    assert_fits_inside(
        bounds_of(cx, "serial.disconnect"),
        tall_window(),
        "serial.disconnect",
    );
    click(cx, "serial.disconnect");
    assert!(!cx.update(|_, app| pane.read(app).state().accepts_input()));
    assert!(cx.update(|_, app| pane.read(app).logging().is_none()));
    let logs = SessionLogs::load(&dir.path()).unwrap();
    assert_eq!(logs.entries[0].outcome, LogOutcome::Saved);
    assert!(logs.entries[0].target.starts_with("COM4@9600 "));
}

#[gpui::test]
async fn session_logs_serial_palette_failures_and_toolbar_clickability(cx: &mut TestAppContext) {
    // 1) Palette refreshes on write failure and disconnect; write + index failures stack cleanly.
    {
        let mut workspace = Workspace::new();
        workspace.set_locale(Locale::English);
        let (view, vcx) =
            cx.add_window_view(move |_, cx| ShelluneView::with_workspace(cx, workspace));
        vcx.simulate_resize(narrow_window());
        vcx.run_until_parked();
        let (link, _port, _peer) = scripted_serial();
        let id = mount_scripted_serial(&view, vcx, "console", "COM3", false, link);
        let root = vcx.update(|_, app| view.read(app).data_root_for_test());
        let pane = vcx.update(|_, app| view.read(app).pane_of(id).unwrap().clone());
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                view.start_session_log(id, cx);
                view.toggle_palette(window, cx);
            })
        });
        vcx.run_until_parked();
        type_here(vcx, "session log");
        let titles =
            |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).palette_titles());
        assert!(titles(vcx).contains(&"Stop session log".into()));
        let path = SessionLogs::load(&root).unwrap().entries[0].path.clone();
        std::fs::remove_file(path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && vcx.update(|_, app| pane.read(app).logging().is_some())
        {
            feed_session(vcx, &view, id, b"written\r\n");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        redraw(vcx);
        let results = titles(vcx);
        assert!(
            results.contains(&"Start session log".into())
                && !results.contains(&"Stop session log".into()),
            "{results:?}"
        );
        assert!(results.len() < 10, "the search query must be preserved");
        press_key(vcx, "escape");

        // Write and index failure notices stack above options without overlapping.
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                v.start_session_log(id, cx);
                v.open_session_logs(Some(id), cx);
            })
        });
        vcx.run_until_parked();
        let file = SessionLogs::load(&root).unwrap().entries[0].path.clone();
        std::fs::remove_file(&file).unwrap();
        std::fs::write(root.join("session_logs.json"), b"broken").unwrap();
        vcx.update(|_, app| view.update(app, |v, cx| v.stop_session_log(id, cx)));
        redraw(vcx);
        let toast_list = vcx.update(|_, app| view.read(app).toast_titles());
        assert!(
            toast_list
                .iter()
                .any(|s| s.contains("Could not access session logs")),
            "{toast_list:?}"
        );
        assert!(
            toast_list.iter().any(|s| s.contains("couldn't write")),
            "{toast_list:?}"
        );
        assert!(bounds_of(vcx, "logs.notice.0").bottom() <= bounds_of(vcx, "logs.notice.1").top());
        assert!(bounds_of(vcx, "logs.notice.1").bottom() <= bounds_of(vcx, "logs.options").top());
        click(vcx, "logs.options");
        click(vcx, "logs.back");
        press_key(vcx, "escape");

        // Disconnecting removes both Start/Stop session log from an open palette.
        vcx.update(|window, app| {
            view.update(app, |view, cx| view.toggle_palette(window, cx));
        });
        vcx.run_until_parked();
        type_here(vcx, "session log");
        vcx.update(|_, app| pane.update(app, |pane, cx| pane.disconnect_serial(cx)));
        vcx.run_until_parked();
        let results = titles(vcx);
        assert!(
            !results.contains(&"Start session log".into())
                && !results.contains(&"Stop session log".into()),
            "{results:?}"
        );
        assert!(vcx.update(|_, app| view.read(app).palette_open()));
    }
    close_test_windows(cx);

    // 2) Nested unfocused serial toolbar remains clickable below toast stack.
    check_serial_toolbar(cx, true);
}
fn check_serial_toolbar(cx: &mut TestAppContext, nested: bool) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let local = cx.update(|_, app| view.read(app).active_session().unwrap());
    let (link, _port, _peer) = scripted_serial();
    let serial = mount_scripted_serial(&view, cx, "console", "COM3", false, link);
    let pane = cx.update(|_, app| view.read(app).pane_of(serial).unwrap().clone());
    show_remote_terminal(cx, &view, local);
    let index = cx.update(|_, app| {
        view.read(app)
            .open_tabs()
            .iter()
            .position(|id| *id == serial)
            .unwrap()
    });
    right_click(
        cx,
        Box::leak(format!("session.tab.{index}").into_boxed_str()),
    );
    redraw(cx);
    click(cx, "tab.menu.merge_split_right");
    if nested {
        focus_broadcast_pane(cx, &view, serial);
        right_click(cx, "session.tab.0");
        redraw(cx);
        click(cx, "tab.menu.merge_split_down");
        redraw(cx);
        assert_eq!(
            cx.update(|_, app| view
                .read(app)
                .workspace()
                .layout()
                .active_tab()
                .unwrap()
                .pane_count()),
            3
        );
    }
    cx.simulate_resize(narrow_window());
    focus_broadcast_pane(cx, &view, local);
    cx.update(|_, app| view.update(app, |v, cx| v.start_session_log(local, cx)));
    if nested {
        cx.update(|_, app| view.update(app, |v, cx| v.stop_session_log(local, cx)));
    }
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(local)
    );
    assert!(bounds_of(cx, "toasts").bottom() <= bounds_of(cx, "serial.disconnect").top());
    click(cx, "serial.disconnect");
    assert!(!cx.update(|_, app| pane.read(app).state().accepts_input()));
}

#[gpui::test]
async fn log_search_navigates_decoded_matches_preserves_list_and_discards_on_switch(
    cx: &mut TestAppContext,
) {
    for locale in [Locale::Chinese, Locale::English] {
        {
            let dir = TempDir::new("logs-body");
            let path = dir.path().join("raw.log");
            std::fs::write(
                &path,
                format!(
                    "{}中文报错\x1b]0;中文报错\x07{}中文报错",
                    "a\n".repeat(2047) + "\n",
                    "b\n".repeat(2048)
                ),
            )
            .unwrap();
            SessionLogs::update(&dir.path(), |logs| {
                for target in ["alpha", "beta"] {
                    logs.entries.push(LogEntry {
                        proxy_host_id: None,
                        source: "shell".into(),
                        target: target.into(),
                        started_at: 1_700_000_000,
                        path: if target == "alpha" {
                            path.clone()
                        } else {
                            dir.path().join("missing.log")
                        },
                        raw: true,
                        outcome: LogOutcome::Saved,
                    });
                }
            })
            .unwrap();
            let mut workspace = Workspace::new();
            workspace.set_locale(locale);
            let store = dir.store();
            let (view, vcx) =
                cx.add_window_view(move |_, cx| ShelluneView::with_store(cx, workspace, store));
            vcx.simulate_resize(narrow_window());
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    let theme = if locale == Locale::Chinese {
                        theme::ThemeChoice::Dark
                    } else {
                        theme::ThemeChoice::Light
                    };
                    view.set_theme_choice_for_test(theme, cx);
                    view.set_zoom_for_test(Zoom::Comfortable, cx);
                    view.open_session_logs(None, cx);
                })
            });
            vcx.run_until_parked();
            type_into(vcx, "logs.search", "alpha");
            press_key(vcx, "enter");
            click(vcx, "logs.find");
            type_into(vcx, "logs.find_field", "中文报错");
            let selected = |cx: &mut VisualTestContext| {
                cx.update(|_, app| view.read(app).log_match_for_test())
            };
            let assert_visible_hit = |cx: &mut VisualTestContext| {
                let rect = bounds_of(cx, "logs.hit");
                let body = bounds_of(cx, "logs.browser.body");
                assert!(
                    rect.top() >= body.top() && rect.top() + px(32.) <= body.bottom(),
                    "{rect:?} in {body:?}"
                );
                assert!(cx.update(|_, app| {
                    view.read(app)
                        .log_highlight_starts_at_top_for_test("中文报错")
                }));
            };
            assert_eq!(selected(vcx), Some((0, 2, 2)));
            assert_visible_hit(vcx);
            assert_fits_inside(
                bounds_of(vcx, "logs.browser"),
                narrow_window(),
                "body search",
            );
            for id in [
                "logs.find_field",
                "logs.next_hit",
                "logs.prev_hit",
                "logs.end_find",
                "logs.back",
            ] {
                assert_fits_inside(bounds_of(vcx, id), narrow_window(), id);
            }
            press_key(vcx, "enter");
            assert_eq!(selected(vcx), Some((1, 2, 3)));
            assert_visible_hit(vcx);
            click(vcx, "logs.prev_hit");
            assert_eq!(selected(vcx), Some((0, 2, 2)));
            std::fs::rename(&path, path.with_extension("moved")).unwrap();
            click(vcx, "logs.next_hit");
            assert!(selected(vcx).is_none());
            assert!(vcx.debug_bounds("logs.find_status").is_some());
            press_key(vcx, "escape");
            assert!(
                vcx.update(|_, app| view.read(app).session_logs_for_test().unwrap().1.is_some())
            );
            press_key(vcx, "escape");
            assert_eq!(
                vcx.update(|_, app| {
                    let (count, preview) = view.read(app).session_logs_for_test().unwrap();
                    (count, preview.is_none())
                }),
                (1, true),
                "Esc should return to the filtered list"
            );
            press_key(vcx, "enter");
            assert!(vcx.update(|_, app| view.read(app).log_preview_unavailable_for_test()));
        }
        close_test_windows(cx);
    }

    // Switching records discards a pending log search.
    let dir = TempDir::new("logs-switch-pending");
    SessionLogs::update(&dir.path(), |logs| {
        for (target, text) in [("a", "error error"), ("b", "new output")] {
            let path = dir.path().join(format!("{target}.log"));
            std::fs::write(&path, text).unwrap();
            logs.entries.push(LogEntry {
                proxy_host_id: None,
                source: "session".into(),
                target: target.into(),
                started_at: 1_700_000_000,
                path,
                raw: false,
                outcome: LogOutcome::Saved,
            });
        }
    })
    .unwrap();
    let (view, vcx) = hosts_view_at(cx, dir.store(), design_window());
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_session_logs(None, cx);
            view.switch_during_log_search_for_test(cx);
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, app| {
        assert!(view.read(app).log_search_is_empty_for_test());
        assert_eq!(
            view.read(app).session_logs_for_test().unwrap().1,
            Some("new output")
        );
    });
    type_into(vcx, "logs.find_field", "new");
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_match_for_test()),
        Some((0, 1, 1))
    );
}

/// Multi-MB session logs open in the virtualized continuous `uniform_list` viewer with
/// live search, and Escape layers cleanly below left-sidebar overlay (T2-A2 + R4).
#[gpui::test]
async fn multi_mb_virtualized_log_viewer_and_escape_layering_below_left_overlay(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("logs-multi-mb-virtualized");
    let big_path = dir.path().join("production-multi-mb.log");
    let mut payload = String::with_capacity(2_500_000);
    for i in 0..26_000 {
        if i == 25_500 {
            payload.push_str("2026-12-24T12:00:00Z [ERROR] NEEDLE_AT_TAIL_25500\n");
        } else {
            payload.push_str(&format!(
                "2026-12-24T12:00:00Z [INFO] seq={i:05} worker=node-01 payload=0123456789abcdef0123456789abcdef\n"
            ));
        }
    }
    assert!(payload.len() > 2 * 1024 * 1024);
    std::fs::write(&big_path, &payload).unwrap();
    SessionLogs::update(&dir.path(), |logs| {
        logs.entries.push(LogEntry {
            proxy_host_id: None,
            source: "prod-api".into(),
            target: "ops@prod-api:22".into(),
            started_at: 1_700_000_000,
            path: big_path,
            raw: false,
            outcome: LogOutcome::Saved,
        });
    })
    .unwrap();

    let (view, vcx) = hosts_view_at(cx, dir.store(), narrow_window());
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.update(|_, app| {
        view.update(app, |view, cx| view.open_session_logs(None, cx));
    });
    vcx.run_until_parked();
    redraw(vcx);

    // Open the multi-MB log in the virtualized continuous viewer.
    click(vcx, "logs.row.0");
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_line_count_for_test()),
        Some(26_000)
    );
    assert!(vcx.debug_bounds("logs.preview").is_some());
    assert!(vcx.debug_bounds("logs.next").is_none());

    // Live search locates the needle deep in the multi-MB file.
    click(vcx, "logs.find");
    type_into(vcx, "logs.find_field", "NEEDLE_AT_TAIL_25500");
    let matched = vcx.update(|_, app| view.read(app).log_match_for_test());
    assert!(
        matches!(matched, Some((0, 1, page)) if page > 100),
        "live search finds match deep in multi-MB log: {matched:?}"
    );

    // T2-A2 Escape layering: open the non-blocking bottom drawer above Destination::Logs
    // and verify Escape dismisses the higher layer before stepping through Logs layers.
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_bottom_drawer_tab_for_test(
                crate::app::workbench::BottomDrawerTab::Transfers,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "drawer.tab.transfers");
    redraw(vcx);
    assert!(
        vcx.update(|_, app| view.read(app).bottom_drawer_open_for_test()),
        "bottom drawer is open above Destination::Logs"
    );

    // 1st Escape closes bottom drawer only (leaving Find & Logs intact).
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(!vcx.update(|_, app| view.read(app).bottom_drawer_open_for_test()));
    assert!(vcx.update(|_, app| view.read(app).log_find_open_for_test()));

    // 2nd Escape ends Find (leaving Preview intact).
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(!vcx.update(|_, app| view.read(app).log_find_open_for_test()));
    assert!(
        vcx.update(|_, app| view.read(app).session_logs_for_test().unwrap().1.is_some()),
        "Preview stays open after ending Find"
    );

    // 3rd Escape returns to Logs catalog list.
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(
        vcx.update(|_, app| view.read(app).session_logs_for_test().unwrap().1.is_none()),
        "3rd Escape returns to the virtualized log catalog"
    );

    // 4th Escape closes Destination::Logs cleanly.
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).session_logs_for_test().is_none()));
}

/// Keyboard scrolling (`PageDown`, `Down`, `Up`, `PageUp`, `End`, `Home`) scrolls the
/// virtualized `Page::Preview` viewer, and mid-scroll I/O failures surface an explicit
/// error banner with a working Refresh recovery action (T4-A1 P1 regression, R4).
#[gpui::test]
async fn virtualized_log_viewer_keyboard_scrolling_and_mid_scroll_io_error_recovery(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("logs-keyboard-scroll-and-io-error");
    let path = dir.path().join("scrollable.log");
    let mut payload = String::with_capacity(512 * 1024);
    for i in 0..4_000 {
        payload.push_str(&format!(
            "2026-12-25T00:00:00Z [INFO] seq={i:04} payload=0123456789abcdef\n"
        ));
    }
    std::fs::write(&path, &payload).unwrap();
    SessionLogs::update(&dir.path(), |logs| {
        logs.entries.push(LogEntry {
            proxy_host_id: None,
            source: "scroll-host".into(),
            target: "ops@scroll-host:22".into(),
            started_at: 1_700_000_000,
            path: path.clone(),
            raw: false,
            outcome: LogOutcome::Saved,
        });
    })
    .unwrap();

    let (view, vcx) = hosts_view_at(cx, dir.store(), design_window());
    vcx.update(|_, app| {
        view.update(app, |view, cx| view.open_session_logs(None, cx));
    });
    vcx.run_until_parked();
    redraw(vcx);

    click(vcx, "logs.row.0");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_line_count_for_test()),
        Some(4_000)
    );
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_viewer_scroll_y_for_test()),
        Some(0.0)
    );

    // PageDown / Down / Up / PageUp / End / Home drive `preview.viewer_scroll`.
    press_key(vcx, "pagedown");
    redraw(vcx);
    let after_page_down = vcx
        .update(|_, app| view.read(app).log_viewer_scroll_y_for_test())
        .unwrap();
    assert!(
        after_page_down < 0.0,
        "PageDown must scroll the virtualized preview viewer, got {after_page_down}"
    );

    press_key(vcx, "down");
    redraw(vcx);
    let after_down = vcx
        .update(|_, app| view.read(app).log_viewer_scroll_y_for_test())
        .unwrap();
    assert!(
        after_down < after_page_down,
        "Down must scroll further down: {after_down} vs {after_page_down}"
    );

    press_key(vcx, "up");
    redraw(vcx);
    let after_up = vcx
        .update(|_, app| view.read(app).log_viewer_scroll_y_for_test())
        .unwrap();
    assert!(
        after_up > after_down,
        "Up must scroll back toward top: {after_up} vs {after_down}"
    );

    press_key(vcx, "end");
    redraw(vcx);
    let after_end = vcx
        .update(|_, app| view.read(app).log_viewer_scroll_y_for_test())
        .unwrap();
    assert!(
        after_end < after_down,
        "End must jump to the tail of the virtualized log: {after_end} vs {after_down}"
    );

    press_key(vcx, "home");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_viewer_scroll_y_for_test()),
        Some(0.0),
        "Home must return to the top of the log"
    );

    // Externally delete the log file while open at the top, then jump to an uncached tail range.
    std::fs::remove_file(&path).unwrap();
    press_key(vcx, "end");
    redraw(vcx);
    vcx.run_until_parked();
    redraw(vcx);

    assert!(
        vcx.update(|_, app| view.read(app).log_read_error_for_test().is_some()),
        "mid-scroll read I/O failure must be recorded on Preview"
    );
    assert!(
        vcx.debug_bounds("logs.read_error").is_some(),
        "mid-scroll read failure must render an explicit error banner"
    );
    assert!(
        vcx.debug_bounds("logs.refresh").is_some(),
        "mid-scroll read failure must offer a Refresh action"
    );

    // Restore the file and click Refresh -> viewer reloads cleanly.
    std::fs::write(&path, "recovered line 1\nrecovered line 2\n").unwrap();
    click(vcx, "logs.refresh");
    redraw(vcx);
    assert!(
        vcx.update(|_, app| view.read(app).log_read_error_for_test().is_none()),
        "Refresh clears the mid-scroll read error once the file is readable again"
    );
    assert_eq!(
        vcx.update(|_, app| view.read(app).log_line_count_for_test()),
        Some(2)
    );
    assert_eq!(
        vcx.update(|_, app| {
            view.read(app)
                .session_logs_for_test()
                .and_then(|(_, text)| text.map(str::to_owned))
        }),
        Some("recovered line 1\nrecovered line 2".to_owned())
    );
    assert!(
        !vcx.update(|_, app| view.read(app).log_preview_unavailable_for_test()),
        "Refresh restores full preview actions (Find/Open/Reveal)"
    );
}
