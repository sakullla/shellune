//! Batch tasks: nothing runs unconfirmed, and an interrupted run says so.

use super::*;

/// Selects the first hosts the filters keep and opens the batch preview, as the list's
/// button does.
fn preview_batch(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, count: usize) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.capture_batch_select(count, cx);
            view.capture_batch_preview(cx);
        });
    });
    cx.run_until_parked();
}

/// Types one command per step into the preview, adding the steps a person would add.
fn write_commands(cx: &mut VisualTestContext, commands: &[&str]) {
    for (index, command) in commands.iter().enumerate() {
        if index > 0 {
            click(cx, "batch.step.add");
        }
        let selector = match index {
            0 => "batch.step.field.0",
            1 => "batch.step.field.1",
            _ => "batch.step.field.2",
        };
        type_into(cx, selector, command);
    }
}

/// Reads the runner's report until the page reaches the state the caller names.
fn settle_batch(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    mut done: impl FnMut(&ShelluneView) -> bool,
) -> bool {
    let mut settled = false;
    cx.update(|_window, app| {
        settled = view.update(app, |view, cx| view.capture_batch_wait(cx, &mut done));
    });
    settled
}

/// Three saved hosts, in one group, for the batch tests.
fn batch_hosts() -> Vec<HostConfig> {
    vec![
        stored_host("build-01", "192.0.2.11", 22, "deploy", Some("Prod")),
        stored_host("api-02", "192.0.2.24", 22, "deploy", Some("Prod")),
        stored_host("edge-03", "198.51.100.7", 22, "ops", Some("Prod")),
    ]
}

/// The hosts and the output of a run share a wide page and stand under each other in a
/// narrow one, below a state that never scrolls away. `page` is `batch.run` or
/// `batch.history`, with one host's output on screen.
fn assert_run_layout(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    page: &str,
    overview: &str,
) {
    let handle = cx.update(|_, app| view.read(app).batch_page_scroll_for_test());
    let at = |cx: &mut VisualTestContext, part: &str| bounds_of(cx, &format!("{page}{part}"));
    for zoom in crate::app::theme::Zoom::ALL {
        cx.update(|_, app| {
            view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx));
        });
        // 4K/HiDPI zoom tiers (125%–150%) are designed for wide displays; scale the
        // side-by-side viewport proportionally so 1120×720 stays paired with 90%–115%.
        let side_by_side = if zoom.percent() > 115 {
            size(px(1920.0), px(1080.0))
        } else {
            size(px(1120.0), px(720.0))
        };
        cx.simulate_resize(side_by_side);
        redraw(cx);
        let (hosts, card) = (at(cx, ".hosts"), at(cx, ".output.card"));
        let (output, foot) = (at(cx, ".output"), at(cx, ".footer"));
        assert!(hosts.right() <= card.left(), "{page} {zoom:?}: beside");
        assert!(
            foot.top() - card.bottom() < px(32.0) && card.bottom() <= foot.top(),
            "{page} {zoom:?}: the card reaches the foot"
        );
        assert!(
            output.size.height > px(110.0),
            "{page} {zoom:?}: {output:?}"
        );
        assert_eq!(
            handle.max_offset().height,
            px(0.0),
            "{page} {zoom:?}: the panes scroll, not the page"
        );
        let expand = format!("{page}.output.expand");
        click(cx, &expand);
        redraw(cx);
        assert!(at(cx, ".output").size.width > output.size.width * 1.4);
        click(cx, &expand);
        redraw(cx);
        assert_eq!(at(cx, ".output"), output, "the hosts come back beside it");

        if zoom.percent() <= 115 {
            // Too low for the panes, the page scrolls and the card still holds all its parts.
            cx.simulate_resize(size(px(1120.0), px(480.0)));
            redraw(cx);
            let (card, times) = (at(cx, ".output.card"), at(cx, ".timeline"));
            assert!(times.bottom() <= card.bottom(), "{page} {zoom:?}: low");

            cx.simulate_resize(size(px(720.0), px(480.0)));
            redraw(cx);
            let (hosts, card) = (at(cx, ".hosts"), at(cx, ".output.card"));
            assert!(hosts.bottom() <= card.top(), "{page} {zoom:?}: stacked");
            let state = bounds_of(cx, overview);
            handle.set_offset(gpui::point(px(0.0), -handle.max_offset().height));
            redraw(cx);
            assert_eq!(bounds_of(cx, overview), state, "the state stays in view");
            let (body, times) = (at(cx, ".body"), at(cx, ".timeline"));
            assert!(state.bottom() <= body.top(), "{page} {zoom:?}");
            assert!(
                times.bottom() <= body.bottom() && times.bottom() > body.top(),
                "{page} {zoom:?}: the last of it can be reached"
            );
            handle.set_offset(gpui::point(px(0.0), px(0.0)));
        }
    }
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(crate::app::theme::Zoom::Regular, cx);
        });
    });
    cx.simulate_resize(design_window());
    redraw(cx);
}

/// At every density, size of text and language, a run keeps its foot in the window and room
/// to read above it, and each card holds what is in it. `page` is as for
/// [`assert_run_layout`]; `answers` says that the chosen host asks about a changed key.
fn assert_run_fits(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    page: &str,
    actions: &[&str],
    answers: bool,
) {
    use crate::app::theme::{UiDensity, Zoom};
    let handle = cx.update(|_, app| view.read(app).batch_page_scroll_for_test());
    let at = |cx: &mut VisualTestContext, part: &str| bounds_of(cx, &format!("{page}{part}"));
    let looks = UiDensity::ALL.into_iter().flat_map(|density| {
        Zoom::ALL.into_iter().flat_map(move |zoom| {
            [Locale::Chinese, Locale::English].map(|locale| (density, zoom, locale))
        })
    });
    for (density, zoom, locale) in looks {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                view.set_ui_density_for_test(density, cx);
                view.set_zoom_for_test(zoom, cx);
            });
        });
        let sizes: &[(f32, f32)] = if zoom.percent() > 115 {
            &[(1600.0, 960.0), (1920.0, 1080.0)]
        } else {
            &[
                (720.0, 480.0),
                (720.0, 600.0),
                (720.0, 760.0),
                (1000.0, 600.0),
                (1120.0, 480.0),
                (1120.0, 720.0),
            ]
        };
        for &(width, height) in sizes {
            let case = format!("{page} {density:?} {zoom:?} {locale:?} {width}x{height}");
            cx.simulate_resize(size(px(width), px(height)));
            handle.set_offset(gpui::point(px(0.0), px(0.0)));
            redraw(cx);
            let (body, foot) = (at(cx, ".body"), at(cx, ".footer"));
            // Positions are rounded to half a pixel.
            assert!(foot.bottom() <= px(height + 1.0), "{case}: {foot:?}");
            assert!(
                body.bottom() <= foot.top() + px(1.0),
                "{case}: {body:?} {foot:?}"
            );
            assert!(body.size.height >= px(210.0), "{case}: {body:?}");
            // Failures are said where the page does not scroll, whatever the run does next.
            let failed = cx.update(|_, app| {
                let run = view.read(app).batch_panel().run();
                run.map_or(0, crate::app::batch::BatchRunPage::failed_hosts)
            });
            if page == "batch.run" && failed > 0 {
                let pinned = bounds_of(cx, "batch.run.status");
                let said = cx
                    .debug_bounds("batch.run.failed_count")
                    .or_else(|| cx.debug_bounds("batch.run.failed"))
                    .unwrap_or_else(|| panic!("{case}: the failures are said"));
                assert_inside_bounds(said, pinned, &format!("{case} failures"));
                assert!(pinned.right() <= px(width), "{case}: {pinned:?}");
                assert!(
                    pinned.bottom() <= body.top() + px(1.0),
                    "{case}: {pinned:?}"
                );
                if height <= 480.0 {
                    let count = bounds_of(cx, "batch.run.failed_count");
                    let progress = bounds_of(cx, "batch.run.progress");
                    assert!(count.right() <= progress.left(), "{case}: {count:?}");
                    assert!(progress.right() <= pinned.right(), "{case}: {progress:?}");
                }
            }
            for action in actions {
                assert_inside_bounds(at(cx, action), foot, &format!("{case} {action}"));
            }
            handle.set_offset(gpui::point(px(0.0), -handle.max_offset().height));
            redraw(cx);
            let (card, times) = (at(cx, ".output.card"), at(cx, ".timeline"));
            assert!(times.bottom() < card.bottom(), "{case}: {times:?} {card:?}");
            if width > 900.0 || !answers {
                assert!(
                    times.bottom() <= body.bottom(),
                    "{case}: {times:?} {body:?}"
                );
            }
            if answers {
                let asked = at(cx, ".key.changed");
                assert!(asked.bottom() <= card.top(), "{case}: {asked:?} {card:?}");
                for answer in ["batch.key.copy", "batch.key.reject", "batch.key.accept"] {
                    assert_inside_bounds(bounds_of(cx, answer), asked, &format!("{case} {answer}"));
                }
            }
        }
    }
    handle.set_offset(gpui::point(px(0.0), px(0.0)));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::English);
            view.set_ui_density_for_test(UiDensity::Auto, cx);
            view.set_zoom_for_test(Zoom::Regular, cx);
        });
    });
    cx.simulate_resize(design_window());
    redraw(cx);
}

/// The fixture hosts a test raises as the batch's targets, all with the same script.
fn fixture_plan(
    labels: &[&str],
    script: crate::app::view::batch::fixture::HostScript,
) -> crate::app::view::batch::fixture::Plan {
    crate::app::view::batch::fixture::Plan::new().every(labels, script)
}

/// A saved task the test wrote itself: the library reads it, nothing was run.
fn saved_task(commands: &[&str], hosts: &[&str]) -> shellune_core::BatchTask {
    let book = HostBook::from_hosts(batch_hosts()).expect("distinct hosts");
    let defaults = shellune_core::ConnectionDefaults::default();
    let mut targets = Vec::new();
    for name in hosts {
        let host = book
            .hosts()
            .iter()
            .find(|host| host.name() == *name)
            .expect("a host the fixture saved");
        targets.push(
            shellune_core::BatchTarget::snapshot(host, defaults).expect("a snapshot of the host"),
        );
    }
    shellune_core::BatchTask::new(
        shellune_core::BatchTask::steps_from_commands(
            commands.iter().map(|line| (*line).to_owned()),
        )
        .expect("valid steps"),
        targets,
        2,
    )
    .expect("a valid task")
}

#[gpui::test]
async fn a_preview_without_confirmation_opens_no_connection(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-preview");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 3);
    write_commands(cx, &["uptime"]);

    // The way to run them is whole at every size of text and spacing.
    use crate::app::theme::{UiDensity, Zoom};
    for density in [
        UiDensity::Compact,
        UiDensity::Regular,
        UiDensity::Comfortable,
    ] {
        for (zoom, locale) in Zoom::ALL
            .into_iter()
            .flat_map(|zoom| [(zoom, Locale::Chinese), (zoom, Locale::English)])
        {
            cx.simulate_resize(size(px(720.0), px(480.0)));
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_ui_density_for_test(density, cx);
                    view.set_zoom_for_test(zoom, cx);
                });
            });
            redraw(cx);
            assert_inside_bounds(
                bounds_of(cx, "batch.preview.confirm"),
                bounds_of(cx, "batch.dialog.footer"),
                &format!("{density:?} {zoom:?} {locale:?}"),
            );
        }
    }
    cx.simulate_resize(design_window());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(UiDensity::Auto, cx);
            view.set_zoom_for_test(Zoom::Regular, cx);
        });
    });
    redraw(cx);

    // The commands are written, the hosts are listed, and nothing has been reached.
    cx.update(|_window, app| {
        let view = view.read(app);
        assert!(view.batch_panel().is_previewing());
        assert_eq!(
            view.workspace().sessions().items().len(),
            0,
            "a preview is not a connection"
        );
    });

    // A confirmation is the only thing that can start a run.
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let (factory, _gate) = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.capture_batch_start(
                fixture_plan(
                    &["build-01", "api-02", "edge-03"],
                    HostScript::new(vec![StepScript::ok("up 12 days\n")]),
                ),
                cx,
            )
        })
    });
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel()
            .run()
            .is_some_and(crate::app::batch::BatchRunPage::is_finished)
    }));
    assert_eq!(
        factory.opens(),
        3,
        "one transport per host, and only after the confirmation"
    );

    // Only what a host is in is offered as a filter, and a count waits for one.
    let drawn = |cx: &mut VisualTestContext, selector: &'static str| {
        redraw(cx);
        cx.debug_bounds(selector).is_some()
    };
    assert!(drawn(cx, "batch.run.filter.done"));
    for state in ["failed", "trust", "waiting", "running"] {
        let selector: &'static str = format!("batch.run.filter.{state}").leak();
        assert!(!drawn(cx, selector), "{state}");
    }
    assert!(!drawn(cx, "header.count"), "nothing narrows");
    click(cx, "batch.run.filter.done");
    assert!(drawn(cx, "header.count"));

    // A run without a failure keeps its diagnostics in the menu, from the keyboard too.
    assert!(!drawn(cx, "batch.run.diagnostics"));
    click(cx, "batch.more");
    assert!(drawn(cx, "batch.more.diagnostics"));
    press_key(cx, "enter");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|text| text.contains("build-01")));
    assert!(!drawn(cx, "batch.more.diagnostics"));

    // A host that comes back from its reboot with another key: both keys and the three
    // answers stand in their own box above the output, however the words wrap.
    click(cx, "batch.run.close.action");
    let boot = "7f3a1c52-0d4e-4b7a-9a63-2f1f6c0e8d11\n";
    let mut script = HostScript::new(vec![StepScript::ok(boot), StepScript::ok("")]);
    script.changed_key = true;
    let _run = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.capture_batch_select(1, cx);
            view.capture_batch_preview(cx);
            view.capture_batch_maintenance(&[shellune_core::MaintenanceStep::Reboot], cx);
            view.capture_batch_start(fixture_plan(&["build-01", "api-02", "edge-03"], script), cx)
        })
    });
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel().run().is_some_and(|page| {
            page.selected()
                .is_some_and(|host| page.question(host).is_some())
        })
    }));
    assert_run_fits(cx, &view, "batch.run", &[".controls"], true);
}

#[gpui::test]
async fn pausing_holds_new_steps_and_cancelling_waits_for_the_command_to_end(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-cancel");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 3);
    write_commands(cx, &["sleep 1"]);

    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let holding = HostScript::new(vec![StepScript::holding("started\n")]);
    let (_factory, gate) = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let failing = HostScript::new(vec![StepScript::failing(3, "no such unit\n")]);
            let plan = fixture_plan(&["build-01", "api-02"], holding).host("edge-03", failing);
            view.capture_batch_start(plan, cx)
        })
    });
    // One host failed. Both others are inside the command, which the fixture holds.
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.running_hosts() == 2 && page.failed_hosts() == 1)
    }));

    click(cx, "batch.run.filter.running");
    let filter = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).batch_panel().run_host_filter())
    };
    assert_eq!(
        filter(cx),
        Some(crate::app::batch::BatchHostFilter::Running)
    );

    click(cx, "batch.run.pause");
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.state() == shellune_core::RunState::Paused)
    }));
    assert!(
        cx.debug_bounds("batch.run.explanation").is_some(),
        "a pause says what it does not stop"
    );
    assert_run_layout(cx, &view, "batch.run", "batch.run.status");
    let buttons = [".resume", ".cancel", ".background"];
    assert_run_fits(cx, &view, "batch.run", &buttons, false);

    // The chosen host leaves what a wide output was narrowed to. The hosts come back with
    // the way to clear it, for no output is left that could be made narrow again.
    cx.simulate_resize(size(px(720.0), px(1000.0)));
    redraw(cx);
    click(cx, "batch.run.output.expand");
    type_into(cx, "batch.run.search", "edge-03");
    cx.simulate_resize(design_window());
    redraw(cx);
    assert!(cx.debug_bounds("batch.run.output.card").is_none());
    bounds_of(cx, "batch.run.search");
    click(cx, "batch.run.clear_filters");
    redraw(cx);
    assert!(cx.debug_bounds("batch.run.hosts").is_none(), "wide again");
    click(cx, "batch.run.output.expand");
    click(cx, "batch.run.filter.running");

    click(cx, "batch.run.cancel");
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.state() == shellune_core::RunState::Cancelling)
    }));
    cx.update(|_window, app| {
        let panel = view.read(app).batch_panel();
        let page = panel.run().expect("a run page");
        assert!(
            !page.is_finished(),
            "a cancel request is not the end of the run"
        );
        assert!(
            page.run()
                .hosts()
                .iter()
                .all(|host| host.state() != shellune_core::HostState::Cancelled),
            "no host is called cancelled while its command is still running"
        );
    });

    let buttons = [".pause", ".cancel", ".background"];
    assert_run_fits(cx, &view, "batch.run", &buttons, false);

    // The command ends only when the fixture lets it, and only then is the run cancelled.
    gate.release();
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel()
            .run()
            .is_some_and(crate::app::batch::BatchRunPage::is_finished)
    }));
    cx.update(|_window, app| {
        let page = view.read(app).batch_panel().run().expect("a run page");
        assert_eq!(page.state(), shellune_core::RunState::Cancelled);
        assert!(page.run().hosts().iter().all(|host| {
            matches!(
                host.state(),
                shellune_core::HostState::Cancelled
                    | shellune_core::HostState::Skipped
                    | shellune_core::HostState::Failed
            )
        }));
    });
    cx.run_until_parked();
    assert_eq!(filter(cx), None, "nothing runs, so all hosts are shown");
    // A cancelled run still says how many hosts failed.
    let buttons = [".diagnostics", ".close.action"];
    assert_run_fits(cx, &view, "batch.run", &buttons, false);
}

#[gpui::test]
async fn a_restart_marks_the_run_interrupted_and_the_history_shows_what_it_finished(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-interrupted");
    seed(&dir.store(), batch_hosts());
    // A run the last session left behind: started, one host done, nothing else.
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let task = saved_task(&["uptime", "df -h /"], &["build-01", "api-02"]);
    let confirmed = task
        .clone()
        .confirm(1_700_000_000)
        .expect("a confirmable task");
    let mut run = shellune_core::BatchRun::planned(
        &confirmed,
        shellune_core::BatchRunId::new(),
        1_700_000_000,
    );
    let first = run.hosts()[0].target().host_id();
    for kind in [
        shellune_core::BatchEventKind::RunStarted {
            hosts: 2,
            steps: 2,
            concurrency: 2,
        },
        shellune_core::BatchEventKind::HostState {
            host: first,
            state: shellune_core::HostState::Running,
        },
        shellune_core::BatchEventKind::StepStarted {
            host: first,
            step: 0,
        },
        shellune_core::BatchEventKind::StepFinished {
            host: first,
            step: 0,
            state: shellune_core::StepState::Succeeded,
            exit: Some(0),
            detail: None,
        },
        shellune_core::BatchEventKind::HostFinished {
            host: first,
            state: shellune_core::HostState::Failed,
            detail: Some("the connection was closed".to_owned()),
        },
    ] {
        run.apply(&shellune_core::BatchEvent::new(0, 1_700_000_000, kind))
            .expect("the run accepts its own history");
    }
    store.save_run(&run).expect("the summary is written");
    let run_id = run.id();
    // And one that ended well.
    let mut whole = shellune_core::BatchRun::planned(
        &confirmed,
        shellune_core::BatchRunId::new(),
        1_600_000_000,
    );
    let hosts: Vec<_> = whole.hosts().iter().map(|h| h.target().host_id()).collect();
    let mut events = vec![shellune_core::BatchEventKind::RunStarted {
        hosts: 2,
        steps: 2,
        concurrency: 2,
    }];
    for host in hosts {
        for step in 0..2 {
            events.push(shellune_core::BatchEventKind::StepStarted { host, step });
            events.push(shellune_core::BatchEventKind::StepFinished {
                host,
                step,
                state: shellune_core::StepState::Succeeded,
                exit: Some(0),
                detail: None,
            });
        }
        events.push(shellune_core::BatchEventKind::HostFinished {
            host,
            state: shellune_core::HostState::Succeeded,
            detail: None,
        });
    }
    events.push(shellune_core::BatchEventKind::RunState {
        state: shellune_core::RunState::Completed,
    });
    for kind in events {
        whole
            .apply(&shellune_core::BatchEvent::new(0, 1_600_000_000, kind))
            .expect("the run accepts its own history");
    }
    store.save_run(&whole).expect("the summary is written");

    // Starting the application is what marks it: the view reads the store once.
    let (view, cx) = hosts_view(cx, dir.store());
    let title = title_in_page(cx);
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.capture_batch_history(cx));
    });
    cx.run_until_parked();
    let (state, _) = cx.update(|_window, app| {
        let panel = view.read(app).batch_panel();
        let entry = panel
            .history()
            .entry(run_id)
            .expect("the run is in the history");
        (
            entry.summary().map(shellune_core::BatchRun::state),
            panel.has_active_run(),
        )
    });
    assert_eq!(
        state,
        Some(shellune_core::RunState::Interrupted),
        "a run cut off by a restart says so"
    );
    assert!(
        !cx.update(|_window, app| view.read(app).batch_panel().has_active_run()),
        "a restart replays nothing and drives nothing"
    );
    assert!(
        cx.debug_bounds("batch.history.row.0").is_some(),
        "the interrupted run is listed"
    );

    // Retrying it is a new definition that goes through the editor: the confirmation is
    // where it can still be stopped, and no connection is made by the retry itself.
    let (interrupted, completed) = cx.update(|_, app| {
        let entries = view.read(app).batch_panel().history_filtered("");
        let at = |id| entries.iter().position(|entry| entry.id() == id);
        (at(run_id).expect("listed"), at(whole.id()).expect("listed"))
    });
    assert_eq!(
        title_in_page(cx),
        title,
        "the title stands where the hosts' does"
    );
    bounds_of(cx, &format!("batch.history.state.{interrupted}"));
    let quiet: &'static str = format!("batch.history.state.{completed}").leak();
    assert!(cx.debug_bounds(quiet).is_none(), "a good end needs no mark");
    assert!(cx.debug_bounds("batch.history.filter.failed").is_none());
    assert!(cx.debug_bounds("header.count").is_none());
    for zoom in crate::app::theme::Zoom::ALL {
        for locale in [Locale::English, Locale::Chinese] {
            cx.simulate_resize(size(px(720.0), px(480.0)));
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                });
            });
            redraw(cx);
            assert_choices_in_track(
                cx,
                "batch.history.filter",
                "batch.history.filter",
                &["any", "completed", "interrupted"],
                "batch.history.row.0",
                &format!("{zoom:?} {locale:?}"),
            );
        }
    }
    cx.simulate_resize(design_window());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(Locale::English);
            view.set_zoom_for_test(crate::app::theme::Zoom::Regular, cx);
        });
    });
    redraw(cx);
    click(cx, "batch.history.filter.interrupted");
    assert!(cx.debug_bounds("header.count").is_some());
    click(cx, "batch.history.row.0");
    cx.run_until_parked();
    bounds_of(cx, "batch.history.diagnostics");
    bounds_of(cx, "batch.history.problem_step.1");
    assert_run_layout(cx, &view, "batch.history", "batch.history.overview");
    let buttons = [".diagnostics", ".dismiss"];
    assert_run_fits(cx, &view, "batch.history", &buttons, false);
    assert!(cx.debug_bounds("batch.more").is_none());
    click(cx, "batch.history.retry");
    cx.run_until_parked();
    let (previewing, note, driving) = cx.update(|_window, app| {
        let panel = view.read(app).batch_panel();
        (
            panel.is_previewing(),
            panel.note().map(str::to_owned),
            panel.has_active_run(),
        )
    });
    assert!(previewing, "a retry is edited and confirmed like any task");
    assert!(
        note.is_some(),
        "the editor says the definition is a retry of an earlier run"
    );
    assert!(
        !driving,
        "a retry after a restart starts no runner: only a confirmation does"
    );
    assert!(
        cx.debug_bounds("batch.retry.confirm_note").is_some(),
        "the confirmation says a retry runs only what is owed"
    );

    // R5 regression: a host inheriting group default username and jump host passes
    // `unavailable_in` consistency check before starting a batch run, and changes to
    // the group default are still caught.
    let bastion = stored_host("bastion-jump", "192.0.2.1", 22, "jump", None);
    let prod = shellune_core::GroupPath::parse("Prod").expect("Prod path");
    let prod_db = shellune_core::GroupPath::parse("Prod/DB").expect("Prod/DB path");
    let inherited = HostConfig::new_in_group(
        "db-inherited",
        "192.0.2.50",
        22,
        None::<String>,
        prod_db.clone(),
    )
    .expect("host with inherited user");
    let bastion_id = bastion.id();
    let inherited_id = inherited.id();
    let mut group_book = shellune_core::GroupBook::new();
    group_book.insert(&prod).expect("insert Prod");
    group_book.insert(&prod_db).expect("insert Prod/DB");
    let mut prod_defaults = shellune_core::GroupDefaults::new();
    prod_defaults.set_user(Some("ops")).expect("valid user");
    group_book
        .set_defaults(&prod, Some(prod_defaults))
        .expect("set Prod defaults");
    let mut db_defaults = shellune_core::GroupDefaults::new();
    db_defaults.set_jumps(Some(vec![bastion_id]));
    group_book
        .set_defaults(&prod_db, Some(db_defaults))
        .expect("set Prod/DB defaults");
    seed(&dir.store(), vec![bastion, inherited]);
    shellune_storage::GroupStore::at(dir.path())
        .save(&group_book)
        .expect("save group defaults");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
            view.capture_batch_select(2, cx);
            view.capture_batch_preview(cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        let current = view.read(app);
        let inherited_target = current
            .batch_panel()
            .targets()
            .iter()
            .find(|t| t.host_id() == inherited_id)
            .expect("inherited host included in batch targets");
        assert_eq!(inherited_target.user(), "ops");
        assert_eq!(inherited_target.jumps(), &[bastion_id]);
        assert_eq!(
            current.batch_unavailable_target_for_test(),
            None,
            "hosts inheriting group user & jumps must pass batch unavailable_in check"
        );
    });
    // Mutating the group default user invalidates the previously prepared snapshot.
    let mut changed_defaults = shellune_core::GroupDefaults::new();
    changed_defaults
        .set_user(Some("deploy"))
        .expect("valid user");
    group_book
        .set_defaults(&prod, Some(changed_defaults))
        .expect("update Prod defaults");
    shellune_storage::GroupStore::at(dir.path())
        .save(&group_book)
        .expect("save updated group defaults");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        assert!(
            view.read(app).batch_unavailable_target_for_test().is_some(),
            "changing inherited group user must still be detected by unavailable_in"
        );
    });
}
