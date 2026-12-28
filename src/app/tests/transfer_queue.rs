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

    // The row menu of a waiting transfer: [cancel, copy source, copy target]. While it is
    // open the transfer comes upon an existing file, and other commands take those places.
    // The mark goes to none of them, wherever it was, and a press on the old command let
    // go over a new one is no click.
    let decided = transfers.decisions().len();
    for (case, downs, job) in [
        ("the second line was marked", 1, jobs[2]),
        ("the third line was marked", 2, jobs[3]),
    ] {
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.open_transfer_menu_for_test(job, window, cx);
            });
        });
        cx.run_until_parked();
        for _ in 0..downs {
            tap(cx, "down");
        }
        let marked = ["cancel", "source.copy", "destination.copy"][downs];
        let place = cx
            .debug_bounds(match downs {
                1 => "transfers.menu.source.copy",
                _ => "transfers.menu.destination.copy",
            })
            .unwrap_or_else(|| panic!("{case}: {marked} is offered"))
            .center();
        cx.simulate_mouse_down(place, MouseButton::Left, Modifiers::default());
        transfers.push(TransferEvent::target_exists(job, Some(987)));
        pump_files(cx, &view);
        cx.simulate_mouse_up(place, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        tap(cx, "enter");
        assert_eq!(transfers.decisions().len(), decided, "{case}");
        assert!(transfers.cancels().is_empty(), "{case}");
        if cx.update(|_, app| view.read(app).picker_open_for_test()) {
            tap(cx, "escape");
        }
    }

    // In a narrow window the drawer's other pages keep an icon, and their number when
    // something runs. The Files page's commands leave room for all of them.
    let mut forwards = Vec::new();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let host = view.book().hosts()[0].id();
            for port in 19000..19012 {
                let listen = Endpoint::loopback(port).expect("listen");
                let rule = ForwardRule::dynamic(host, listen);
                forwards.push(view.install_listening_forward_for_test(id, rule, "127.0.0.1", port));
            }
            view.toggle_files_dock_placement(cx);
        })
    });
    redraw(cx);
    // Chinese, because the test font draws Latin wider than the widths reserved for it.
    cx.update(|_, app| {
        view.update(app, |view, _| {
            view.workspace_mut_for_test().set_locale(Locale::Chinese)
        })
    });
    let mut icons = 0;
    // Then beside a dock, which leaves the drawer less than the window has.
    let widths = (400..=1000).step_by(8).map(|width| (width, false));
    for (width, dock) in widths.chain((720..=1400).step_by(20).map(|width| (width, true))) {
        if dock && width == 720 {
            cx.update(|_, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
        }
        cx.simulate_resize(size(px(width as f32), px(720.0)));
        redraw(cx);
        if dock && cx.debug_bounds("right_dock.narrow").is_some() {
            continue;
        }
        let history = bounds_of(cx, "drawer.tab.history");
        icons += usize::from(history.size.width <= history.size.height);
        let last = bounds_of(cx, "drawer.tab.files");
        let commands = bounds_of(cx, "files.toolbar");
        assert!(
            last.right() <= commands.left(),
            "{width}, dock {dock}: {last:?} runs under {commands:?}"
        );
    }
    assert!(icons > 0, "some widths leave the other pages their icons");
}
