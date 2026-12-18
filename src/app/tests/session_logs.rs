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
    assert!(cx.update(|_, app| {
        view.read(app)
            .session_logs_for_test()
            .unwrap()
            .1
            .is_some_and(|text| text.starts_with("red\n") && !text.contains('\x1b'))
    }));
    click(cx, "logs.next");
    assert!(cx.update(|_, app| {
        view.read(app)
            .session_logs_for_test()
            .unwrap()
            .1
            .is_some_and(|text| text.ends_with("中文"))
    }));
    click(cx, "logs.forget");
    assert_eq!(SessionLogs::load(&dir.path()).unwrap().entries.len(), 1);
    assert!(path.exists());
    press_key(cx, "escape");
    assert!(cx.update(|_, app| view.read(app).session_logs_for_test().is_none()));
}

#[gpui::test]
async fn session_logs_fit_both_languages_themes_and_all_text_sizes(cx: &mut TestAppContext) {
    for locale in [Locale::Chinese, Locale::English] {
        for theme in [theme::ThemeChoice::Light, theme::ThemeChoice::Dark] {
            let mut workspace = Workspace::new();
            workspace.set_locale(locale);
            let (view, cx) =
                cx.add_window_view(move |_, cx| ShelluneView::with_workspace(cx, workspace));
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme, cx);
                    view.open_session_logs(None, cx);
                })
            });
            for size in [narrow_window(), design_window()] {
                cx.simulate_resize(size);
                for zoom in Zoom::ALL {
                    cx.update(|_, app| {
                        view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx))
                    });
                    redraw(cx);
                    for id in ["logs.browser", "logs.close", "logs.search", "logs.options"] {
                        assert_fits_inside(bounds_of(cx, id), size, id);
                    }
                    click(cx, "logs.options");
                    for id in [
                        "logs.browser",
                        "logs.choose",
                        "logs.plain",
                        "logs.raw",
                        "logs.back",
                    ] {
                        assert_fits_inside(bounds_of(cx, id), size, id);
                    }
                    click(cx, "logs.back");
                }
            }
        }
    }
}

#[gpui::test]
async fn session_logs_default_off_keep_sessions_separate_and_finalize_on_close(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let root = cx.update(|_, app| view.read(app).data_root_for_test());
    assert!(!root.join("session_logs.json").exists());
    let tabs = cx.update(|_, app| view.read(app).open_tabs());
    let id = tabs[0];
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.start_session_log(id, cx);
            view.start_session_log(id, cx);
        })
    });
    let records = SessionLogs::load(&root).unwrap();
    assert_eq!(records.entries.len(), 1);
    assert!(!records.entries[0].raw);
    assert_eq!(records.entries[0].outcome, LogOutcome::Unfinished);
    feed_session(cx, &view, id, b"recorded\r\n");
    feed_session(cx, &view, tabs[1], b"never include this\r\n");
    cx.update(|_, app| view.update(app, |view, cx| view.close_session(id, cx)));
    let records = SessionLogs::load(&root).unwrap();
    assert_eq!(records.entries[0].outcome, LogOutcome::Saved);
    let text = std::fs::read_to_string(&records.entries[0].path).unwrap();
    assert!(text.contains("recorded"));
    assert!(!text.contains("never include this"));
}

#[gpui::test]
async fn session_logs_filter_to_the_target_and_fail_closed_when_the_folder_disappears(
    cx: &mut TestAppContext,
) {
    let Some((view, cx)) = two_shells(cx) else {
        return;
    };
    let root = cx.update(|_, app| view.read(app).data_root_for_test());
    let id = cx.update(|_, app| view.read(app).active_session().unwrap());
    let missing = root.join("unmounted");
    SessionLogs::update(&root, |logs| logs.directory = Some(missing.clone())).unwrap();
    cx.update(|_, app| view.update(app, |view, cx| view.start_session_log(id, cx)));
    assert!(!missing.exists());
    assert!(SessionLogs::load(&root).unwrap().entries.is_empty());
    assert!(cx.update(|_, app| {
        view.read(app)
            .pane_of(id)
            .unwrap()
            .read(app)
            .logging()
            .is_none()
    }));
    SessionLogs::update(&root, |logs| {
        logs.directory = None;
        logs.entries.push(LogEntry {
            source: "other".into(),
            target: "other@other:22".into(),
            started_at: 0,
            path: root.join("other.log"),
            raw: false,
            outcome: LogOutcome::Saved,
        });
    })
    .unwrap();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.start_session_log(id, cx);
            view.stop_session_log(id, cx);
            view.open_session_logs(Some(id), cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).session_logs_for_test().unwrap().0),
        1
    );
    click(cx, "logs.scope");
    assert_eq!(
        cx.update(|_, app| view.read(app).session_logs_for_test().unwrap().0),
        2
    );
    click(cx, "logs.options");
    click(cx, "logs.raw");
    assert!(SessionLogs::load(&root).unwrap().raw);
    click(cx, "logs.plain");
    assert!(!SessionLogs::load(&root).unwrap().raw);
}
