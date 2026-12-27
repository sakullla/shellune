//! The question about a file that already exists.

//! Interactions shared by the transfer strip and queue drawer.
use super::*;
use shellune_core::{TransferEvent, TransferId};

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

    // The queue in the drawer asks the same way: opening the row decides nothing, and
    // the first choice the keyboard reaches keeps the file.
    transfers.push(TransferEvent::target_exists(jobs[1], Some(987)));
    pump_files(cx, &view);
    click(cx, "files.close");
    go(cx, crate::app::actions::GoToTransfers);
    tap(cx, "end");
    tap(cx, "up");
    tap(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).inspected_transfer(None)),
        Some(jobs[1])
    );
    assert!(
        cx.debug_bounds("transfers.center.overwrite.keep.30")
            .is_some()
    );
    assert_eq!(transfers.decisions().len(), 1);
    tap(cx, "tab");
    tap(cx, "enter");
    assert_eq!(
        transfers.decisions().last(),
        Some(&(jobs[1], shellune_core::OverwriteChoice::KeepExisting))
    );
    assert!(transfers.cancels().is_empty());
}
