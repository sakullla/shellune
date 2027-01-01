//! The remote file view and its transfers.

use super::*;

/// Runs one command of the file view's "⋯" menu.
fn files_more(cx: &mut VisualTestContext, command: &str) {
    click(cx, "files.more");
    click(cx, command);
}

/// The names the view shows, in the order it lists them.
fn listed_names(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> Vec<String> {
    cx.update(|_window, app| {
        view.read(app)
            .files_browser(id)
            .and_then(|browser| browser.state().listing().cloned())
            .map(|listing| {
                listing
                    .entries()
                    .iter()
                    .map(|entry| entry.name().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Naming a new folder, a late answer, and the end of the session, in one file view.
#[gpui::test]
fn the_file_view_checks_names_drops_foreign_answers_and_ends_with_its_session(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view_with_host(cx, |host| {
        host.set_sftp_remote_dir(Some("/srv/missing/"));
    });
    let id = live_remote(cx, &view);
    // The host's SFTP start folder is tried first; an unreadable one falls back to the
    // login folder and says so (R4).
    let answers = FileAnswers::accepting();
    let channel = answers.clone();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(channel), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "session.files");
    let start = match answers.requests().last() {
        Some(shellune_core::BrowseRequest::List { request, path }) => {
            assert_eq!(
                path, "/srv/missing",
                "the host's start folder is normalized before it is asked for"
            );
            *request
        }
        other => panic!("the host's start folder was expected, got {other:?}"),
    };
    answers.fail(
        start,
        shellune_core::BrowseFailure::NotFound {
            path: "/srv/missing".to_owned(),
        },
    );
    pump_files(cx, &view);
    redraw(cx);
    assert!(
        cx.debug_bounds("files.notice").is_some(),
        "the unreadable start folder is said beside the listing"
    );
    let home = match answers.requests().last() {
        Some(shellune_core::BrowseRequest::Home { request }) => *request,
        other => panic!("the fallback asks for home, got {other:?}"),
    };
    answers.reply(
        home,
        "/home/deploy",
        &[
            ("docs", shellune_core::FileKind::Directory),
            ("notes.txt", shellune_core::FileKind::File),
        ],
    );
    pump_files(cx, &view);
    redraw(cx);
    assert_eq!(
        listed_names(cx, &view, id),
        ["docs", "notes.txt"],
        "the fallback folder is shown"
    );
    let before = answers.requests().len();

    files_more(cx, "files.menu.new");
    let mut typed = 0;
    for (name, wrong) in [("another path", "a/b"), ("a name that is taken", "docs")] {
        clear_field(cx, "files.question.input", typed);
        type_into(cx, "files.question.input", wrong);
        typed = wrong.chars().count();
        click(cx, "files.question.confirm");
        assert_eq!(answers.requests().len(), before, "{name}: nothing is sent");
        assert!(
            cx.debug_bounds("files.question.problem").is_some(),
            "{name}: the reason is shown"
        );
        assert_eq!(
            cx.update(|_, app| view.read(app).files_question_text().map(str::to_owned)),
            Some(wrong.to_owned()),
            "{name}: the question stays open with what was typed"
        );
    }
    click(cx, "files.question.cancel");

    // An answer with a number this view never asked for.
    answers.changed(
        99,
        shellune_core::MutationOutcome::new(
            shellune_core::MutationAction::Delete {
                path: "/home/other/secret".to_owned(),
                kind: shellune_core::FileKind::File,
            },
            vec![shellune_core::MutationStep::done(
                "/home/other/secret",
                Some(shellune_core::FileKind::File),
            )],
        ),
    );
    pump_files(cx, &view);
    assert!(
        cx.debug_bounds("files.report").is_none(),
        "foreign answer: not reported here"
    );
    assert_eq!(
        listed_names(cx, &view, id),
        ["docs", "notes.txt"],
        "foreign answer: the listing is untouched"
    );

    let pane = cx
        .update(|_, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal exists");
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            let lost = SourceEvent::Lost("the channel was closed".to_owned());
            assert!(pane.adopt_events(pane.tag(), vec![lost], cx));
        })
    });
    cx.run_until_parked();
    assert!(
        !cx.update(|_, app| view.read(app).files_visible(id)),
        "session ended: no listing is kept"
    );
    assert!(
        !cx.update(|_, app| view.update(app, |view, cx| view.pump_files_for_test(cx))),
        "session ended: the polling stops"
    );
    assert!(
        !cx.update(|_, app| view.read(app).files_can_browse(id)),
        "session ended: the file view is not offered"
    );
}

#[gpui::test]
async fn the_delete_question_names_the_target_and_a_partial_failure_is_reported(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    let before = answers.requests().len();

    // The first row is the directory, so the question is about a recursive delete.
    // An entry with its own row and its own two actions fits in the panel: a question
    // about a target the user cannot see is not a confirmation of anything.
    let panel = bounds_of(cx, "files.panel");
    let row = bounds_of(cx, "files.row.0");
    assert!(
        row.size.width <= panel.size.width,
        "the row of an entry stays inside the file view: {row:?} vs {panel:?}"
    );
    assert!(
        bounds_of(cx, "files.delete.0").size.width <= panel.size.width,
        "the delete button of a row is inside the file view"
    );

    click(cx, "files.delete.0");
    assert!(
        cx.debug_bounds("files.question").is_some(),
        "deleting asks first"
    );
    assert!(
        cx.debug_bounds("files.question.target").is_some(),
        "the full path is part of the question"
    );
    assert!(
        cx.debug_bounds("files.question.kind").is_some(),
        "what is being deleted is part of the question"
    );
    assert!(
        cx.debug_bounds("files.question.note").is_some(),
        "a directory takes its contents with it, and the question says so"
    );

    // Cancelling sends nothing at all.
    click(cx, "files.question.cancel");
    assert!(
        !cx.update(|_window, app| view.read(app).files_question_open()),
        "the question is closed"
    );
    assert_eq!(
        answers.requests().len(),
        before,
        "cancelling a delete sends no change"
    );
    assert_eq!(
        listed_names(cx, &view, id),
        vec!["docs".to_owned(), "notes.txt".to_owned()],
        "the list did not change either"
    );

    click(cx, "files.delete.0");
    click(cx, "files.question.confirm");
    let sent = answers.requests();
    assert_eq!(
        sent.last(),
        Some(&shellune_core::BrowseRequest::Delete {
            request: 2,
            path: "/home/deploy/docs".to_owned(),
            kind: shellune_core::FileKind::Directory,
        }),
        "the confirmed delete names the path and the kind: {sent:?}"
    );

    // The server removed one item and refused another, which is reported as such.
    answers.changed(
        2,
        shellune_core::MutationOutcome::new(
            shellune_core::MutationAction::Delete {
                path: "/home/deploy/docs".to_owned(),
                kind: shellune_core::FileKind::Directory,
            },
            vec![
                shellune_core::MutationStep::done(
                    "/home/deploy/docs/readme.txt",
                    Some(shellune_core::FileKind::File),
                ),
                shellune_core::MutationStep::failed(
                    "/home/deploy/docs/locked.txt",
                    Some(shellune_core::FileKind::File),
                    shellune_core::BrowseFailure::PermissionDenied {
                        path: "/home/deploy/docs/locked.txt".to_owned(),
                    },
                ),
                shellune_core::MutationStep::failed(
                    "/home/deploy/docs",
                    Some(shellune_core::FileKind::Directory),
                    shellune_core::BrowseFailure::Refused {
                        reason: "an item inside this directory was not deleted".to_owned(),
                    },
                ),
            ],
        ),
    );
    pump_files(cx, &view);
    assert!(
        cx.debug_bounds("files.report").is_some(),
        "the result is reported"
    );
    assert!(
        cx.debug_bounds("files.report.step.0").is_some()
            && cx.debug_bounds("files.report.step.1").is_some()
            && cx.debug_bounds("files.report.step.2").is_some(),
        "every item the server reached is listed, not just the first failure"
    );

    // The list that follows is the server's, not the report's.
    answers.reply(
        3,
        "/home/deploy",
        &[
            ("docs", shellune_core::FileKind::Directory),
            ("notes.txt", shellune_core::FileKind::File),
        ],
    );
    pump_files(cx, &view);
    assert_eq!(
        listed_names(cx, &view, id),
        vec!["docs".to_owned(), "notes.txt".to_owned()],
        "the partially deleted directory is still there, because the server still has it"
    );
}

#[gpui::test]
async fn closing_a_session_with_a_running_transfer_warns_first_and_cancels_only_that_session(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let (_files, first_transfers) = open_transfers(cx, &view, first);

    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/a.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();
    let task = first_transfers.starts()[0].transfer;
    let hint = shellune_core::ResumeHint {
        partial: "/home/deploy/.shellune-part-kept".to_owned(),
        record: "C:/temp/kept.json".to_owned(),
        offset: 2048,
        generation: 1,
    };
    first_transfers.push(shellune_core::TransferEvent::progress(
        task,
        2048,
        Some(8192),
    ));
    first_transfers.push(shellune_core::TransferEvent {
        transfer: task,
        update: shellune_core::TransferUpdate::Checkpoint(hint.clone()),
    });
    pump_files(cx, &view);

    // A second session with a transfer of its own, which must survive.
    let second = live_remote_second(cx, &view, first);
    let (_files, second_transfers) = open_transfers(cx, &view, second);
    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/b.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();

    // Closing the first session asks before it cancels anything.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.request_close_session(first, cx));
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("session.close.question").is_some(),
        "the effect on the transfers is stated first"
    );
    assert!(
        cx.debug_bounds("session.close.task.0").is_some(),
        "the task that would stop is listed, not only counted"
    );
    assert!(
        cx.debug_bounds("session.close.task.1").is_none(),
        "the other session's task is not in this list"
    );
    let listed = cx
        .update(|_window, app| view.read(app).interrupt_line_for_test(task))
        .expect("the task is still known");
    assert!(
        listed.contains("C:/work/a.txt"),
        "the warning names the source: {listed}"
    );
    assert!(
        listed.contains("/home/deploy/a.txt"),
        "the warning names the target: {listed}"
    );
    assert!(
        first_transfers.cancels().is_empty(),
        "asking is not cancelling"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(first)),
        1
    );

    // Cancelling the close leaves everything running.
    click(cx, "session.close.cancel");
    assert_eq!(
        cx.update(|_window, app| view.read(app).closing_for_test()),
        None,
        "the question goes away and nothing is closed"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(first)),
        1,
        "the session and its transfer are untouched"
    );

    // The question is the shared dialog over the window: the way out comes first, the
    // close last, both inside the window, and Escape keeps everything running (R5).
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.request_close_session(first, cx));
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("session.close.question.backdrop").is_some(),
        "the close question dims the window behind it"
    );
    let viewport = cx.update(|window, _app| window.viewport_size());
    let keep = bounds_of(cx, "session.close.cancel");
    let stop = bounds_of(cx, "session.close.confirm");
    assert!(
        keep.origin.x < stop.origin.x || keep.origin.y < stop.origin.y,
        "closing is the last action: keep {keep:?}, close {stop:?}"
    );
    assert_within_width(stop, viewport, "the close action");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).closing_for_test()),
        None,
        "Escape answers the question with the way out"
    );
    assert!(first_transfers.cancels().is_empty(), "Escape stops nothing");
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(first)),
        1
    );

    // Confirming closes the session, cancels its own task and leaves the other one alone.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.request_close_session(first, cx));
    });
    cx.run_until_parked();
    click(cx, "session.close.confirm");
    assert_eq!(first_transfers.cancels(), vec![task]);
    assert!(
        second_transfers.cancels().is_empty(),
        "the other session's transfer keeps running"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(second)),
        1
    );
    assert_eq!(
        cx.update(|_window, app| view
            .read(app)
            .workspace()
            .session(first)
            .map(|session| matches!(session.state(), SessionState::Closed))),
        Some(true),
        "the session really closed"
    );
    let closed = cx.update(|_window, app| {
        view.read(app)
            .transfer_tasks()
            .into_iter()
            .find(|listed| listed.id() == task)
            .expect("the interrupted task stays in the list")
            .state()
            .clone()
    });
    assert!(!closed.is_success());
    assert_eq!(
        closed.resume().map(|item| item.offset),
        Some(2048),
        "the checkpoint already reported is kept when the session goes"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(second)),
        1
    );
}

#[gpui::test]
async fn a_resumed_transfer_keeps_its_partial_when_the_connection_ends_and_a_later_offset(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (_files, transfers) = open_transfers(cx, &view, id);

    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/report.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();
    let started = transfers.starts();
    let task = started[0].transfer;
    let destination = started[0].destination.clone();
    let stale = shellune_core::ResumeHint {
        partial: "/home/deploy/.shellune-part-original".to_owned(),
        record: "C:/temp/original.json".to_owned(),
        offset: 1024,
        generation: 1,
    };
    transfers.push(shellune_core::TransferEvent::progress(
        task,
        1024,
        Some(8192),
    ));
    transfers.push(shellune_core::TransferEvent {
        transfer: task,
        update: shellune_core::TransferUpdate::Checkpoint(stale.clone()),
    });
    pump_files(cx, &view);

    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote terminal exists");
    let tag = cx.update(|_window, app| pane.read(app).tag());
    let accepted = cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.adopt_events(
                tag,
                vec![SourceEvent::Lost("the channel was closed".to_owned())],
                cx,
            )
        })
    });
    assert!(accepted, "the event belongs to this session");
    cx.run_until_parked();

    let invented = {
        let parent = destination
            .rsplit_once('/')
            .map(|(directory, _name)| directory)
            .expect("the target is inside a directory");
        format!("{parent}/{}{task}", shellune_core::PARTIAL_PREFIX)
    };
    let detail = cx
        .update(|_window, app| view.read(app).transfer_detail_for_test(task))
        .expect("the task is listed");
    assert!(
        detail.contains(&stale.partial),
        "the residue is the partial file the resume was writing: {detail}"
    );
    assert!(
        !detail.contains(&invented),
        "the list must not name a partial file this attempt never created: {detail}"
    );
    assert!(
        detail.contains("1.0 KB"),
        "the frozen checkpoint is still shown: {detail}"
    );

    let flushed = shellune_core::ResumeHint {
        offset: 4096,
        ..stale.clone()
    };
    transfers.push(shellune_core::TransferEvent {
        transfer: task,
        update: shellune_core::TransferUpdate::Failed {
            failure: shellune_core::TransferFailure::ConnectionLost,
            residue: Some(flushed.partial.clone()),
            resume: Some(flushed.clone()),
        },
    });
    pump_files(cx, &view);
    let tasks = cx.update(|_window, app| view.read(app).transfer_tasks());
    let failed = tasks
        .iter()
        .find(|listed| listed.id() == task)
        .expect("the task stays listed");
    assert!(!failed.state().is_success());
    assert_eq!(failed.state().resume(), Some(&flushed));
    assert_eq!(failed.state().residue(), Some(flushed.partial.as_str()));
    let detail = cx
        .update(|_window, app| view.read(app).transfer_detail_for_test(task))
        .expect("the task is listed");
    assert!(
        detail.contains("4.0 KB"),
        "the later flushed offset replaces the stale checkpoint: {detail}"
    );
    assert!(detail.contains(&flushed.partial), "{detail}");
}
