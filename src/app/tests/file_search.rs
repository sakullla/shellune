//! The file panel: its focus, its menus and its delete question.

//! Reopening a file view and searching it share a channel, not request state.
use super::*;
use shellune_core::{
    BrowseFailure, BrowseRequest,
    FileKind::{Directory, File},
};

/// The file view's stop that holds the keyboard, for a test that says where it is.
fn files_stop(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) -> Option<(FileSource, FilesStop)> {
    cx.update(|window, app| view.read(app).files_keyboard_stop(window, app))
}

/// The names one column shows, in the order it shows them (R14).
fn column_rows(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    source: FileSource,
) -> Vec<String> {
    cx.update(|_window, app| view.read(app).files_rows_for_test(id, source))
}

/// Every deletion the scripted connection was asked for, in the order it was asked (R14).
fn deleted_paths(answers: &FileAnswers) -> Vec<String> {
    answers
        .requests()
        .into_iter()
        .filter_map(|request| match request {
            shellune_core::BrowseRequest::Delete { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

/// Ends the terminal of `id` with `reason`, the way a shell that stopped or a
/// connection that dropped reaches its pane.
fn lose_pane_with(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    id: SessionId,
    reason: &str,
) {
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the session has a terminal");
    let tag = cx.update(|_window, app| pane.read(app).tag());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.adopt_events(tag, vec![SourceEvent::Lost(reason.to_owned())], cx);
        });
    });
    cx.run_until_parked();
    assert!(matches!(
        session_state(cx, view, id),
        Some(SessionState::Disconnected(_))
    ));
}

fn requested(channel: &FileAnswers, path: &str) -> u64 {
    match channel.requests().last().unwrap() {
        BrowseRequest::List {
            request,
            path: actual,
        } => {
            assert_eq!(actual, path);
            *request
        }
        other => panic!("expected list of {path}, got {other:?}"),
    }
}

#[gpui::test]
async fn files_delete_confirmation_refuses_a_different_folder_or_a_newly_recursive_target(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let remote = open_files(cx, &view, id);
    click(cx, "files.delete.1");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.files_list_at_for_test(id, FileSource::Remote, "/archive", cx)
        })
    });
    remote.reply(
        requested(&remote, "/archive"),
        "/archive",
        &[("notes.txt", File)],
    );
    pump_files(cx, &view);
    click(cx, "files.question.confirm");
    assert!(cx.debug_bounds("files.question.problem").is_some());
    assert!(deleted_paths(&remote).is_empty());
    click(cx, "files.question.cancel");
    click(cx, "files.delete.0");
    click(cx, "files.refresh");
    remote.reply(
        requested(&remote, "/archive"),
        "/archive",
        &[("notes.txt", Directory)],
    );
    pump_files(cx, &view);
    click(cx, "files.question.confirm");
    assert!(cx.debug_bounds("files.question.problem").is_some());
    assert!(deleted_paths(&remote).is_empty());
    click(cx, "files.question.cancel");
    every_file_form_keeps_its_answers_in_view(cx, &view, id, &remote);
}

/// In the smallest window, at every text size and spacing and in both languages, each form
/// of the file view shows both of its buttons whole, beside the terminal and in the drawer.
/// What does not fit above them is scrolled to, by the wheel and by the keyboard.
fn every_file_form_keeps_its_answers_in_view(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    remote: &FileAnswers,
) {
    use crate::app::theme::{UiDensity, Zoom};
    let folder = "/archive/releases of the year/2026-12 candidate builds";
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.files_list_at_for_test(id, FileSource::Remote, folder, cx)
        })
    });
    let entries = [
        ("docs", Directory),
        ("a.txt", File),
        ("b.txt", File),
        ("c.txt", File),
        ("d.txt", File),
        ("e.txt", File),
    ];
    remote.reply(requested(remote, folder), folder, &entries);
    pump_files(cx, view);
    redraw(cx);
    let settle = |cx: &mut VisualTestContext, window, locale, density, zoom| {
        cx.simulate_resize(window);
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                view.set_ui_density_for_test(density, cx);
                view.set_zoom_for_test(zoom, cx);
            })
        });
        redraw(cx);
        redraw(cx);
    };
    let turn = |cx: &mut VisualTestContext, at: gpui::Point<Pixels>, by: f32| {
        cx.simulate_mouse_move(at, None, Modifiers::default());
        cx.simulate_event(ScrollWheelEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.0), px(by))),
            modifiers: Modifiers::default(),
            touch_phase: Default::default(),
        });
        redraw(cx);
    };
    // What opens each form, and the first and the last thing above its buttons.
    let heading = "files.question.heading";
    let forms: [(&str, &str, &str, &str); 9] = [
        (
            "more",
            "files.menu.new_file",
            heading,
            "files.question.input",
        ),
        ("more", "files.menu.new", heading, "files.question.input"),
        ("more", "files.menu.goto", heading, "files.question.input"),
        ("row", "files.menu.rename", heading, "files.question.input"),
        ("row", "files.menu.chmod", heading, "files.question.input"),
        ("row", "files.menu.delete", heading, "files.question.note"),
        ("", "files.upload", heading, "files.question.recursive"),
        ("", "files.download.1", heading, "files.question.recursive"),
        (
            "marked",
            "files.menu.delete",
            heading,
            "files.question.note",
        ),
    ];
    for drawer in [false, true] {
        settle(
            cx,
            design_window(),
            Locale::English,
            UiDensity::Auto,
            Zoom::Regular,
        );
        if drawer {
            pick(cx, "files.more", "files.menu.dock");
            redraw(cx);
        }
        for (from, opener, first, last) in forms {
            settle(
                cx,
                design_window(),
                Locale::English,
                UiDensity::Auto,
                Zoom::Regular,
            );
            match from {
                "more" => pick(cx, "files.more", opener),
                "row" | "marked" => {
                    if from == "marked" {
                        click(cx, "files.mark.all");
                        redraw(cx);
                    }
                    right_click(cx, "files.row.1");
                    redraw(cx);
                    click(cx, opener);
                }
                _ => {
                    click(cx, "files.row.1");
                    click(cx, opener);
                }
            }
            for locale in [Locale::English, Locale::Chinese] {
                for density in [
                    UiDensity::Compact,
                    UiDensity::Regular,
                    UiDensity::Comfortable,
                ] {
                    for zoom in Zoom::ALL {
                        settle(cx, size(px(720.0), px(480.0)), locale, density, zoom);
                        let what = format!(
                            "{from} {opener}, drawer {drawer}, {locale:?} {density:?} {zoom:?}"
                        );
                        let answers = |cx: &mut VisualTestContext| {
                            let panel = bounds_of(cx, "files.panel");
                            for button in ["files.question.cancel", "files.question.confirm"] {
                                let at = bounds_of(cx, button);
                                assert_inside_bounds(at, panel, &format!("{what}: {button}"));
                            }
                        };
                        answers(cx);
                        let rows = bounds_of(cx, "files.question.rows");
                        assert!(
                            rows.size.height >= px(48.0)
                                && rows.bottom() <= bounds_of(cx, "files.question.confirm").top(),
                            "{what}: {rows:?}"
                        );
                        let at = point(rows.left() + px(6.0), rows.center().y);
                        for (by, edge) in [(-2000.0, last), (2000.0, first)] {
                            turn(cx, at, by);
                            let edge_at = bounds_of(cx, edge);
                            assert_inside_bounds(edge_at, rows, &format!("{what}: {edge}"));
                            answers(cx);
                        }
                        // Back to the first control of the form, and on to its answer.
                        for (key, steps) in [("shift-tab", 7), ("tab", 8)] {
                            for _ in 0..steps {
                                press_key(cx, key);
                                redraw(cx);
                                let selector = match files_stop(cx, view).map(|(_, stop)| stop) {
                                    Some(FilesStop::QuestionLocal) => "files.question.input",
                                    Some(FilesStop::QuestionRemote) => "files.question.remote",
                                    Some(FilesStop::QuestionSftp) => "files.question.protocol.sftp",
                                    Some(FilesStop::QuestionScp) => "files.question.protocol.scp",
                                    Some(FilesStop::QuestionRecursive) => {
                                        "files.question.recursive"
                                    }
                                    Some(FilesStop::QuestionCancel) => continue,
                                    _ => break,
                                };
                                let held = bounds_of(cx, selector);
                                assert_inside_bounds(held, rows, &format!("{what}: {selector}"));
                                if selector.ends_with("input") || selector.ends_with("remote") {
                                    let label = bounds_of(cx, &format!("{selector}.label"));
                                    assert_inside_bounds(
                                        label,
                                        rows,
                                        &format!("{what}: its label"),
                                    );
                                }
                            }
                        }
                        assert_eq!(
                            files_stop(cx, view).map(|(_, stop)| stop),
                            Some(FilesStop::QuestionConfirm),
                            "{what}"
                        );
                    }
                }
            }
            if opener == "files.menu.new_file" {
                // A refused name says why, in view, however little room there is.
                click(cx, "files.question.confirm");
                redraw(cx);
                assert_inside_bounds(
                    bounds_of(cx, "files.question.problem"),
                    bounds_of(cx, "files.question.rows"),
                    &format!("{opener}, drawer {drawer}: the reason"),
                );
            }
            click(cx, "files.question.cancel");
            if from == "marked" {
                settle(
                    cx,
                    design_window(),
                    Locale::English,
                    UiDensity::Auto,
                    Zoom::Regular,
                );
                click(cx, "files.mark.all");
            }
            redraw(cx);
        }
    }
}

#[gpui::test]
async fn the_two_rows_the_filter_and_the_row_commands_work_by_pointer_and_keyboard(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    // As the application starts: Escape and the shortcuts are actions, answered before
    // any key listener.
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let remote = open_files(cx, &view, id);
    let header = bounds_of(cx, "files.header");
    let toolbar = bounds_of(cx, "files.toolbar");
    assert!(toolbar.bottom() <= header.top() + px(0.5));
    let columns = bounds_of(cx, "files.sort.name");
    assert!(
        columns.top() - header.bottom() < px(16.0),
        "nothing stands between the path row {header:?} and the columns {columns:?}"
    );
    for one_click in ["files.upload", "files.up", "files.refresh", "files.follow"] {
        assert!(cx.debug_bounds(one_click).is_some(), "{one_click}");
    }
    assert!(cx.debug_bounds("files.filter").is_none());

    // The shortcut unfolds it, an empty one folds on Escape, and one that hides names
    // stays until it is cleared.
    click(cx, "files.row.0");
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("files.filter").is_some());
    // An empty filter narrows nothing, so there is no number.
    assert!(cx.debug_bounds("files.filter.count").is_none());
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("files.filter").is_none());
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
    filter_files(cx, "note");
    click(cx, "files.filter.toggle");
    assert!(cx.debug_bounds("files.filter").is_some());
    assert!(cx.debug_bounds("files.filter.count").is_some());
    press_key(cx, "escape");
    assert_eq!(column_rows(cx, &view, id, FileSource::Remote).len(), 2);
    click(cx, "files.filter.toggle");
    redraw(cx);
    assert!(cx.debug_bounds("files.filter").is_none());
    assert!(cx.update(|_, app| view.read(app).files_open_for_test(id)));

    // Commands and boxes are quiet until the pointer or the keyboard is on their row.
    click(cx, "files.row.0");
    for hidden in ["files.actions.1.hidden", "files.check.1.hidden"] {
        assert!(cx.debug_bounds(hidden).is_some(), "{hidden}");
    }
    click(cx, "files.row.1");
    for state in [
        "files.actions.1.shown",
        "files.check.1.shown",
        "files.actions.0.hidden",
        "files.check.0.hidden",
    ] {
        assert!(cx.debug_bounds(state).is_some(), "{state}");
    }
    let mut walk = Vec::new();
    for _ in 0..4 {
        press_key(cx, "tab");
        walk.push(files_stop(cx, &view).expect("a stop").1);
    }
    assert_eq!(walk, (0..4).map(FilesStop::RowAction).collect::<Vec<_>>());
    // The last command is delete: Enter asks, and the answer is still the user's.
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.question").is_some());
    click(cx, "files.question.cancel");
    click(cx, "files.row.1");
    let mut walk = Vec::new();
    for _ in 0..9 {
        press_key(cx, "tab");
        walk.push(files_stop(cx, &view).expect("a stop").1);
    }
    assert!(
        !walk.contains(&FilesStop::Filter),
        "a folded filter is not a stop: {walk:?}"
    );
    assert_eq!(
        walk[4..],
        [
            FilesStop::Follow,
            FilesStop::ToolbarUpload,
            FilesStop::FilterToggle,
            FilesStop::More,
            FilesStop::Close,
        ]
    );
    press_key(cx, "shift-tab");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.menu").is_some());
    for command in [
        "files.menu.new_file",
        "files.menu.new",
        "files.menu.goto",
        "files.menu.bookmarks",
        "files.menu.search",
        "files.menu.hidden",
        "files.menu.copy_path",
        "files.menu.cd_terminal",
    ] {
        assert!(cx.debug_bounds(command).is_some(), "{command}");
    }
    press_key(cx, "escape");
    // One mark brings every box into view, and leaves a marked row's size readable.
    click(cx, "files.mark.0");
    click(cx, "files.mark.1");
    assert!(cx.debug_bounds("files.check.1.shown").is_some());
    assert!(cx.debug_bounds("files.mark.all.shown").is_some());
    assert!(cx.debug_bounds("files.actions.0.hidden").is_some());
    assert!(cx.debug_bounds("files.actions.1.shown").is_some());
    press_key(cx, "escape");

    // The listing holds entries alone, so the keyboard's row is in view wherever it goes.
    // Going up has its button and Backspace, which stop at the root.
    let answer = |cx: &mut VisualTestContext, path: &str, entries: &[(&str, _)]| {
        remote.reply(requested(&remote, path), path, entries);
        pump_files(cx, &view);
        redraw(cx);
    };
    let folder = shellune_core::FileKind::Directory;
    let names: Vec<String> = (0..200).map(|index| format!("file-{index:03}")).collect();
    let long: Vec<_> = names.iter().map(|name| (name.as_str(), File)).collect();
    click(cx, "files.row.0");
    press_key(cx, "backspace");
    answer(cx, "/home", &long);
    let walk = |cx: &mut VisualTestContext, place: &str| {
        for (key, index) in [("end", 199), ("up", 198), ("home", 0), ("down", 1)] {
            press_key(cx, key);
            redraw(cx);
            let list = bounds_of(cx, "files.list");
            let row = bounds_of(cx, &format!("files.row.{index}"));
            assert!(
                row.top() >= list.top() - px(0.5) && row.bottom() <= list.bottom() + px(0.5),
                "{key} in {place}: {row:?} in {list:?}"
            );
        }
    };
    walk(cx, "/home");
    click(cx, "files.up");
    answer(cx, "/", &long);
    walk(cx, "/");
    let asked = remote.requests().len();
    press_key(cx, "backspace");
    assert_eq!(remote.requests().len(), asked, "nothing is above the root");
    press_key(cx, "f5");
    answer(cx, "/", &[]);
    assert!(cx.debug_bounds("files.empty").is_some());
    press_key(cx, "f5");
    for (path, entry) in [("/", "home"), ("/home", "deploy")] {
        answer(cx, path, &[(entry, folder)]);
        press_key(cx, "home");
        press_key(cx, "enter");
    }
    answer(cx, "/home/deploy", &[("docs", folder), ("notes.txt", File)]);

    // Narrowing the dock folds commands into the menu instead of cutting them off.
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    for locale in [Locale::English, Locale::Chinese] {
        for width in [340.0, 400.0, 460.0, 620.0] {
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_files_dock_width_for_test(Some(width), cx);
                })
            });
            redraw(cx);
            let panel = bounds_of(cx, "files.panel");
            for control in ["files.upload", "files.filter.toggle", "files.more"] {
                let control_bounds = bounds_of(cx, control);
                assert!(
                    control_bounds.left() >= panel.left()
                        && control_bounds.right() <= panel.right(),
                    "{control} at {width} in {locale:?}: {control_bounds:?} in {panel:?}"
                );
            }
        }
    }

    every_way_out_of_a_file_menu_says_where_the_keyboard_goes(cx, &view, id, &remote);
    the_list_keeps_the_keyboard_when_the_control_that_had_it_goes(cx, &view, id, &remote);
}

/// Every way a focused control of the file view leaves the screen hands the keyboard to
/// its column's list, and nothing typed next reaches the shell. Ends disconnected.
fn the_list_keeps_the_keyboard_when_the_control_that_had_it_goes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    remote: &FileAnswers,
) {
    let pane = cx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let sent = sent_bytes(&pane, cx);
    let names: Vec<String> = (0..200).map(|index| format!("file-{index:03}")).collect();
    let entries: Vec<_> = names.iter().map(|name| (name.as_str(), File)).collect();
    let list = |cx: &mut VisualTestContext, path: &str, entries: &[(&str, _)]| {
        remote.reply(requested(remote, path), path, entries);
        pump_files(cx, view);
        redraw(cx);
    };
    let on_a_command = |cx: &mut VisualTestContext| {
        click(cx, "files.row.1");
        press_key(cx, "tab");
        assert_eq!(
            files_stop(cx, view),
            Some((FileSource::Remote, FilesStop::RowAction(0)))
        );
    };
    let on_the_list = |cx: &mut VisualTestContext, source: FileSource, why: &str| {
        redraw(cx);
        assert_eq!(
            files_stop(cx, view),
            Some((source, FilesStop::Body)),
            "{why}"
        );
        press_key(cx, "home");
        press_key(cx, "down");
        press_key(cx, "up");
        assert_eq!(sent_bytes(&pane, cx), sent, "{why}");
    };

    on_a_command(cx);
    press_key(cx, "f5");
    on_the_list(cx, FileSource::Remote, "refresh");
    list(cx, "/home/deploy", &entries);
    on_the_list(cx, FileSource::Remote, "the row did not come back");
    press_key(cx, "f2");
    assert!(cx.debug_bounds("files.question").is_some());
    press_key(cx, "escape");

    on_a_command(cx);
    let rows = bounds_of(cx, "files.list");
    cx.simulate_event(ScrollWheelEvent {
        position: rows.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-3000.0))),
        modifiers: Modifiers::default(),
        touch_phase: Default::default(),
    });
    on_the_list(cx, FileSource::Remote, "the wheel took the row out of view");

    on_a_command(cx);
    press_key(cx, "backspace");
    on_the_list(cx, FileSource::Remote, "parent folder");
    list(cx, "/home", &entries);
    on_the_list(cx, FileSource::Remote, "parent folder read");

    // Rename and delete from the row's own commands.
    on_a_command(cx);
    press_key(cx, "tab");
    press_key(cx, "tab");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.question").is_some());
    cx.simulate_input("x");
    press_key(cx, "enter");
    on_the_list(cx, FileSource::Remote, "rename sent");
    let answer = |cx: &mut VisualTestContext| {
        let (request, action) = match remote.requests().last().cloned() {
            Some(BrowseRequest::Rename { request, from, to }) => {
                (request, shellune_core::MutationAction::Rename { from, to })
            }
            Some(BrowseRequest::Delete {
                request,
                path,
                kind,
            }) => (
                request,
                shellune_core::MutationAction::Delete { path, kind },
            ),
            other => panic!("expected a change, got {other:?}"),
        };
        let step = shellune_core::MutationStep::done("/home/file-001", Some(File));
        remote.changed(
            request,
            shellune_core::MutationOutcome::new(action, vec![step]),
        );
        pump_files(cx, view);
        list(cx, "/home", &entries);
    };
    answer(cx);
    on_the_list(cx, FileSource::Remote, "renamed");
    on_a_command(cx);
    press_key(cx, "shift-tab");
    for _ in 0..4 {
        press_key(cx, "tab");
    }
    press_key(cx, "enter");
    assert_eq!(
        files_stop(cx, view),
        Some((FileSource::Remote, FilesStop::QuestionCancel))
    );
    press_key(cx, "tab");
    press_key(cx, "enter");
    on_the_list(cx, FileSource::Remote, "delete sent");
    answer(cx);
    on_the_list(cx, FileSource::Remote, "deleted");

    // The filter goes with the list it narrows; the row it hides was its command's.
    on_a_command(cx);
    press_key(cx, "ctrl-f");
    cx.simulate_input("file-15");
    cx.run_until_parked();
    press_key(cx, "f5");
    on_the_list(cx, FileSource::Remote, "refresh from the filter");
    list(cx, "/home", &entries);
    assert!(cx.debug_bounds("files.actions.1.hidden").is_some());
    on_the_list(cx, FileSource::Remote, "filtered");
    click(cx, "files.filter.toggle");
    press_key(cx, "escape");
    press_key(cx, "escape");

    on_a_command(cx);
    cx.update(|_, app| view.update(app, |view, cx| view.toggle_files_dual_pane(cx)));
    on_the_list(cx, FileSource::Remote, "both columns");
    on_a_command(cx);
    click(cx, "files.show.local");
    on_the_list(cx, FileSource::Local, "this computer");
    click(cx, "files.show.remote");
    on_the_list(cx, FileSource::Remote, "the server");

    // Without SFTP and without room to dock, "⋯" still says how the panel is laid out.
    let wide = cx.update(|window, _| window.viewport_size());
    cx.simulate_resize(size(px(720.0), px(480.0)));
    redraw(cx);
    click(cx, "files.row.1");
    while files_stop(cx, view).map(|(_, stop)| stop) != Some(FilesStop::More) {
        press_key(cx, "tab");
    }
    press_key(cx, "f5");
    redraw(cx);
    remote.fail(
        requested(remote, "/home"),
        BrowseFailure::Unavailable {
            reason: "no sftp".into(),
        },
    );
    pump_files(cx, view);
    redraw(cx);
    press_key(cx, "enter");
    for line in ["files.menu.dual", "files.menu.dock"] {
        assert!(cx.debug_bounds(line).is_some(), "{line}");
    }
    press_key(cx, "escape");
    on_the_list(cx, FileSource::Remote, "the menu without SFTP");
    cx.simulate_resize(wide);
    redraw(cx);
    assert!(cx.debug_bounds("files.more").is_some());

    // The file channel goes while the session lives on: its shell gets nothing.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.simulate_files_disconnect_for_test(id, cx)
        })
    });
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    for key in ["up", "tab", "f2", "enter"] {
        press_key(cx, key);
    }
    assert_eq!(sent_bytes(&pane, cx), sent, "the file channel closed");

    for drawer in [false, true] {
        for automatic in [false, true] {
            a_lost_connection_leaves_the_keyboard_a_way_back(cx, view, id, drawer, automatic);
        }
    }
}

/// Closes the menus of the file view every way there is, and runs every line of them:
/// the keyboard ends on the list, or on what the line opened, and never in the shell.
fn every_way_out_of_a_file_menu_says_where_the_keyboard_goes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    remote: &FileAnswers,
) {
    const LIST: Option<FilesStop> = Some(FilesStop::Body);
    const FIELD: Option<FilesStop> = Some(FilesStop::QuestionLocal);
    let pane = cx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let stop = |cx: &mut VisualTestContext| files_stop(cx, view).map(|(_, stop)| stop);
    let read_again = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.files_list_at_for_test(id, FileSource::Remote, "/home/deploy", cx)
            })
        });
        let entries = [("docs", Directory), ("notes.txt", File)];
        remote.reply(requested(remote, "/home/deploy"), "/home/deploy", &entries);
        pump_files(cx, view);
        redraw(cx);
    };
    let open = |cx: &mut VisualTestContext, from: &'static str| {
        click(cx, "files.row.1");
        if from == "files.more" {
            click(cx, from);
        } else {
            right_click(cx, from);
        }
        redraw(cx);
        assert!(cx.debug_bounds("files.menu").is_some(), "{from}");
    };
    read_again(cx);

    for from in ["files.row.0", "files.row.1", "files.list", "files.more"] {
        for way in ["Escape", "a press outside", "the palette", "the tab list"] {
            let sent = sent_bytes(&pane, cx);
            open(cx, from);
            match way {
                "Escape" => {}
                "a press outside" => {
                    cx.simulate_click(point(px(5.0), px(400.0)), Modifiers::default())
                }
                "the palette" => cx.update(|window, app| {
                    view.update(app, |view, cx| view.toggle_palette(window, cx))
                }),
                _ => cx.update(|window, app| {
                    view.update(app, |view, cx| view.toggle_tab_list(window, cx))
                }),
            }
            redraw(cx);
            if way != "a press outside" {
                press_key(cx, "escape");
            }
            redraw(cx);
            assert!(cx.debug_bounds("files.menu").is_none(), "{from}, {way}");
            assert_eq!(stop(cx), LIST, "{from}, {way}");
            press_key(cx, "up");
            press_key(cx, "enter");
            assert_eq!(sent_bytes(&pane, cx), sent, "{from}, {way}");
            read_again(cx);
        }
    }

    // What each line leaves the keyboard on. `None` is a layer of its own.
    let run = |cx: &mut VisualTestContext,
               from: &'static str,
               line: &'static str,
               lands: Option<FilesStop>| {
        let sent = sent_bytes(&pane, cx);
        open(cx, from);
        click(cx, line);
        redraw(cx);
        assert_eq!(stop(cx), lands, "{from}, {line}");
        // These two type into the shell on purpose; the keyboard still stays.
        let typed = sent_bytes(&pane, cx);
        let types = line.ends_with("_terminal");
        assert_eq!(typed != sent, types, "{from}, {line}");
        press_key(cx, "up");
        press_key(cx, "down");
        assert_eq!(sent_bytes(&pane, cx), typed, "{from}, {line}");
        if lands != LIST {
            press_key(cx, "escape");
            redraw(cx);
            assert_eq!(stop(cx), LIST, "{from}, {line}, then Escape");
            assert_eq!(sent_bytes(&pane, cx), typed, "{from}, {line}, then Escape");
        }
        read_again(cx);
    };
    let delete = Some(FilesStop::QuestionCancel);
    let search = Some(FilesStop::Filter);
    for (from, lines) in [
        (
            "files.row.0",
            &[
                ("files.menu.open", LIST),
                ("files.menu.to_local", LIST),
                ("files.menu.download", FIELD),
                ("files.menu.cd_terminal", LIST),
                ("files.menu.send_path_terminal", LIST),
                ("files.menu.rename", FIELD),
                ("files.menu.chmod", FIELD),
                ("files.menu.copy_path", LIST),
                ("files.menu.delete", delete),
            ][..],
        ),
        (
            "files.row.1",
            &[
                ("files.menu.view", LIST),
                ("files.menu.edit_external", LIST),
                ("files.menu.to_local", LIST),
                ("files.menu.download", FIELD),
                ("files.menu.send_path_terminal", LIST),
            ],
        ),
        (
            "files.list",
            &[
                ("files.menu.new_file", FIELD),
                ("files.menu.new", FIELD),
                ("files.menu.upload", FIELD),
                ("files.menu.goto", FIELD),
                ("files.menu.bookmarks", None),
                ("files.menu.search", search),
                ("files.menu.hidden", LIST),
                ("files.menu.mark_all", LIST),
                ("files.menu.refresh", LIST),
                ("files.menu.copy_path", LIST),
                ("files.menu.cd_terminal", LIST),
                ("files.menu.send_path_terminal", LIST),
            ],
        ),
        (
            "files.more",
            &[
                ("files.menu.new_file", FIELD),
                ("files.menu.goto", FIELD),
                ("files.menu.bookmarks", None),
                ("files.menu.search", search),
                ("files.menu.hidden", LIST),
                ("files.menu.mark_all", LIST),
                ("files.menu.focus", LIST),
                ("files.menu.focus", LIST),
            ],
        ),
    ] {
        for (line, lands) in lines {
            run(cx, from, line, *lands);
        }
    }

    // Attaching a file opens the assistant, which takes the keys with it.
    let sent = sent_bytes(&pane, cx);
    let wide = cx.update(|window, _| window.viewport_size());
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    open(cx, "files.row.1");
    click(cx, "files.menu.attach_ai");
    redraw(cx);
    assert!(cx.debug_bounds("ai.composer.focused").is_some());
    press_key(cx, "up");
    press_key(cx, "enter");
    assert_eq!(sent_bytes(&pane, cx), sent, "attached to the assistant");

    // Taking turns with the assistant puts both tools' icons in the command row, which
    // keeps Close. Every choice of layout is in the menu, at any width. The tool in front hides the list, not its keys.
    let take_turns = |cx: &mut VisualTestContext| {
        click(cx, "files.row.1");
        while cx.debug_bounds("right_dock.tab.files").is_none() {
            pick(cx, "files.more", "files.menu.dock_layout");
            redraw(cx);
        }
        click(cx, "right_dock.tab.files");
        redraw(cx);
    };
    take_turns(cx);
    click(cx, "files.row.1");
    click(cx, "right_dock.tab.ai");
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    press_key(cx, "up");
    press_key(cx, "enter");
    assert_eq!(sent_bytes(&pane, cx), sent, "the assistant came in front");
    click(cx, "right_dock.tab.files");
    redraw(cx);
    assert!(cx.debug_bounds("files.panel.close").is_some());
    for control in ["right_dock.layout.toggle", "files.dock.toggle"] {
        assert!(cx.debug_bounds(control).is_none(), "{control}");
    }
    run(cx, "files.more", "files.menu.dual", LIST);
    run(cx, "files.more", "files.menu.single", LIST);
    pick(cx, "files.more", "files.menu.dock");
    redraw(cx);
    assert!(cx.debug_bounds("drawer.files.body").is_some());
    // The drawer is no taller for the files than for the other pages.
    let header = bounds_of(cx, "bottom_drawer.header");
    click(cx, "drawer.tab.transfers");
    redraw(cx);
    assert_eq!(bounds_of(cx, "bottom_drawer.header"), header);
    click(cx, "drawer.tab.files");
    redraw(cx);
    assert_eq!(bounds_of(cx, "bottom_drawer.header"), header);
    pick(cx, "files.more", "files.menu.dock");
    redraw(cx);
    take_turns(cx);
    // Closing the panel is the one control that asks for the terminal.
    click(cx, "files.row.1");
    click(cx, "files.panel.close");
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    assert!(cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)));
    assert_eq!(sent_bytes(&pane, cx), sent, "closed");
    cx.update(|_, app| view.update(app, |view, cx| view.toggle_ai_side_panel(cx)));
    redraw(cx);
    assert!(cx.debug_bounds("ai.side_panel").is_none());
    click(cx, "session.files");
    read_again(cx);
    cx.simulate_resize(wide);
    redraw(cx);
}

/// The connection is lost while the keyboard is on the file list. An ended terminal
/// takes it, so Enter and Tab reach the way back; one that reconnects by itself does not,
/// so nothing is typed into the shell it comes back with. Ends connected.
fn a_lost_connection_leaves_the_keyboard_a_way_back(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    drawer: bool,
    automatic: bool,
) {
    let why = format!("drawer: {drawer}, automatic: {automatic}");
    let on_terminal = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            let pane = view.read(app).pane_of(id).cloned();
            pane.is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
        })
    };
    let come_back = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
        cx.run_until_parked();
        redraw(cx);
        cx.update(|_, app| view.read(app).pane_of(id).expect("a new terminal").clone())
    };
    let set_automatic = |cx: &mut VisualTestContext, enabled: bool| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                let config = shellune_core::AutoReconnectConfig {
                    enabled,
                    max_attempts: 4,
                    initial_delay_secs: 3,
                    max_delay_secs: 30,
                };
                view.set_auto_reconnect_for_test(config, cx);
            })
        });
    };
    let lose = |cx: &mut VisualTestContext| {
        if cx.debug_bounds("drawer.close").is_some() {
            click(cx, "drawer.close");
            redraw(cx);
        }
        open_files(cx, view, id);
        if drawer != cx.debug_bounds("drawer.files.body").is_some() {
            pick(cx, "files.more", "files.menu.dock");
            redraw(cx);
        }
        click(cx, "files.row.1");
        press_key(cx, "tab");
        lose_pane_with(view, cx, id, "connection reset");
        redraw(cx);
        assert!(cx.debug_bounds("files.panel").is_none(), "{why}");
    };
    set_automatic(cx, automatic);
    lose(cx);
    if automatic {
        assert!(cx.debug_bounds("terminal.auto_reconnect").is_some());
        assert!(cx.debug_bounds("terminal.failure.enter").is_none());
        assert!(!on_terminal(cx), "{why}");
        press_key(cx, "enter");
        assert!(cx.debug_bounds("terminal.auto_reconnect").is_some());
        for _ in 0..4 {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
        }
        let pane = come_back(cx);
        assert!(!on_terminal(cx), "{why}");
        let sent = sent_bytes(&pane, cx);
        press_key(cx, "up");
        press_key(cx, "enter");
        assert_eq!(sent_bytes(&pane, cx), sent, "{why}");

        // Reconnecting by hand meanwhile is asking for the terminal, by the shortcut too.
        lose(cx);
        assert!(!on_terminal(cx), "{why}");
        cx.dispatch_action(crate::app::actions::ReconnectSession);
        come_back(cx);
        assert!(on_terminal(cx), "the shortcut asked for it, {why}");

        // A drawer opened while the countdown runs is where the user is: giving up does
        // not take the keyboard out of it.
        lose(cx);
        if !drawer {
            cx.dispatch_action(crate::app::actions::ToggleBottomDrawer);
            redraw(cx);
        }
        click(cx, "drawer.tab.transfers");
        redraw(cx);
        redraw(cx);
        let in_drawer = |cx: &mut VisualTestContext| {
            cx.update(|window, app| {
                let drawer = view.read(app).bottom_drawer_focus_for_test();
                drawer.contains_focused(window, app)
            })
        };
        assert!(in_drawer(cx), "{why}");
        cx.update(|_, app| {
            view.update(app, |view, cx| view.cancel_auto_reconnect_for_test(id, cx))
        });
        redraw(cx);
        redraw(cx);
        assert!(in_drawer(cx), "the user opened the drawer, {why}");
        cx.update(|_, app| view.update(app, |view, cx| view.reconnect_session(id, cx)));
        come_back(cx);

        // Giving the automatic reconnect up leaves an ended terminal like any other.
        lose(cx);
        assert!(!on_terminal(cx), "{why}");
        cx.update(|_, app| {
            view.update(app, |view, cx| view.cancel_auto_reconnect_for_test(id, cx))
        });
        redraw(cx);
        redraw(cx);
    }
    assert!(on_terminal(cx), "{why}");
    assert!(cx.debug_bounds("terminal.failure.enter").is_some(), "{why}");
    press_key(cx, "tab");
    assert!(!on_terminal(cx), "Tab goes to the banner, {why}");
    press_key(cx, "shift-tab");
    assert!(on_terminal(cx), "{why}");
    press_key(cx, "enter");
    assert!(
        cx.debug_bounds("terminal.failure").is_none(),
        "Enter reconnects, {why}"
    );
    come_back(cx);
    set_automatic(cx, false);
}
