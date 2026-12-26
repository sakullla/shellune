//! End-to-end selection, scope, layout and preview checks with no remote transports.
use super::*;

#[gpui::test]
async fn batch_target_filter_preserves_explicit_choices_and_does_not_implicitly_run(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-target-browser");
    let hosts = (0..320)
        .map(|i| {
            HostConfig::new(
                format!("node-{i:03}"),
                format!("192.0.{}.{}", i / 250, i % 250 + 1),
                22,
                "deploy",
            )
            .expect("host")
        })
        .collect();
    seed(&dir.store(), hosts);
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(734.)));
    preview_batch(cx, &view, 320);
    let targets = bounds_of(cx, "batch.targets");
    let editor = bounds_of(cx, "batch.editor");
    assert!(targets.right() <= editor.left());
    type_into(cx, "batch.targets.search", "node-319");
    assert!(cx.debug_bounds("batch.targets.row.0").is_some());
    assert!(cx.debug_bounds("batch.targets.hidden_selected").is_some());
    assert_eq!(
        bounds_of(cx, "batch.targets.rows").size.height,
        bounds_of(cx, "batch.targets.row.0").size.height
    );
    click(cx, "batch.targets.row.0");
    clear_field(cx, "batch.targets.search", 8);
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 319);
        assert!(panel.targets().iter().all(|t| t.label() != "node-319"));
    });
    click(cx, "batch.targets.clear");
    write_commands(cx, &["uptime"]);
    click(cx, "batch.preview.confirm");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 0);
        assert!(panel.candidate(app).is_err());
        assert!(!panel.has_active_run());
    });
    type_into(cx, "batch.targets.search", "192.0.1.70:");
    click(cx, "batch.targets.match");
    clear_field(cx, "batch.targets.search", 11);
    type_into(cx, "batch.targets.search", "node-008");
    click(cx, "batch.targets.match");
    clear_field(cx, "batch.targets.search", 8);
    click(cx, "batch.targets.only");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.visible_targets("").len(), 2);
        let candidate = panel.candidate(app).expect("two selected hosts");
        let labels: Vec<_> = candidate.targets().iter().map(|t| t.label()).collect();
        assert_eq!(labels, ["node-319", "node-008"]);
    });
}

#[gpui::test]
async fn batch_maintenance_templates_preserve_custom_steps_and_require_review(
    cx: &mut TestAppContext,
) {
    use shellune_core::{FailurePolicy, MaintenanceStep as Op};
    let dir = TempDir::new("batch-maintenance");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(734.)));
    preview_batch(cx, &view, 2);
    write_commands(cx, &["uptime"]);
    click(cx, "batch.templates.toggle");
    click(cx, "batch.template.check");
    click(cx, "batch.template.update");
    click(cx, "batch.reboot.auto");
    click(cx, "batch.reboot.always");
    let task = cx.update(|_, app| view.read(app).batch_panel().candidate(app).unwrap());
    assert_eq!(task.steps()[0].command(), "uptime");
    assert_eq!(
        task.steps()
            .iter()
            .filter_map(shellune_core::BatchStep::operation)
            .collect::<Vec<_>>(),
        [Op::Inspect, Op::Upgrade, Op::Reboot, Op::Verify]
    );
    assert_eq!(task.concurrency(), 1);
    assert_eq!(task.on_failure(), FailurePolicy::StopAfterFailure);
    click(cx, "batch.preview.confirm");
    assert!(cx.debug_bounds("batch.review.start").is_some());
    click(cx, "batch.review.commands");
    click(cx, "batch.review.commands");
    cx.update(|_, app| assert!(!view.read(app).batch_panel().has_active_run()));
    click(cx, "batch.review.back");
    click(cx, "batch.preview.save");
    let book = shellune_storage::BatchStore::at(dir.store().root())
        .load_tasks_upgrading()
        .unwrap();
    assert_eq!(book.tasks(), &[task]);
}

#[gpui::test]
async fn batch_reboot_waits_for_explicit_changed_key_review(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let dir = TempDir::new("batch-reboot-key");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(734.)));
    preview_batch(cx, &view, 1);
    click(cx, "batch.templates.toggle");
    click(cx, "batch.template.reboot");
    let script = HostScript {
        changed_key: true,
        steps: vec![
            StepScript::ok("743d1f03-02ce-44cc-9545-b321e7d1d6b0"),
            StepScript::ok(""),
            StepScript::ok("c10eec0e-5e0d-4d61-94d2-e3055afdc47a"),
        ],
    };
    let _gate = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.capture_batch_start(fixture_plan(&["build-01"], script), cx)
                .1
        })
    });
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .pending_trust_hosts()
        == 1));
    cx.run_until_parked();
    assert!(bounds_of(cx, "batch.key.accept").bottom() <= px(734.));
    click(cx, "batch.key.accept");
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .state()
        == shellune_core::RunState::Completed));
}

#[gpui::test]
async fn update_results_select_only_successful_hosts_and_keep_draft(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    use shellune_core::MaintenanceStep as Op;
    let dir = TempDir::new("batch-update-summary");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(734.)));
    preview_batch(cx, &view, 3);
    write_commands(cx, &["uptime"]);
    assert!(cx.debug_bounds("batch.check").is_some());
    assert!(cx.debug_bounds("batch.template.update").is_none());
    let script = |result| HostScript {
        changed_key: false,
        steps: vec![StepScript::ok("Linux\n"), result],
    };
    let plan = Plan::new()
        .host(
            "build-01",
            script(StepScript::ok("SHELLUNE_UPDATES 17 yes\n")),
        )
        .host(
            "api-02",
            script(StepScript::ok("SHELLUNE_UPDATES 0 unknown\n")),
        )
        .host(
            "edge-03",
            script(StepScript::failing(1, "metadata unavailable\n")),
        );
    cx.update(|_, app| view.update(app, |v, cx| v.capture_batch_check(plan, cx)));
    assert!(settle_batch(cx, &view, |v| v
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    redraw(cx);
    let idx = cx.update(|_, app| {
        let page = view.read(app).batch_panel().run().unwrap();
        assert!(page.is_update_check());
        assert_eq!(page.failed_hosts(), 1);
        let hosts = page.run().hosts();
        let index = hosts
            .iter()
            .position(|h| h.target().label() == "build-01")
            .unwrap();
        let summary = page
            .update_summary(hosts[index].target().host_id())
            .unwrap();
        assert_eq!(summary.count, 17);
        assert_eq!(summary.reboot, Some(true));
        index
    });
    for i in 0..3 {
        let selector = [
            "batch.upgrade.select.0",
            "batch.upgrade.select.1",
            "batch.upgrade.select.2",
        ][i];
        assert_eq!(cx.debug_bounds(selector).is_some(), i == idx);
        if i == idx {
            click(cx, selector)
        }
    }
    click(cx, "batch.upgrade.review");
    cx.update(|_, app| {
        let batch = view.read(app).batch_panel();
        let task = batch.review.as_ref().unwrap();
        assert_eq!(task.targets().len(), 1);
        assert_eq!(task.targets()[0].label(), "build-01");
        assert_eq!(
            task.steps()
                .iter()
                .filter_map(shellune_core::BatchStep::operation)
                .collect::<Vec<_>>(),
            [Op::Inspect, Op::Upgrade, Op::Verify]
        );
        assert!(batch.run().unwrap().is_finished());
    });
    click(cx, "batch.review.back");
    click(cx, "batch.run.retry");
    cx.update(|_, app| {
        let task = view.read(app).batch_panel().review.as_ref().unwrap();
        assert_eq!(task.targets().len(), 1);
        assert_eq!(task.targets()[0].label(), "edge-03");
    });
    click(cx, "batch.review.back");
    click(cx, "batch.run.close.action");

    cx.update(|_, app| {
        assert_eq!(
            view.read(app).batch_panel().candidate(app).unwrap().steps()[0].command(),
            "uptime"
        )
    });
}

fn parameterized_template() -> shellune_core::batch_templates::BatchTemplate {
    use shellune_core::{
        FailurePolicy,
        batch_templates::{BatchTemplate, Step},
    };
    BatchTemplate {
        id: Default::default(),
        name: "Health probe".into(),
        description: "UniqueServiceReview".into(),
        steps: [
            "systemctl status {{service}}",
            "journalctl -u {{service}} -n {{lines:50}}",
        ]
        .into_iter()
        .map(|s| Step::Command {
            text: s.into(),
            parameters: true,
        })
        .collect(),
        concurrency: 3,
        on_failure: FailurePolicy::SkipHost,
    }
}

#[gpui::test]
async fn batch_template_without_hosts_copies_edits_and_deletes_only_the_personal_copy(
    cx: &mut TestAppContext,
) {
    use shellune_core::{FailurePolicy, MaintenanceStep as Op, batch_templates::Step};
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-empty");
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(880.)));
    cx.update(|_, app| view.update(app, |v, cx| v.capture_batch_library(cx)));
    cx.run_until_parked();
    click(cx, "batch.library.new");
    click(cx, "batch.templates.row.1");
    click(cx, "batch.templates.copy");
    type_into(cx, "batch.templates.name", "weekend");
    click(cx, "batch.templates.add.3");
    click(cx, "batch.templates.up.3");
    click(cx, "batch.templates.add");
    type_into(cx, "batch.templates.command.4", "uptime");
    click(cx, "batch.templates.save");
    let library = Library::load(dir.store().root()).unwrap();
    assert_eq!(library.entries().len(), 1);
    let saved = &library.entries()[0];
    assert_eq!(saved.name, "weekend");
    assert_eq!(saved.concurrency, 1);
    assert_eq!(saved.on_failure, FailurePolicy::StopAfterFailure);
    assert_eq!(saved.steps[2], Step::Maintenance(Op::RebootIfNeeded));
    assert_eq!(saved.steps[3], Step::Maintenance(Op::Verify));
    assert_eq!(
        saved.steps[4],
        Step::Command {
            text: "uptime".into(),
            parameters: false
        }
    );
    click(cx, "batch.templates.row.3");
    click(cx, "batch.templates.edit");
    let editor_name = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .batch_panel()
                .template_browser
                .as_ref()
                .and_then(|b| b.editing_name(app))
                .map(str::to_owned)
        })
    };
    assert_eq!(editor_name(cx).as_deref(), Some("weekend"));
    clear_field(cx, "batch.templates.name", 7);
    type_into(cx, "batch.templates.name", "night");
    assert_eq!(editor_name(cx).as_deref(), Some("night"));
    click(cx, "batch.templates.save");
    assert_eq!(
        Library::load(dir.store().root()).unwrap().entries()[0].name,
        "night"
    );
    click(cx, "batch.templates.row.3");
    click(cx, "batch.templates.delete");
    press_key(cx, "escape");
    assert_eq!(
        Library::load(dir.store().root()).unwrap().entries().len(),
        1
    );
    click(cx, "batch.templates.delete");
    click(cx, "batch.templates.delete.yes");
    assert!(
        Library::load(dir.store().root())
            .unwrap()
            .entries()
            .is_empty()
    );
    click(cx, "batch.templates.row.1");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 0);
        assert_eq!(panel.steps().len(), 3);
        assert_eq!(panel.operation(2), Some(Op::Verify));
        assert!(!panel.has_active_run());
    });
}

#[gpui::test]
async fn batch_template_palette_checks_for_changed_entries_and_never_runs(cx: &mut TestAppContext) {
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-palette");
    seed(&dir.store(), batch_hosts());
    let t = parameterized_template();
    Library::update(dir.store().root(), None, Some(t.clone())).unwrap();
    let (view, cx) = snippet_view(cx, &dir);
    let session = live_remote(cx, &view);
    cx.simulate_input("echo unfinished");
    cx.run_until_parked();
    let pending = snippet_sent(cx, &view, session);
    assert!(pending.ends_with(b"echo unfinished"));
    let terminal_focus = cx.update(|window, app| window.focused(app));
    go(cx, crate::app::actions::OpenPalette);
    cx.simulate_input("UniqueServiceReview");
    press_key(cx, "enter");
    press_key(cx, "escape");
    cx.update(|_, app| assert!(view.read(app).palette_open()));
    press_key(cx, "enter");
    type_into(cx, "batch.templates.value.0", "httpd");
    Library::update(dir.store().root(), Some(&t), None).unwrap();
    click(cx, "batch.templates.apply");
    assert!(cx.debug_bounds("batch.templates.error").is_some());
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert!(!panel.has_active_run());
        assert!(panel.template_browser.is_some());
    });
    press_key(cx, "escape");
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(!v.batch_panel().view().is_open());
        assert!(v.palette_open());
        assert!(
            v.palette_titles().is_empty(),
            "refresh the original search after deletion"
        );
    });
    press_key(cx, "escape");
    cx.update(|window, app| {
        assert!(!view.read(app).palette_open());
        assert!(terminal_focus.is_some() && window.focused(app) == terminal_focus);
    });
    assert_eq!(snippet_sent(cx, &view, session), pending);
}

#[gpui::test]
async fn batch_mixed_template_exposes_commands_before_input_and_skip_removes_all_reboots(
    cx: &mut TestAppContext,
) {
    use shellune_core::{MaintenanceStep as Op, batch_templates::Step};
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-reboots");
    seed(&dir.store(), batch_hosts());
    let mut t = parameterized_template();
    t.steps.splice(
        1..1,
        [
            Step::Maintenance(Op::Upgrade),
            Step::Maintenance(Op::RebootIfNeeded),
        ],
    );
    t.steps
        .extend([Step::Maintenance(Op::Reboot), Step::Maintenance(Op::Verify)]);
    Library::update(dir.store().root(), None, Some(t)).unwrap();
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(880.)));
    preview_batch(cx, &view, 1);
    press_key(cx, "f4");
    click(cx, "batch.templates.row.3");
    assert!(cx.debug_bounds("batch.templates.preview.1").is_none());
    click(cx, "batch.templates.commands");
    assert!(cx.debug_bounds("batch.templates.preview.1").is_some());
    click(cx, "batch.templates.commands");
    type_into(cx, "batch.templates.value.0", "sshd");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.operation(2), Some(Op::RebootIfNeeded));
        assert_eq!(panel.operation(4), Some(Op::Reboot));
    });
    click(cx, "batch.reboot.none");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert!(!panel.has_active_run());
        let task = panel.candidate(app).unwrap();
        assert_eq!(task.steps().len(), 4);
        assert_eq!(task.steps()[0].command(), "systemctl status sshd");
        assert_eq!(task.steps()[1].operation(), Some(Op::Upgrade));
        assert_eq!(task.steps()[2].command(), "journalctl -u sshd -n 50");
        assert_eq!(task.steps()[3].operation(), Some(Op::Verify));
    });
}

#[gpui::test]
async fn history_limits_the_view_to_snapshot_matches_but_retries_all_unfinished_work(
    cx: &mut TestAppContext,
) {
    use shellune_core::{
        BatchEventKind as E, BatchRun, BatchRunId, HostState, RunState, StepState,
    };
    let dir = TempDir::new("history-host-filter");
    let mut hosts = batch_hosts();
    let targets = hosts
        .iter()
        .map(|host| shellune_core::BatchTarget::snapshot(host, Default::default()).unwrap())
        .collect();
    hosts[0].set_name("renamed").unwrap();
    hosts[1].set_address("192.0.2.99").unwrap();
    seed(&dir.store(), hosts);
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let steps =
        shellune_core::BatchTask::steps_from_commands(["uptime".to_owned(), "df -h /".to_owned()])
            .unwrap();
    let task = shellune_core::BatchTask::new(steps, targets, 2).unwrap();
    let mut run = BatchRun::planned(&task.confirm(1).unwrap(), BatchRunId::new(), 1);
    let ids: Vec<_> = run.hosts().iter().map(|h| h.target().host_id()).collect();

    for (i, state) in [
        HostState::Succeeded,
        HostState::Failed,
        HostState::Interrupted,
    ]
    .into_iter()
    .enumerate()
    {
        let host = ids[i];
        if i < 2 {
            for step in 0..2 {
                let failed = i == 1 && step == 1;
                run.apply_kind(&E::StepStarted { host, step }).unwrap();
                run.apply_kind(&E::StepFinished {
                    host,
                    step,
                    state: if failed {
                        StepState::Failed
                    } else {
                        StepState::Succeeded
                    },
                    exit: Some(if failed { 3 } else { 0 }),
                    detail: None,
                })
                .unwrap();
            }
        }
        run.apply_kind(&E::HostFinished {
            host,
            state,
            detail: (i == 2).then(|| "Session interrupted".to_owned()),
        })
        .unwrap();
    }
    run.move_to(RunState::Interrupted).unwrap();
    store.save_run(&run).unwrap();
    std::fs::write(store.run_path(BatchRunId::new()), b"broken").unwrap();
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(1120.), px(720.)));
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |v, cx| v.set_capture_locale(Locale::English, cx));
    });
    cx.run_until_parked();
    press_key(cx, palette_keystroke());
    cx.simulate_input("Batch task");
    press_key(cx, "enter");
    press_key(cx, "f6");
    cx.simulate_input("BUILD-01");
    press_key(cx, "f7");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.history_filter(), Some(RunState::Completed));
        assert!(panel.history_filtered("BUILD-01").is_empty());
    });
    assert_fits_inside(
        bounds_of(cx, "batch.history.unreadable_count"),
        size(px(1120.), px(720.)),
        "unreadable summaries",
    );
    for _ in 0..3 {
        press_key(cx, "f7");
    }
    cx.update(|_, app| {
        assert_eq!(
            view.read(app).batch_panel().history_filter(),
            Some(RunState::Interrupted)
        )
    });
    let chosen =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).batch_panel().stored_host());

    press_key(cx, "enter");
    assert_eq!(chosen(cx), Some(ids[0]));
    click(cx, "batch.history.failed_only");
    assert_eq!(chosen(cx), None);
    press_key(cx, "f");
    assert_eq!(chosen(cx), Some(ids[0]));
    click(cx, "batch.history.back");
    clear_field(cx, "batch.history.search", 8);
    type_into(cx, "batch.history.search", "192.0.2.24");
    press_key(cx, "enter");
    assert_eq!(chosen(cx), Some(ids[1]));
    assert!(cx.debug_bounds("batch.history.problem_step.1").is_some());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_capture_locale(Locale::Chinese, cx);
            v.set_theme_choice_for_test(theme::ThemeChoice::Dark, cx);
        })
    });
    cx.run_until_parked();
    for selector in [
        "batch.history.problem_step.1",
        "batch.history.retry",
        "batch.history.clear_host",
    ] {
        assert_fits_inside(bounds_of(cx, selector), design_window(), selector);
    }
    click(cx, "batch.history.clear_host");
    click(cx, "batch.history.next_failure");
    assert_eq!(chosen(cx), Some(ids[2]));
    press_key(cx, "up");
    assert_eq!(chosen(cx), Some(ids[1]));
    press_key(cx, "escape");
    press_key(cx, "enter");
    assert_eq!(chosen(cx), Some(ids[1]));
    press_key(cx, "r");
    for id in ["batch.retry.target.0.step.2", "batch.retry.target.1.step.1"] {
        let chip = bounds_of(cx, id);
        assert_fits_inside(chip, design_window(), id);
        assert!(
            chip.bottom() <= bounds_of(cx, "batch.dialog.body").bottom(),
            "{id} is visible"
        );
    }
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        let pending: Vec<_> = panel
            .targets()
            .iter()
            .map(|t| (t.host_id(), t.starts_at()))
            .collect();
        assert_eq!(pending, [(ids[1], 1), (ids[2], 0)]);
        assert!(!panel.has_active_run());
    });
    // Return to the same snapshot through the keyboard and check the click path too.
    press_key(cx, "f6");
    press_key(cx, "enter");
    assert_eq!(chosen(cx), Some(ids[1]));
    click(cx, "batch.history.retry");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 2);
        assert!(!panel.has_active_run());
    });
    press_key(cx, "escape");
    assert!(!cx.update(|_, app| view.read(app).batch_panel().has_active_run()));
}

#[gpui::test]
async fn cancelling_a_history_retry_restores_the_unsaved_task_and_its_identity(
    cx: &mut TestAppContext,
) {
    use shellune_core::{BatchEventKind, BatchRun, BatchRunId, BatchTask, HostState, RunState};
    for saved_retry in [false, true] {
        let dir = TempDir::new("history-retry-draft");
        let hosts = batch_hosts();
        let targets = hosts
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let target = shellune_core::BatchTarget::snapshot(h, Default::default()).unwrap();
                if saved_retry && i == 1 {
                    target.with_start_step(1)
                } else {
                    target
                }
            })
            .collect();
        seed(&dir.store(), hosts);
        let store = shellune_storage::BatchStore::at(dir.store().root());
        let steps =
            BatchTask::steps_from_commands(["uptime".to_owned(), "date".to_owned()]).unwrap();
        let mut saved = BatchTask::new(steps, targets, 2).unwrap();
        if saved_retry {
            saved = saved.with_retry_origin(BatchRunId::new());
        }
        saved.set_name(Some("Original"));
        let mut book = store.load_tasks_upgrading().unwrap();
        book.insert(saved.clone());
        store.save_tasks(&book).unwrap();

        let failed = saved_task(&["other"], &["build-01"]);
        let mut run = BatchRun::planned(&failed.confirm(1).unwrap(), BatchRunId::new(), 1);
        run.apply_kind(&BatchEventKind::HostFinished {
            host: run.hosts()[0].target().host_id(),
            state: HostState::Interrupted,
            detail: None,
        })
        .unwrap();
        run.move_to(RunState::Interrupted).unwrap();
        store.save_run(&run).unwrap();

        let (view, cx) = hosts_view(cx, dir.store());
        cx.update(|_, app| {
            app.bind_keys(key_bindings(Platform::current()));
            view.update(app, |v, cx| v.capture_batch_library(cx));
        });
        cx.run_until_parked();
        click(cx, "batch.library.edit.0");
        if saved_retry {
            clear_field(cx, "batch.name", 8);
            type_into(cx, "batch.name", "Changed");
            clear_field(cx, "batch.concurrency", 1);
            type_into(cx, "batch.concurrency", "5");
        } else {
            clear_field(cx, "batch.step.field.0", 6);
            type_into(cx, "batch.step.field.0", "echo unsaved");
        }
        let before = cx.update(|_, app| view.read(app).batch_panel().candidate(app).unwrap());
        assert_eq!(before.id(), saved.id());
        if saved_retry {
            assert_eq!(before.name(), Some("Changed"));
            assert_eq!(before.concurrency(), 5);
            assert_eq!(before.retry_of(), saved.retry_of());
            assert_eq!(before.targets()[1].starts_at(), 1);
        } else {
            assert_eq!(before.steps()[0].command(), "echo unsaved");
        }
        for escape in [true, false] {
            for key in ["f6", "enter", "r"] {
                press_key(cx, key);
            }
            cx.update(|_, app| {
                let preview = view.read(app).batch_panel().candidate(app).unwrap();
                assert_eq!(preview.retry_of(), Some(run.id()));
                assert_ne!(preview.id(), before.id());
            });
            if escape {
                press_key(cx, "escape");
            } else {
                click(cx, "batch.preview.cancel");
            }
            cx.update(|_, app| {
                let panel = view.read(app).batch_panel();
                assert!(panel.is_previewing());
                assert_eq!(panel.candidate(app).unwrap(), before);
                assert!(!panel.has_active_run());
            });
        }
        assert_eq!(store.load_tasks_upgrading().unwrap().tasks(), &[saved]);
    }
}

#[gpui::test]
async fn batch_template_keyboard_selects_saves_and_requires_a_separate_review_confirmation(
    cx: &mut TestAppContext,
) {
    use crate::app::view::batch::fixture::{Factory, Gate, Plan};
    use std::sync::Arc;
    let size = size(px(1120.), px(720.));
    let dir = TempDir::new("template-keyboard-confirmation");
    seed(&dir.store(), batch_hosts());
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let (view, cx) = hosts_view_at(cx, dir.store(), size);
    let gate = Gate::new();
    gate.release();
    let factory = Arc::new(Factory::new(Arc::new(Plan::new()), &gate));
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |v, cx| {
            v.batch_test_factory = Some(factory.clone());
            v.capture_batch_library(cx);
        });
    });
    cx.run_until_parked();
    for key in ["f4", "enter", "shift-tab", "enter"] {
        press_key(cx, key);
    }
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert!(panel.template_browser.is_none());
        assert!(panel.maintenance());
        assert_eq!(panel.target_count(), 0);
    });
    press_key(cx, "tab");
    cx.simulate_input("build-01");
    press_key(cx, "enter");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 1);
        assert_eq!(panel.targets()[0].label(), "build-01");
        assert!(panel.review.is_none());
        assert!(!panel.has_active_run());
    });
    assert_eq!(factory.opens(), 0);
    for selector in ["batch.concurrency", "batch.name"] {
        press_key(cx, "tab");
        let field = bounds_of(cx, selector);
        let body = bounds_of(cx, "batch.dialog.body");
        assert!(
            field.top() >= body.top() && field.bottom() <= body.bottom(),
            "{selector} {field:?} should be visible within {body:?}"
        );
    }
    press_key(cx, "tab");
    press_key(cx, "enter");
    assert_eq!(store.load_tasks_upgrading().unwrap().tasks().len(), 1);
    for key in ["tab", "tab", "enter"] {
        press_key(cx, key);
    }
    assert_fits_inside(bounds_of(cx, "batch.review.start"), size, "review");
    press_key(cx, "enter");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert!(panel.review.is_some());
        assert!(!panel.has_active_run());
    });
    assert_eq!(factory.opens(), 0);
    for key in ["tab", "tab", "enter"] {
        press_key(cx, key);
    }
    assert!(settle_batch(cx, &view, |v| v
        .batch_panel()
        .run()
        .is_some_and(crate::app::batch::BatchRunPage::is_finished)));
    assert_eq!(factory.opens(), 1);
}

/// R8: Batch steps preserve multi-line shell scripts verbatim (zero `&&` flattening)
/// via TextArea editors and support queuing subsequent runs cleanly in non-blocking
/// `Destination::Batch`.
#[gpui::test]
async fn t6_batch_multiline_scripts_verbatim_and_queued_runs_in_non_blocking_batch(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-multiline-queue");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 1);

    // 1. Multi-line `if ... then ... fi` shell script stays verbatim without `&&` flattening.
    let multiline = "if [ -f /etc/os-release ]; then\n  cat /etc/os-release\nfi";
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.open_snippet_text_as_batch(multiline, cx);
        });
    });
    cx.run_until_parked();
    let candidate_cmd = cx.update(|_, app| {
        view.read(app)
            .batch_panel()
            .candidate(app)
            .expect("valid multiline task")
            .steps()[0]
            .command()
            .to_owned()
    });
    assert_eq!(
        candidate_cmd, multiline,
        "multi-line script must be preserved verbatim without && flattening"
    );
    assert!(!candidate_cmd.contains("&&"));

    // 2. While run #1 is actively blocked on a gate, user can queue run #2 via
    // `batch.preview.queue`, and run #2 starts automatically once run #1 finishes.
    use crate::app::view::batch::fixture::{Factory, Gate, Plan};
    use std::sync::Arc;
    let gate = Gate::new();
    let script_factory = Arc::new(Factory::new(Arc::new(Plan::new()), &gate));
    cx.update(|_, app| {
        view.update(app, |v, _| {
            v.batch_test_factory = Some(script_factory.clone());
        });
    });
    click(cx, "batch.preview.confirm");
    cx.run_until_parked();
    let first_run_id = cx.update(|_, app| view.read(app).batch_panel().run().map(|p| p.run().id()));
    assert!(first_run_id.is_some(), "first batch run started");

    // Open editor in non-blocking Destination::Batch while run #1 is active and queue run #2.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.capture_batch_preview(cx);
            v.capture_batch_commands(&["echo second-queued-run"], cx)
                .unwrap();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("batch.preview.queue").is_some(),
        "Queue run button is shown while another run is active"
    );
    click(cx, "batch.preview.queue");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).batch_panel().queued_runs().len()),
        1,
        "second run queued cleanly without interrupting active run"
    );
    assert!(cx.debug_bounds("batch.queue").is_some());
    assert!(cx.debug_bounds("batch.queue.badge").is_some());

    // Release gate so run #1 finishes -> queued run #2 auto-starts and finishes!
    gate.release();
    assert!(
        settle_batch(cx, &view, |v| {
            v.batch_panel().queued_runs().is_empty()
                && v.batch_panel()
                    .run()
                    .is_some_and(|p| p.run().id() != first_run_id.unwrap() && p.is_finished())
        }),
        "queued run automatically started and completed after first run finished"
    );
}

/// R8 (T6-A2 regression): `poll_batch` returns `false` when handing off to a queued batch
/// run (so the previous polling loop exits cleanly without leaking duplicate loops) and
/// does NOT emit a false `"Started queued batch run"` toast if `start_batch` fails.
#[gpui::test]
async fn t6_a2_poll_batch_exits_old_loop_and_skips_false_toast_on_failed_queued_start(
    cx: &mut TestAppContext,
) {
    use crate::app::view::batch::fixture::{Factory, Gate, Plan};
    use std::sync::Arc;

    let dir = TempDir::new("batch-poll-queue-edge");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 1);

    // 1. Start run #1 behind a gate, queue run #2, then remove the target host so run #2's
    // `start_batch` fails validation when run #1 completes.
    let gate = Gate::new();
    let factory = Arc::new(Factory::new(Arc::new(Plan::new()), &gate));
    let target_host_id = cx.update(|_, app| view.read(app).book().hosts()[0].id());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.capture_batch_commands(&["echo first-run"], cx).unwrap();
            v.batch_test_factory = Some(factory.clone());
        });
    });
    cx.run_until_parked();
    click(cx, "batch.preview.confirm");
    cx.run_until_parked();

    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.capture_batch_preview(cx);
            v.capture_batch_commands(&["echo doomed-queued-run"], cx)
                .unwrap();
        });
    });
    cx.run_until_parked();
    click(cx, "batch.preview.queue");
    cx.run_until_parked();

    // Remove the host so the queued run cannot start once run #1 finishes.
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.delete_host_for_test(target_host_id, cx);
        });
    });
    gate.release();
    // Wait briefly for the background runner of run #1 to reach Finished, then pump once.
    std::thread::sleep(std::time::Duration::from_millis(60));
    let keep_old_loop = cx.update(|_, app| view.update(app, |v, cx| v.poll_batch_for_test(cx)));
    assert!(
        !keep_old_loop,
        "old polling loop must return false when handing off (or failing) a queued run"
    );
    assert!(
        !cx.update(|_, app| view.read(app).batch_panel().is_watching()),
        "failed queued start must not be watching"
    );
    assert!(
        !cx.update(|_, app| {
            view.read(app)
                .toast_titles()
                .iter()
                .any(|t| t.contains("Started queued batch run"))
        }),
        "failed queued start must NOT emit a false 'Started queued batch run' toast"
    );
}

#[gpui::test]
fn a_long_batch_reveals_the_first_invalid_step_and_keeps_every_command(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{Factory, Gate, Plan};
    use std::sync::Arc;
    let dir = TempDir::new("batch-editor-errors");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    preview_batch(cx, &view, 1);
    let mut commands = vec!["uptime"; shellune_core::MAX_BATCH_STEPS];
    commands[24] = "";
    let factory = Arc::new(Factory::new(Arc::new(Plan::new()), &Gate::new()));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.batch_test_factory = Some(factory.clone());
            view.capture_batch_commands(&commands, cx).unwrap();
            view.batch_panel()
                .concurrency()
                .unwrap()
                .update(cx, |field, cx| field.set_text("0", cx));
        });
    });
    cx.run_until_parked();
    let check = |cx: &mut VisualTestContext, field: &'static str| {
        let body = bounds_of(cx, "batch.dialog.body");
        let footer = bounds_of(cx, "batch.dialog.footer");
        assert_inside_bounds(bounds_of(cx, field), body, field);
        assert_inside_bounds(
            bounds_of(cx, "batch.editor.invalid"),
            footer,
            "validation message",
        );
        assert_inside_bounds(bounds_of(cx, "batch.preview.confirm"), footer, "confirm");
        assert_fits_inside(footer, design_window(), "batch editor footer");
        assert!(body.bottom() <= footer.top());
        assert!(cx.update(|_, app| !view.read(app).batch_panel().has_active_run()));
    };
    click(cx, "batch.preview.save");
    check(cx, "batch.step.field.24");
    cx.simulate_input("hostname");
    cx.run_until_parked();
    assert!(cx.debug_bounds("batch.editor.invalid").is_none());
    click(cx, "batch.preview.confirm");
    check(cx, "batch.concurrency");
    assert!(cx.update(|window, app| {
        view.read(app)
            .batch_panel()
            .concurrency()
            .unwrap()
            .read(app)
            .focus_handle()
            .is_focused(window)
    }));
    clear_field(cx, "batch.concurrency", 1);
    cx.simulate_input("2");
    cx.run_until_parked();
    assert!(cx.debug_bounds("batch.editor.invalid").is_none());
    click(cx, "batch.preview.save");
    let book = shellune_storage::BatchStore::at(dir.store().root())
        .load_tasks_upgrading()
        .unwrap();
    assert_eq!(book.tasks().len(), 1);
    let task = &book.tasks()[0];
    assert_eq!(task.steps().len(), shellune_core::MAX_BATCH_STEPS);
    assert_eq!(task.steps()[24].command(), "hostname");
    assert_eq!(task.concurrency(), 2);
    assert_eq!(factory.opens(), 0);
}

#[gpui::test]
fn run_and_history_actions_stay_available_during_status_changes(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let dir = TempDir::new("batch-run-actions");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    preview_batch(cx, &view, 2);
    let script = HostScript::new(vec![StepScript::holding("started\n")]);
    let (_factory, gate) = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.capture_batch_commands(&["uptime"], cx).unwrap();
            view.capture_batch_start(fixture_plan(&["build-01", "api-02"], script), cx)
        })
    });
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .is_some_and(|page| page.running_hosts() == 2)));
    let check = |cx: &mut VisualTestContext, footer: &'static str, actions: &[&'static str]| {
        let bounds = bounds_of(cx, footer);
        assert_inside_bounds(bounds, bounds_of(cx, "batch.workspace.sheet"), footer);
        assert_fits_inside(bounds, design_window(), footer);
        for &action in actions {
            assert_inside_bounds(bounds_of(cx, action), bounds, action);
        }
    };
    for locale in [Locale::Chinese, Locale::English] {
        cx.update(|_, app| view.update(app, |view, cx| view.set_capture_locale(locale, cx)));
        cx.run_until_parked();
        check(
            cx,
            "batch.run.footer",
            &[
                "batch.run.pause",
                "batch.run.cancel",
                "batch.run.diagnostics",
                "batch.run.background",
            ],
        );
    }
    click(cx, "batch.run.pause");
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .state()
        == shellune_core::RunState::Paused));
    cx.run_until_parked();
    check(
        cx,
        "batch.run.footer",
        &["batch.run.resume", "batch.run.background"],
    );
    click(cx, "batch.run.resume");
    gate.release();
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    cx.run_until_parked();
    check(
        cx,
        "batch.run.footer",
        &["batch.run.close.action", "batch.run.diagnostics"],
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.capture_batch_history(cx);
            assert!(view.capture_batch_stored(0, cx));
        })
    });
    cx.run_until_parked();
    check(
        cx,
        "batch.history.footer",
        &["batch.history.diagnostics", "batch.history.dismiss"],
    );
    click(cx, "batch.history.dismiss");
    assert!(cx.debug_bounds("batch.workspace.sheet").is_none());
}

#[gpui::test]
fn queued_maintenance_requires_review_and_cannot_start_after_the_previous_run_ends(
    cx: &mut TestAppContext,
) {
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let dir = TempDir::new("batch-queue-review");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    preview_batch(cx, &view, 1);
    let (factory, gate) = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.capture_batch_commands(&["uptime"], cx).unwrap();
            let plan = fixture_plan(
                &["build-01"],
                HostScript::new(vec![StepScript::holding("running")]),
            );
            let (factory, gate) = view.capture_batch_start(plan, cx);
            view.batch_test_factory = Some(factory.clone());
            (factory, gate)
        })
    });
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .running_hosts()
        == 1));
    preview_batch(cx, &view, 1);
    click(cx, "batch.templates.toggle");
    click(cx, "batch.template.reboot");
    let draft = cx.update(|_, app| view.read(app).batch_panel().candidate(app).unwrap());
    assert!(draft.steps().iter().any(|step| {
        step.operation()
            .is_some_and(shellune_core::MaintenanceStep::reboots)
    }));
    click(cx, "batch.preview.queue");
    assert!(cx.debug_bounds("batch.review.queue").is_some());
    press_key(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).batch_panel().queued_runs().is_empty()));
    press_key(cx, "escape");
    assert!(cx.debug_bounds("batch.review.queue").is_none());
    click(cx, "batch.preview.queue");
    click(cx, "batch.review.start");
    assert_eq!(
        cx.update(|_, app| view.read(app).batch_panel().queued_runs().front().cloned()),
        Some(draft.clone())
    );
    scroll_wholly_into_view(cx, "batch.dialog.body", "batch.queue.remove.0");
    click(cx, "batch.queue.remove.0");
    assert!(cx.update(|_, app| view.read(app).batch_panel().queued_runs().is_empty()));
    click(cx, "batch.preview.queue");
    assert!(cx.debug_bounds("batch.review.queue").is_some());
    gate.release();
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    cx.run_until_parked();
    click(cx, "batch.review.start");
    assert!(cx.debug_bounds("batch.review.start").is_none());
    assert!(cx.debug_bounds("batch.problem").is_some());
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.candidate(app).unwrap(), draft);
        assert!(panel.queued_runs().is_empty());
        assert!(!panel.is_watching());
    });
    assert_eq!(factory.opens(), 1);
}

#[gpui::test]
fn library_confirmation_follows_the_selection_and_preserves_an_unsaved_edit(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("batch-library-confirmation");
    seed(&dir.store(), batch_hosts());
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let mut book = store.load_tasks_upgrading().unwrap();
    let mut first = saved_task(&["uptime"], &["build-01"]);
    first.set_name(Some("Inventory ".repeat(32)));
    let second = saved_task(&["hostname"], &["api-02"]);
    book.insert(first.clone());
    book.insert(second.clone());
    store.save_tasks(&book).unwrap();
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| view.capture_batch_library(cx));
    });
    cx.run_until_parked();
    assert_inside_bounds(
        bounds_of(cx, "batch.library.delete.0"),
        bounds_of(cx, "batch.library.preview"),
        "long task name",
    );
    click(cx, "batch.library.delete.0");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("batch.library.delete_ask.0").is_none());
    click(cx, "batch.library.delete.0");
    press_key(cx, "escape");
    assert!(cx.debug_bounds("batch.library.delete.0").is_some());
    click(cx, "batch.library.delete.0");
    press_key(cx, "down");
    assert!(cx.update(|_, app| view.read(app).batch_panel().delete_asked().is_none()));
    assert_eq!(store.load_tasks_upgrading().unwrap().tasks().len(), 2);
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).batch_panel().task_id()),
        second.id()
    );
    clear_field(cx, "batch.step.field.0", 8);
    type_into(cx, "batch.step.field.0", "echo draft");
    click(cx, "batch.switch.library");
    click(cx, "batch.library.row.0");
    click(cx, "batch.library.edit.0");
    assert!(cx.debug_bounds("batch.library.replace").is_some());
    press_key(cx, "escape");
    click(cx, "batch.library.row.1");
    press_key(cx, "enter");
    cx.update(|_, app| {
        let batch = view.read(app).batch_panel();
        assert_eq!(batch.task_id(), second.id());
        assert_eq!(batch.steps()[0].read(app).text(), "echo draft");
    });
    click(cx, "batch.switch.library");
    click(cx, "batch.library.row.0");
    click(cx, "batch.library.edit.0");
    press_key(cx, "tab");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).batch_panel().task_id()),
        first.id()
    );
    click(cx, "batch.switch.library");
    click(cx, "batch.library.row.1");
    click(cx, "batch.library.delete.1");
    press_key(cx, "tab");
    press_key(cx, "enter");
    assert_eq!(store.load_tasks_upgrading().unwrap().tasks(), &[first]);
    assert!(cx.update(|_, app| !view.read(app).batch_panel().has_active_run()));
}

#[gpui::test]
fn unreadable_lists_offer_reload_without_claiming_that_they_are_empty(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-read-recovery");
    seed(&dir.store(), batch_hosts());
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let mut book = store.load_tasks_upgrading().unwrap();
    book.insert(saved_task(&["uptime"], &["build-01"]));
    store.save_tasks(&book).unwrap();
    let original = std::fs::read(store.tasks_path()).unwrap();
    std::fs::write(store.tasks_path(), b"bad document").unwrap();
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| view.capture_batch_library(cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("batch.library.file_problem").is_some());
    assert!(cx.debug_bounds("batch.library.empty").is_none());
    assert_eq!(std::fs::read(store.tasks_path()).unwrap(), b"bad document");
    std::fs::write(store.tasks_path(), &original).unwrap();
    click(cx, "batch.library.reload");
    assert!(cx.debug_bounds("batch.library.file_problem").is_none());
    assert!(cx.debug_bounds("batch.library.row.0").is_some());
    std::fs::write(store.tasks_path(), b"bad document").unwrap();
    press_key(cx, "f5");
    assert!(cx.debug_bounds("batch.library.file_problem").is_some());
    assert!(cx.debug_bounds("batch.library.row.0").is_some());
    std::fs::write(store.tasks_path(), &original).unwrap();
    press_key(cx, "f5");
    assert!(cx.debug_bounds("batch.library.file_problem").is_none());
    if store.runs_dir().is_dir() {
        std::fs::remove_dir(store.runs_dir()).unwrap();
    }
    std::fs::write(store.runs_dir(), b"unreadable directory").unwrap();
    press_key(cx, "f6");
    assert!(cx.debug_bounds("batch.history.file_problem").is_some());
    assert!(cx.debug_bounds("batch.history.empty").is_none());
    std::fs::remove_file(store.runs_dir()).unwrap();
    click(cx, "batch.history.reload");
    assert!(cx.debug_bounds("batch.history.file_problem").is_none());
    assert!(cx.debug_bounds("batch.history.empty").is_some());
    assert!(cx.update(|_, app| !view.read(app).batch_panel().has_active_run()));
}

#[gpui::test]
fn long_results_keep_host_selection_output_and_retry_scoped_to_the_visible_run(
    cx: &mut TestAppContext,
) {
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    let dir = TempDir::new("batch-output-scroll");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| view.set_capture_locale(Locale::English, cx));
    });
    preview_batch(cx, &view, 2);
    let commands = vec!["uptime"; shellune_core::MAX_BATCH_STEPS];
    let mut steps = vec![StepScript::ok("next\n"); commands.len()];
    steps[0] = StepScript::ok("test token=do-not-copy\n");
    let (factory, _gate) = cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.capture_batch_commands(&commands, cx).unwrap();
            view.capture_batch_start(
                fixture_plan(&["build-01", "api-02"], HostScript::new(steps)),
                cx,
            )
        })
    });
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    cx.run_until_parked();
    let check_output = |cx: &mut VisualTestContext, selectors: [&'static str; 9]| {
        let [
            first,
            steps,
            second,
            line,
            output,
            last,
            body,
            state,
            footer,
        ] = selectors;
        let row = bounds_of(cx, first);
        assert_inside_bounds(bounds_of(cx, steps), row, "summary of 32 steps");
        let second = bounds_of(cx, second);
        assert!(row.bottom() <= second.top(), "adjacent hosts stay separate");
        assert_inside_bounds(bounds_of(cx, line), bounds_of(cx, output), "first line");
        press_key(cx, "pagedown");
        assert!(bounds_of(cx, line).bottom() < bounds_of(cx, output).top());
        press_key(cx, "down");
        assert_inside_bounds(
            bounds_of(cx, line),
            bounds_of(cx, output),
            "new host restarts at the top",
        );
        press_key(cx, "end");
        assert_inside_bounds(bounds_of(cx, last), bounds_of(cx, body), "last step");
        assert_inside_bounds(bounds_of(cx, state), bounds_of(cx, last), "last exit code");
        assert_fits_inside(bounds_of(cx, footer), design_window(), "fixed footer");
        press_key(cx, "home");
    };
    check_output(
        cx,
        [
            "batch.run.host.0",
            "batch.run.steps.0",
            "batch.run.host.1",
            "batch.run.output.line.0",
            "batch.run.output",
            "batch.run.timeline.31",
            "batch.run.body",
            "batch.run.timeline.31.state",
            "batch.run.footer",
        ],
    );
    click(cx, "batch.run.output.copy");
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    assert!(!copied.contains("do-not-copy"));
    assert!(copied.contains("token=<hidden>"));
    click(cx, "batch.run.output.expand");
    let expanded = bounds_of(cx, "batch.run.output").size.height;
    let run = cx.update(|_, app| view.read(app).batch_panel().run().unwrap().run().id());
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let log = std::fs::read(store.log_path(run)).unwrap();
    std::fs::write(store.log_path(run), b"invalid event\n").unwrap();
    press_key(cx, "f6");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("batch.history.output.unread").is_some());
    assert!(cx.debug_bounds("batch.history.output.empty").is_none());
    assert!(cx.debug_bounds("batch.history.output.copy").is_none());
    std::fs::write(store.log_path(run), log).unwrap();
    click(cx, "batch.history.output.retry");
    assert!(cx.debug_bounds("batch.history.output.unread").is_none());
    assert!(bounds_of(cx, "batch.history.output").size.height < expanded);
    check_output(
        cx,
        [
            "batch.history.host.0",
            "batch.history.steps.0",
            "batch.history.host.1",
            "batch.history.output.line.0",
            "batch.history.output",
            "batch.history.timeline.31",
            "batch.history.body",
            "batch.history.timeline.31.state",
            "batch.history.footer",
        ],
    );
    press_key(cx, "r");
    click(cx, "batch.history.retry");
    assert!(cx.debug_bounds("batch.history.detail").is_some());
    assert!(cx.debug_bounds("batch.history.problem").is_none());
    click(cx, "batch.switch.run");
    assert_eq!(bounds_of(cx, "batch.run.output").size.height, expanded);
    assert_eq!(factory.opens(), 2);
}

#[gpui::test]
async fn a_finished_run_respects_a_host_chosen_before_the_failure(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    let dir = TempDir::new("batch-read-host-output");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    preview_batch(cx, &view, 3);
    write_commands(cx, &["uptime"]);
    let plan = Plan::new()
        .host(
            "build-01",
            HostScript::new(vec![StepScript::holding("build ready\n")]),
        )
        .host(
            "api-02",
            HostScript::new(vec![StepScript::failing(3, "target missing\n")]),
        )
        .host(
            "edge-03",
            HostScript::new(vec![StepScript::ok("edge ready\n")]),
        );
    let (_factory, gate) =
        cx.update(|_, app| view.update(app, |v, cx| v.capture_batch_start(plan, cx)));
    assert!(settle_batch(cx, &view, |view| view
        .batch_panel()
        .run()
        .is_some_and(|page| {
            page.running_hosts() > 0 && !page.is_finished()
        })));
    redraw(cx);
    let chosen = cx.update(|_, app| {
        let page = view.read(app).batch_panel().run().unwrap();
        page.run()
            .hosts()
            .iter()
            .position(|host| host.target().label() == "edge-03")
            .unwrap()
    });
    click(cx, &format!("batch.run.host.{chosen}"));
    gate.release();
    assert!(settle_batch(cx, &view, |v| v
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    redraw(cx);
    let selection = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            let page = view.read(app).batch_panel().run().unwrap();
            page.selected()
                .map(|id| page.run().host(id).unwrap().target().label().to_owned())
        })
    };
    assert_eq!(selection(cx).as_deref(), Some("edge-03"));
    click(cx, "batch.run.output.copy");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("edge ready")
    );

    type_into(cx, "batch.run.search", "edge");
    click(cx, "batch.run.filter.failed");
    assert!(cx.debug_bounds("batch.run.hosts.empty").is_some());
    assert!(cx.debug_bounds("batch.run.output.copy").is_none());
    assert!(selection(cx).is_none());
    click(cx, "batch.run.failed");
    assert_eq!(selection(cx).as_deref(), Some("api-02"));
    click(cx, "batch.run.output.copy");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("target missing")
    );
}

#[gpui::test]
async fn stderr_filter_limits_copy_without_crossing_hosts_or_run_history(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    let dir = TempDir::new("batch-visible-errors");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    preview_batch(cx, &view, 3);
    write_commands(cx, &["uptime", "deploy --check"]);
    let good = HostScript::new(vec![StepScript::ok("ok\n"), StepScript::ok("done\n")]);
    let plan = Plan::new()
        .host("build-01", good.clone())
        .host(
            "api-02",
            HostScript::new(vec![
                StepScript::ok("service running\n".repeat(60)),
                StepScript::failing(3, "missing environment token=private-example\n"),
            ]),
        )
        .host("edge-03", good);
    let (_factory, _gate) =
        cx.update(|_, app| view.update(app, |v, cx| v.capture_batch_start(plan, cx)));
    assert!(settle_batch(cx, &view, |v| v
        .batch_panel()
        .run()
        .unwrap()
        .is_finished()));
    redraw(cx);
    let copied = |cx: &mut VisualTestContext| cx.read_from_clipboard().unwrap().text().unwrap();
    let all_lines = |text: String| {
        assert!(!text.contains("private-example"));
        assert!(text.contains("service running"));
        assert!(text.contains("missing environment token=<hidden>"));
    };
    click(cx, "batch.run.output.copy");
    all_lines(copied(cx));
    press_key(cx, "pagedown");
    click(cx, "batch.run.output.stderr");
    assert_inside_bounds(
        bounds_of(cx, "batch.run.output.line.0"),
        bounds_of(cx, "batch.run.output"),
        "visible stderr",
    );
    assert!(cx.debug_bounds("batch.run.output.line.1").is_none());
    click(cx, "batch.run.output.copy");
    assert_eq!(copied(cx), "missing environment token=<hidden>");
    press_key(cx, "down");
    assert!(cx.debug_bounds("batch.run.output.stderr").is_none());
    click(cx, "batch.run.output.copy");
    assert_eq!(copied(cx), "ok\ndone");
    press_key(cx, "f6");
    press_key(cx, "enter");
    click(cx, "batch.history.output.copy");
    all_lines(copied(cx));
    click(cx, "batch.history.output.stderr");
    click(cx, "batch.history.output.copy");
    assert_eq!(copied(cx), "missing environment token=<hidden>");
    click(cx, "batch.history.output.stderr");
    click(cx, "batch.history.output.copy");
    all_lines(copied(cx));
}
