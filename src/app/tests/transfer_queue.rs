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
    let (files, transfers) = open_transfers(cx, &view, id);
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
        icons += usize::from(history.size.width < history.size.height * 2.0);
        let last = bounds_of(cx, "drawer.tab.files");
        let commands = bounds_of(cx, "files.toolbar");
        assert!(
            last.right() <= commands.left(),
            "{width}, dock {dock}: {last:?} runs under {commands:?}"
        );
    }
    assert!(icons > 0, "some widths leave the other pages their icons");

    // The bars round the terminal are no taller than they were before the redesign:
    // the measures are those of fd12d52b at the same sizes.
    let set = |cx: &mut VisualTestContext, zoom, density, window: (f32, f32)| {
        cx.simulate_resize(size(px(window.0), px(window.1)));
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.set_zoom_for_test(zoom, cx);
                view.set_ui_density_for_test(density, cx);
                view.workspace_mut_for_test().set_locale(Locale::English);
                if view
                    .right_dock_slots_for_test()
                    .contains(&crate::app::workbench::DockTool::Ai)
                {
                    view.toggle_ai_side_panel(cx);
                }
            })
        });
        redraw(cx);
    };
    let height =
        |cx: &mut VisualTestContext, part: &str| f32::from(bounds_of(cx, part).size.height);
    // The tabs, the bar under the terminal, the drawer's header, the drawer down to its
    // path, and everything that is not the terminal.
    for (zoom, density, window, most) in [
        (
            Zoom::Regular,
            theme::UiDensity::Comfortable,
            (1120.0, 720.0),
            [42.5, 32.5, 48.5, 95.5, 378.0],
        ),
        (
            Zoom::Regular,
            theme::UiDensity::Compact,
            (1120.0, 720.0),
            [32.5, 28.0, 36.5, 76.0, 356.5],
        ),
        (
            Zoom::Comfortable,
            theme::UiDensity::Comfortable,
            (720.0, 480.0),
            [49.0, 37.0, 55.0, 109.5, 330.5],
        ),
    ] {
        set(cx, zoom, density, window);
        let path = bounds_of(cx, "files.header").bottom() - bounds_of(cx, "bottom_drawer").top();
        let now = [
            height(cx, "topbar"),
            height(cx, "terminal.bar"),
            height(cx, "bottom_drawer.header"),
            f32::from(path),
            window.1 - height(cx, "terminal.viewport"),
        ];
        assert!(
            now.iter().zip(most).all(|(now, most)| *now <= most + 0.5),
            "{zoom:?} {density:?}: {now:?} is more than {most:?}"
        );
    }

    // The smallest window at the largest text and spacing: a list keeps rows to read, a
    // form keeps fields, and what is to be pressed is whole.
    let whole = |cx: &mut VisualTestContext, part: &str| {
        let body = bounds_of(cx, "bottom_drawer.body");
        assert_inside_bounds(bounds_of(cx, part), body, part);
    };
    transfers.push(TransferEvent::target_exists(jobs[4], Some(987)));
    pump_files(cx, &view);
    let request = match files.requests().last() {
        Some(shellune_core::BrowseRequest::List { request, .. }) => *request,
        other => panic!("the folder is read again, got {other:?}"),
    };
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    files.reply(
        request,
        "/home/deploy",
        &names.map(|name| (name, shellune_core::FileKind::File)),
    );
    pump_files(cx, &view);
    redraw(cx);
    let strip = bounds_of(cx, "files.transfers");
    for part in ["files.row.0", "files.row.1"] {
        assert_inside_bounds(bounds_of(cx, part), bounds_of(cx, "files.list"), part);
        assert!(
            bounds_of(cx, part).bottom() <= strip.top() + px(0.5),
            "{part}"
        );
    }
    whole(cx, "transfers.drawer.job");
    // What the folded head of the columns did is in the menu.
    // It says how they are sorted, and the same line again turns the order round.
    let menu = |cx: &mut VisualTestContext, mark: &str| {
        click(cx, "files.more");
        redraw(cx);
        let window = gpui::Bounds::new(point(px(0.0), px(0.0)), size(px(720.0), px(480.0)));
        assert_inside_bounds(bounds_of(cx, "files.menu"), window, "the menu");
        bounds_of(cx, mark);
    };
    let sorted = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|_, app| view.read(app).files_rows_for_test(id, FileSource::Remote))
    };
    menu(cx, "files.menu.sort.name.ascending");
    click(cx, "files.menu.sort.name");
    assert_eq!(sorted(cx), ["d.txt", "c.txt", "b.txt", "a.txt"]);
    menu(cx, "files.menu.sort.name.descending");
    let marked = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).files_menu_selected_for_test())
    };
    for _ in 0..32 {
        if marked(cx) == Some("files.menu.sort.name") {
            break;
        }
        tap(cx, "down");
        redraw(cx);
    }
    assert_inside_bounds(
        bounds_of(cx, "files.menu.sort.name"),
        bounds_of(cx, "files.menu"),
        "the marked line",
    );
    tap(cx, "enter");
    assert_eq!(sorted(cx), ["a.txt", "b.txt", "c.txt", "d.txt"]);
    // Where the head of the columns is drawn, it alone sorts them.
    cx.simulate_resize(size(px(1120.0), px(900.0)));
    redraw(cx);
    bounds_of(cx, "files.sort.name");
    click(cx, "files.more");
    redraw(cx);
    bounds_of(cx, "files.menu");
    assert!(cx.debug_bounds("files.menu.sort.name").is_none());
    tap(cx, "escape");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    redraw(cx);
    click(cx, "drawer.tab.transfers");
    redraw(cx);
    let row = Zoom::Comfortable.factor() * 32.0;
    for part in ["transfers.center.alert", "transfers.center.filter"] {
        whole(cx, part);
    }
    assert!(bounds_of(cx, "transfers.center.search").size.width >= px(120.0));
    let list = bounds_of(cx, "transfers.center.list");
    assert!(
        f32::from(list.size.height) >= row * 2.0,
        "{list:?} of {row:?}"
    );
    click(cx, "transfers.center.alert");
    redraw(cx);
    for part in ["keep", "replace"] {
        let at = (0..32)
            .map(|index| format!("transfers.center.overwrite.{part}.{index}"))
            .find_map(|part| cx.debug_bounds(Box::leak(part.into_boxed_str())))
            .unwrap_or_else(|| panic!("{part} is offered"));
        assert_inside_bounds(at, bounds_of(cx, "transfers.center.list"), part);
    }

    click(cx, "drawer.tab.forwards");
    redraw(cx);
    whole(cx, "forwards.new");
    let list = bounds_of(cx, "forwards.list");
    assert!(
        f32::from(list.size.height) >= row * 2.0,
        "{list:?} of {row:?}"
    );
    whole(cx, "forwards.start.0");
    pick(cx, "forwards.more.0", "forwards.delete");
    redraw(cx);
    for part in [
        "forwards.confirm.body",
        "forwards.confirm.no",
        "forwards.confirm.yes",
    ] {
        whole(cx, part);
    }
    click(cx, "forwards.confirm.no");
    click(cx, "forwards.new");
    redraw(cx);
    for part in [
        "forwards.form.close",
        "forwards.save",
        "forwards.save_start",
    ] {
        whole(cx, part);
    }
    let rows = bounds_of(cx, "forwards.form.rows");
    assert!(
        rows.size.height >= px(150.0),
        "the fields can be read: {rows:?}"
    );
    // The type and the row after it are whole before anything is scrolled.
    assert_inside_bounds(bounds_of(cx, "forwards.label"), rows, "the second row");
    // What is wrong is said beside the answers, not under the last row.
    click(cx, "forwards.save");
    redraw(cx);
    for part in ["forwards.error", "forwards.save"] {
        whole(cx, part);
    }
    assert_inside_bounds(
        bounds_of(cx, "forwards.listen"),
        bounds_of(cx, "forwards.form.rows"),
        "the field to put right",
    );
    click(cx, "forwards.form.close");

    let finished = "\x1b]133;A\x07$ \x1b]133;B\x07make\r\n\x1b]133;C\x07out\r\n\x1b]133;D;2\x07";
    cx.update(|_, app| {
        let pane = view
            .read(app)
            .pane_for_test(id)
            .expect("a terminal")
            .clone();
        pane.update(app, |pane, cx| {
            pane.feed_live_for_test(finished.as_bytes(), cx)
        });
    });
    click(cx, "drawer.tab.blocks");
    redraw(cx);
    for part in [
        "jump",
        "edit",
        "rerun",
        "copy_cmd",
        "copy_out",
        "copy_both",
        "save_snippet",
        "save_runbook",
    ] {
        whole(cx, &format!("drawer.blocks.detail.{part}"));
    }
    let output = bounds_of(cx, "drawer.blocks.detail.output");
    assert!(output.size.height >= px(40.0), "{output:?}");
    let list = bounds_of(cx, "drawer.blocks.list");
    assert!(
        f32::from(list.size.height) >= row * 2.0,
        "{list:?} of {row:?}"
    );
    let command = bounds_of(cx, "terminal.block.command");
    assert!(command.size.width >= px(130.0), "{command:?}");

    // The panel over the terminal gives the command the same room, and its actions one line.
    click(cx, "drawer.close");
    cx.update(|_, app| {
        let pane = view
            .read(app)
            .pane_for_test(id)
            .expect("a terminal")
            .clone();
        pane.update(app, |pane, cx| {
            pane.set_presentation(TerminalMode::Integrated, cx)
        });
    });
    redraw(cx);
    redraw(cx);
    // By its start: a notification of the transfers is over its end.
    let row = bounds_of(cx, "terminal.block.1");
    let start = point(row.left() + px(20.0), row.center().y);
    cx.simulate_click(start, Modifiers::default());
    redraw(cx);
    let command = bounds_of(cx, "terminal.block.command");
    assert!(command.size.width >= px(130.0), "{command:?}");
    let row = height(cx, "terminal.block.detail.close");
    let actions = height(cx, "terminal.block.detail.actions");
    assert!(actions < row * 2.0, "{actions} for buttons of {row}");
}
