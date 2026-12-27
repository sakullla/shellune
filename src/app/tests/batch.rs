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
}

#[gpui::test]
async fn pausing_holds_new_steps_and_cancelling_waits_for_the_command_to_end(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-cancel");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 2);
    write_commands(cx, &["sleep 1"]);

    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let holding = HostScript::new(vec![StepScript::holding("started\n")]);
    let (_factory, gate) = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.capture_batch_start(fixture_plan(&["build-01", "api-02"], holding), cx)
        })
    });
    // Both hosts are inside the command, which the fixture holds.
    assert!(settle_batch(cx, &view, |view| {
        view.batch_panel().run().is_some_and(|page| {
            page.run()
                .hosts()
                .iter()
                .all(|host| host.state() == shellune_core::HostState::Running)
        })
    }));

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
                shellune_core::HostState::Cancelled | shellune_core::HostState::Skipped
            )
        }));
    });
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

    // Starting the application is what marks it: the view reads the store once.
    let (view, cx) = hosts_view(cx, dir.store());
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
    click(cx, "batch.history.open.0");
    cx.run_until_parked();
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
}
