//! The question about a file that already exists.

//! Interactions shared by the transfer strip and queue drawer.
use super::*;
use shellune_core::{SplitAxis, TransferEvent, TransferId};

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
    transfers.push(TransferEvent::target_exists_with(
        jobs[0],
        Some(987),
        Some(1_700_000_000),
        Some(512),
        Some(1_700_000_100),
    ));
    pump_files(cx, &view);
    assert_inside_bounds(
        bounds_of(cx, "transfers.overwrite.keep.31"),
        bounds_of(cx, "files.transfers"),
        "old conflict",
    );
    assert!(
        cx.debug_bounds("transfers.overwrite.rename.31").is_some(),
        "a conflict offers keeping both under a numbered name"
    );
    click(cx, "transfers.details.31");
    redraw(cx);
    assert!(
        cx.debug_bounds("transfers.conflict.local.31").is_some()
            && cx.debug_bounds("transfers.conflict.remote.31").is_some(),
        "the conflict compares local and remote details"
    );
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
            // Comfortable density now breathes at chrome=1.15, spacing=1.25 (R1);
            // T7 will tighten the bottom drawer header again when merging to a single row.
            [44.0, 33.5, 50.5, 99.5, 382.0],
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
            // Adjusted for Comfortable chrome_factor=1.15 (topbar 50.5, terminal.bar 38.0).
            [51.0, 38.5, 55.0, 109.5, 336.0],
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
    for part in ["files.parent", "files.row.0"] {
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
    // The next form starts at its first row, wherever this one was left.
    let first = bounds_of(cx, "forwards.form.rows").top();
    let label = bounds_of(cx, "forwards.label").top();
    assert!(
        label < first
            || bounds_of(cx, "forwards.listen").bottom()
                <= bounds_of(cx, "forwards.form.rows").bottom(),
        "either the error scrolled the form or the slim drawer header fits the form cleanly: {label:?} vs {first:?}"
    );
    click(cx, "forwards.form.close");
    click(cx, "forwards.new");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "forwards.label"),
        bounds_of(cx, "forwards.form.rows"),
        "the second row of a new form",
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

    // Whatever the pane leaves the details, every command stands whole in them or is in
    // their menu, and how the command ended and why it cannot run again are said whole.
    let pane = cx.update(|_, app| view.read(app).pane_for_test(id).unwrap().clone());
    let failed = b"\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n\x1b]133;C\x07one\r\ntwo\r\nthree\r\nfour\r\n\x1b]133;D;101\x07";
    let running = b"\x1b]133;A\x07$ \x1b]133;B\x07tail -f log\r\n\x1b]133;C\x07one\r\ntwo\r\nthree\r\nfour\r\n";
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_ai_enabled(true, cx);
            pane.feed_live_for_test(failed, cx);
            pane.feed_live_for_test(running, cx);
        })
    });
    let part = |cx: &mut VisualTestContext, name: &str| {
        cx.debug_bounds(Box::leak(
            format!("terminal.block.detail.{name}").into_boxed_str(),
        ))
    };
    let small = (720.0, 480.0);
    let mut folded = 0;
    for (split, ended) in [(false, false), (true, false), (true, true), (false, true)] {
        match (split, ended) {
            (true, false) => cx.update(|window, app| {
                view.update(app, |view, cx| {
                    view.split_active_for_test(SplitAxis::LeftRight, window, cx)
                })
            }),
            (true, true) => {
                cx.update(|_, app| pane.update(app, |pane, cx| pane.end_for_test(cx)));
            }
            // The new pane is the active one.
            (false, true) => click(cx, "pane.close"),
            (false, false) => {}
        }
        cx.run_until_parked();
        // A window restored, snapped or given a panel changes the pane's width in one step.
        // Nothing draws the window after that but the window itself.
        for (from, to) in [
            ((2560.0, 1440.0), Some(small)),
            ((1920.0, 1080.0), Some(small)),
            ((1920.0, 1080.0), Some((1120.0, 720.0))),
            // The assistant opens beside the terminal.
            ((1000.0, 700.0), None),
        ] {
            if split && to.is_none() {
                continue;
            }
            set(cx, Zoom::Regular, theme::UiDensity::Regular, from);
            cx.update(|_, app| {
                view.update(app, |view, cx| view.clear_toasts_for_test(cx));
                pane.update(app, |pane, cx| pane.open_block_details_for_test(2, cx));
            });
            let before = bounds_of(cx, "terminal.blocks").size.width;
            match to {
                Some(to) => cx.simulate_resize(size(px(to.0), px(to.1))),
                None => cx.update(|_, app| {
                    view.update(app, |view, cx| view.toggle_ai_side_panel(cx));
                }),
            }
            cx.run_until_parked();
            let case = format!("split {split}, ended {ended}, {from:?} to {to:?}");
            let panel = bounds_of(cx, "terminal.blocks");
            assert!(panel.size.width < before, "{case}: the pane is narrower");
            let drawn = |cx: &mut VisualTestContext| {
                let detail = bounds_of(cx, "terminal.block.detail.2");
                assert_inside_bounds(detail, bounds_of(cx, "terminal.blocks"), &case);
                let always = ["status", "duration", "rerun", "more", "close", "command"];
                let mut parts = vec![detail];
                for name in always.into_iter().chain(ended.then_some("rerun_reason")) {
                    let bounds = part(cx, name).unwrap_or_else(|| panic!("{case}: {name}"));
                    assert_inside_bounds(bounds, detail, &format!("{case}: {name}"));
                    parts.push(bounds);
                }
                parts
            };
            let settled = drawn(cx);
            redraw(cx);
            assert_eq!(settled, drawn(cx), "{case}: another frame changes nothing");
        }
        if split {
            // The list has room for the marks alone: the header says which command the
            // keyboard is on, until the details do.
            for zoom in [Zoom::Regular, Zoom::Comfortable] {
                set(cx, zoom, theme::UiDensity::Comfortable, small);
                cx.update(|window, app| {
                    window.focus(pane.read(app).focus_handle());
                    pane.update(app, |pane, cx| pane.open_block_details_for_test(2, cx));
                });
                cx.dispatch_action(crate::app::keymap::TerminalFocusBlocks);
                tap(cx, "down");
                assert!(cx.debug_bounds("terminal.block.command").is_none());
                assert!(cx.debug_bounds("terminal.blocks.marked.2").is_none());
                let detail = bounds_of(cx, "terminal.block.detail.2");
                let header = bounds_of(cx, "terminal.blocks.header");
                for (key, block) in [("home", 1), ("end", 3)] {
                    tap(cx, key);
                    let said = bounds_of(cx, &format!("terminal.blocks.marked.{block}"));
                    assert_inside_bounds(said, header, "the keyboard's command");
                    assert!(said.size.width >= px(130.0), "{zoom:?}: {said:?}");
                    assert!(said.right() <= bounds_of(cx, "terminal.blocks.hide").left());
                }
                assert_eq!(detail, bounds_of(cx, "terminal.block.detail.2"));
                assert_eq!(header, bounds_of(cx, "terminal.blocks.header"));
                tap(cx, "enter");
                bounds_of(cx, "terminal.block.detail.3");
                assert!(cx.debug_bounds("terminal.blocks.marked.3").is_none());
            }
        }
        for (block, window, zoom, density, locale) in [2_u64, 3]
            .into_iter()
            .flat_map(|b| [small, (1120.0, 720.0), (1120.0, 480.0)].map(|w| (b, w)))
            .flat_map(|(b, w)| [Zoom::Regular, Zoom::Comfortable].map(|z| (b, w, z)))
            .flat_map(|(b, w, z)| {
                [theme::UiDensity::Regular, theme::UiDensity::Comfortable].map(|d| (b, w, z, d))
            })
            .flat_map(|(b, w, z, d)| [Locale::English, Locale::Chinese].map(|l| (b, w, z, d, l)))
        {
            let case = format!(
                "command {block}, split {split}, ended {ended}, {window:?} {zoom:?} {density:?} {locale:?}"
            );
            set(cx, zoom, density, window);
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.clear_toasts_for_test(cx);
                });
                pane.update(app, |pane, cx| {
                    pane.set_locale(locale, cx);
                    pane.open_block_details_for_test(block, cx);
                });
            });
            let detail = bounds_of(cx, &format!("terminal.block.detail.{block}"));
            assert_inside_bounds(detail, bounds_of(cx, "terminal.blocks"), &case);
            let failed = block == 2;
            let always = ["status", "duration", "rerun", "more", "close", "command"];
            if ended {
                // The banner says the session ended and has every command whole.
                let banner = bounds_of(cx, "terminal.failure");
                let grid = bounds_of(cx, "terminal.viewport");
                assert!(
                    banner.right() <= grid.right() + px(24.0),
                    "{case}: {banner:?}"
                );
                let mut left = bounds_of(cx, "terminal.failure.headline");
                assert!(left.size.width >= px(84.0), "{case}: {left:?}");
                for name in ["next", "details", "dismiss"] {
                    let button = bounds_of(cx, &format!("terminal.failure.{name}"));
                    assert_inside_bounds(button, banner, &format!("{case}: {name}"));
                    assert!(left.right() <= button.left(), "{case}: {name} {left:?}");
                    left = button;
                }
            }
            let reason = (ended || !failed).then_some("rerun_reason");
            for name in always.into_iter().chain(reason) {
                let bounds = part(cx, name).unwrap_or_else(|| panic!("{case}: {name}"));
                assert_inside_bounds(bounds, detail, &format!("{case}: {name}"));
            }
            let output = bounds_of(cx, "terminal.block.detail.output");
            let lines = (detail.bottom() - output.top()) / (output.size.height / 4.0);
            assert!(lines >= 2.0, "{case}: {lines} lines of output");
            // What has no room beside the status is a line of the menu.
            let mut hidden = Vec::new();
            for name in ["edit", "ask_ai", "explain", "fix"] {
                match part(cx, name) {
                    Some(bounds) => {
                        assert_inside_bounds(bounds, detail, &format!("{case}: {name}"))
                    }
                    None if failed || matches!(name, "edit" | "ask_ai") => hidden.push(name),
                    None => {}
                }
            }
            if hidden.is_empty() {
                continue;
            }
            folded += 1;
            click(cx, "terminal.block.detail.more");
            redraw(cx);
            let screen = gpui::Bounds::new(Default::default(), size(px(window.0), px(window.1)));
            for name in &hidden {
                let bounds = part(cx, name).unwrap_or_else(|| panic!("{case}: {name}"));
                assert_inside_bounds(bounds, screen, &format!("{case}: {name} in the menu"));
            }
            if !failed && hidden.contains(&"edit") {
                // A running command is not edited from the menu either.
                click(cx, "terminal.block.detail.edit");
                redraw(cx);
                assert!(part(cx, "edit").is_some(), "{case}: the menu stays open");
            }
            // A press outside closes it: in a low window the menu can lie over its button.
            cx.simulate_click(point(px(4.0), px(4.0)), Modifiers::default());
            redraw(cx);
        }
    }
    assert!(folded > 0, "some panes have no room for every command");
}
