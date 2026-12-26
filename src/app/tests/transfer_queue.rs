//! Interactions shared by the transfer strip and queue drawer.
use super::*;
use shellune_core::{TransferEvent, TransferId, TransferUpdate};

fn enqueue(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
    names: impl IntoIterator<Item = String>,
) -> Vec<TransferId> {
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let mut tasks = Vec::new();
            for name in names {
                let task = view
                    .transfers_mut_for_test()
                    .upload(session, &name, Some("/srv/releases"))
                    .unwrap();
                tasks.push(task);
            }
            view.sync_transfer_section_for_test(cx);
            tasks
        })
    })
}

#[gpui::test]
async fn inspecting_a_running_upload_never_cancels_it_and_completion_keeps_the_paths(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let (_, transfers) = open_transfers(cx, &view, session);
    let task = enqueue(cx, &view, session, ["/tmp/payload.zip".into()])[0];
    transfers.push(TransferEvent::progress(task, 14, Some(150)));
    pump_files(cx, &view);
    let before = transfers.commands().len();
    click(cx, "transfers.details.0");
    assert!(cx.debug_bounds("transfers.paths.0").is_some());
    tap(cx, "enter");
    assert!(cx.debug_bounds("transfers.paths.0").is_none());
    tap(cx, "space");
    tap(cx, "space");
    click(cx, "transfers.toggle");
    assert!(cx.debug_bounds("transfers.row.0").is_none());
    tap(cx, "enter");
    assert!(cx.debug_bounds("transfers.row.0").is_some());
    click(cx, "files.close");
    go(cx, crate::app::actions::GoToTransfers);
    click(cx, "transfers.center.details.0");
    tap(cx, "enter");
    assert!(cx.debug_bounds("transfers.center.paths.0").is_none());
    tap(cx, "enter");
    assert!(cx.debug_bounds("transfers.center.paths.0").is_some());
    tap(cx, "tab");
    transfers.push(TransferEvent {
        transfer: task,
        update: TransferUpdate::Completed { bytes: 150 },
    });
    pump_files(cx, &view);
    tap(cx, "enter");
    assert!(transfers.cancels().is_empty());
    assert_eq!(transfers.commands().len(), before);
    assert!(cx.debug_bounds("transfers.center.pause.0").is_none());
    assert!(cx.debug_bounds("transfers.center.paths.0").is_some());
    click(cx, "transfers.center.destination.copy.0");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("/srv/releases/payload.zip")
    );
    click(cx, "transfers.center.source.copy.0");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
            .as_deref(),
        Some("/tmp/payload.zip")
    );
    tap(cx, "escape");
    assert!(cx.debug_bounds("transfers.center.paths.0").is_none());
    assert!(cx.debug_bounds("transfers.center.row.0").is_some());
}

#[gpui::test]
async fn long_history_is_virtual_and_search_keeps_the_selected_job_when_another_arrives(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let session = live_remote(cx, &view);
    let (_, transfers) = open_transfers(cx, &view, session);
    let jobs = enqueue(
        cx,
        &view,
        session,
        (0..512).map(|n| format!("/tmp/log-{n:04}.gz")),
    );
    transfers.push(TransferEvent {
        transfer: jobs[12],
        update: TransferUpdate::Failed {
            failure: shellune_core::TransferFailure::ConnectionLost,
            residue: None,
            resume: None,
        },
    });
    pump_files(cx, &view);
    assert!(cx.debug_bounds("transfers.row.0").is_some());
    assert!(cx.debug_bounds("transfers.row.500").is_none());
    click(cx, "files.close");
    go(cx, crate::app::actions::GoToTransfers);
    assert!(cx.debug_bounds("transfers.center.row.300").is_none());
    tap(cx, "end");
    tap(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).inspected_transfer(None)),
        Some(jobs[0])
    );
    assert_inside_bounds(
        bounds_of(cx, "transfers.center.row.511"),
        bounds_of(cx, "transfers.center.list"),
        "last transfer",
    );
    tap(cx, "escape");
    click(cx, "transfers.center.filter.failed");
    assert!(cx.debug_bounds("transfers.center.row.499").is_some());
    assert!(cx.debug_bounds("transfers.center.clear_finished").is_none());
    click(cx, "transfers.center.search");
    cx.simulate_input("NO-MATCH");
    cx.run_until_parked();
    assert!(cx.debug_bounds("transfers.center.no_results").is_some());
    click(cx, "transfers.center.reset");
    click(cx, "transfers.center.search");
    cx.simulate_input("Releases 0012 SFTP");
    cx.run_until_parked();
    assert!(cx.debug_bounds("transfers.center.row.0").is_none());
    click(cx, "transfers.center.details.499");
    enqueue(cx, &view, session, ["/tmp/another.tar".into()]);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).inspected_transfer(None)),
        Some(jobs[12])
    );
    assert!(cx.debug_bounds("transfers.center.paths.500").is_some());
    tap(cx, "escape");
    tap(cx, "escape");
    assert!(cx.debug_bounds("transfers.center.row.0").is_some());
    assert!(cx.debug_bounds("transfers.center.clear_finished").is_some());
}

#[gpui::test]
async fn the_first_keyboard_choice_for_a_conflict_keeps_the_existing_file(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (_, transfers) = open_transfers(cx, &view, id);
    let jobs = enqueue(
        cx,
        &view,
        id,
        (0..32).map(|n| format!("/tmp/report-{n}.txt")),
    );
    transfers.push(TransferEvent::target_exists(jobs[0], Some(987)));
    pump_files(cx, &view);
    assert_inside_bounds(
        bounds_of(cx, "transfers.overwrite.keep.31"),
        bounds_of(cx, "files.transfers"),
        "old conflict",
    );
    click(cx, "transfers.details.31");
    assert!(transfers.decisions().is_empty());
    tap(cx, "tab");
    tap(cx, "enter");
    assert_eq!(
        transfers.decisions(),
        vec![(jobs[0], shellune_core::OverwriteChoice::KeepExisting)]
    );
    assert!(transfers.cancels().is_empty());
}

#[gpui::test]
async fn file_drawer_keeps_listing_visible_and_reveals_the_exact_transfer(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    let session = live_remote(cx, &view);
    let (_, transfers) = open_transfers(cx, &view, session);
    click(cx, "files.dock.toggle");
    let header = bounds_of(cx, "bottom_drawer.header");
    for action in [
        "drawer.tab.files",
        "files.show.local",
        "files.show.remote",
        "files.layout.toggle",
        "files.dock.toggle",
        "drawer.maximize",
        "drawer.close",
    ] {
        assert_inside_bounds(bounds_of(cx, action), header, action);
    }
    assert!(bounds_of(cx, "drawer.tab.files").right() <= bounds_of(cx, "files.show.local").left());
    click(cx, "files.show.remote");
    type_into(cx, "files.filter", "note");
    let before = bounds_of(cx, "files.row.0");
    let jobs = enqueue(
        cx,
        &view,
        session,
        (0..110).map(|n| format!("/tmp/job-{n}.txt")),
    );
    transfers.push(TransferEvent::progress(jobs[0], 8, Some(16)));
    transfers.push(TransferEvent {
        transfer: jobs[1],
        update: TransferUpdate::Failed {
            failure: shellune_core::TransferFailure::ConnectionLost,
            residue: None,
            resume: None,
        },
    });
    pump_files(cx, &view);
    let row = bounds_of(cx, "files.row.0");
    assert_eq!(
        before.top(),
        row.top(),
        "the transfer cannot move a file under the pointer"
    );
    assert_inside_bounds(row, bounds_of(cx, "files.list"), "first file");
    assert!(row.bottom() <= bounds_of(cx, "files.transfers").top());
    let selected =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).inspected_transfer(None));
    click(cx, "transfers.drawer.failed");
    assert_eq!(selected(cx), Some(jobs[1]));
    assert_inside_bounds(
        bounds_of(cx, "transfers.center.row.108"),
        bounds_of(cx, "transfers.center.list"),
        "failed transfer",
    );
    click(cx, "transfers.center.filter.failed");
    type_into(cx, "transfers.center.search", "job-1.txt");
    click(cx, "drawer.tab.files");
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_filter_of_for_test(session, FileSource::Remote))
            .as_deref(),
        Some("note")
    );
    click(cx, "transfers.drawer.failed");
    assert_eq!(selected(cx), Some(jobs[1]));
    assert!(
        cx.debug_bounds("transfers.center.row.107").is_none(),
        "a matching filter remains in place"
    );
    click(cx, "drawer.tab.files");
    click(cx, "transfers.drawer.job");
    assert_eq!(
        selected(cx),
        Some(jobs[0]),
        "a stale queue search cannot hide the running task"
    );
    assert_inside_bounds(
        bounds_of(cx, "transfers.center.row.109"),
        bounds_of(cx, "transfers.center.list"),
        "running transfer",
    );
    click(cx, "drawer.tab.files");
    transfers.push(TransferEvent::target_exists(jobs[2], Some(20)));
    pump_files(cx, &view);
    click(cx, "files.filter");
    for _ in 0..10 {
        if files_stop(cx, &view) == Some((FileSource::Remote, FilesStop::Transfers)) {
            break;
        }
        tap(cx, "tab");
    }
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Transfers))
    );
    tap(cx, "enter");
    assert_eq!(
        selected(cx),
        Some(jobs[2]),
        "a conflict takes precedence over active progress"
    );
    assert!(transfers.decisions().is_empty());
    assert!(transfers.cancels().is_empty());
    assert_inside_bounds(
        bounds_of(cx, "transfers.center.overwrite.keep.107"),
        bounds_of(cx, "transfers.center.list"),
        "conflict action",
    );
}
