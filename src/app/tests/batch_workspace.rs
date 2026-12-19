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
async fn batch_small_window_keeps_commands_and_confirmation_reachable(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-small");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(720.), px(480.)));
    preview_batch(cx, &view, 2);
    let confirm = bounds_of(cx, "batch.preview.confirm");
    assert!(bounds_of(cx, "batch.step.field.0").bottom() <= confirm.top());
    assert!(confirm.bottom() <= px(480.));
    click(cx, "batch.targets.toggle");
    type_into(cx, "batch.targets.search", "build-01");
    click(cx, "batch.targets.toggle");
    assert!(
        bounds_of(cx, "batch.step.field.0").bottom()
            <= bounds_of(cx, "batch.preview.confirm").top()
    );
    cx.update(|_, app| assert_eq!(view.read(app).batch_panel().target_count(), 2));
}

#[gpui::test]
async fn batch_library_previews_the_last_match_before_editing(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-preview-many");
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let mut book = store.load_tasks_upgrading().expect("library");
    for i in 0..300 {
        let mut task = saved_task(&[&format!("echo {i}")], &["build-01"]);
        task.set_name(Some(format!("Test {i}")));
        book.insert(task);
    }
    store.save_tasks(&book).expect("saved");
    let (view, cx) = hosts_view(cx, dir.store());
    cx.update(|_, app| view.update(app, |v, cx| v.capture_batch_library(cx)));
    cx.run_until_parked();
    type_into(cx, "batch.library.search", "echo 299");
    assert!(cx.debug_bounds("batch.library.preview").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).batch_library_visible_count_for_test(app)),
        1
    );
    click(cx, "batch.library.edit.0");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.commands(app), ["echo 299"]);
        assert!(!panel.has_active_run());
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
async fn batch_maintenance_keeps_review_reachable_on_small_windows(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-maintenance-small");
    seed(&dir.store(), batch_hosts());
    let (view, cx) = hosts_view_at(cx, dir.store(), size(px(720.), px(480.)));
    preview_batch(cx, &view, 2);
    click(cx, "batch.templates.toggle");
    click(cx, "batch.template.update");
    click(cx, "batch.reboot.always");
    click(cx, "batch.preview.confirm");
    assert!(bounds_of(cx, "batch.review.start").bottom() <= px(480.));
    click(cx, "batch.review.back");
    click(cx, "batch.reboot.none");
    cx.update(|_, app| {
        let task = view.read(app).batch_panel().candidate(app).unwrap();
        assert_eq!(task.steps().len(), 3);
        assert!(
            task.steps()
                .iter()
                .all(|step| !step.operation().unwrap().reboots())
        );
    });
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
async fn batch_template_preview_keeps_only_explicit_hosts_and_cancellation_keeps_input(
    cx: &mut TestAppContext,
) {
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-params");
    seed(&dir.store(), batch_hosts());
    Library::update(dir.store().root(), None, Some(parameterized_template())).unwrap();
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 1);
    write_commands(cx, &["uptime"]);
    let prior = cx.update(|window, app| window.focused(app));
    press_key(cx, "f4");
    type_into(cx, "batch.templates.search", "uniqueservicereview");
    press_key(cx, "enter");
    click(cx, "batch.templates.apply");
    assert!(cx.debug_bounds("batch.templates.error").is_some());
    press_key(cx, "escape");
    press_key(cx, "escape");
    cx.update(|_, app| assert_eq!(view.read(app).batch_panel().commands(app), ["uptime"]));
    assert!(prior.is_some() && cx.update(|window, app| window.focused(app)) == prior);
    press_key(cx, "f4");
    click(cx, "batch.templates.row.3");
    type_into(cx, "batch.templates.value.0", "nginx");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 1);
        let task = panel.candidate(app).unwrap();
        assert_eq!(task.concurrency(), 3);
        assert_eq!(task.steps()[0].command(), "systemctl status nginx");
        assert_eq!(task.steps()[1].command(), "journalctl -u nginx -n 50");
        assert!(!panel.has_active_run());
    });
    assert_eq!(
        Library::load(dir.store().root()).unwrap().entries()[0].steps,
        parameterized_template().steps
    );
    preview_batch(cx, &view, 0);
    cx.update(|_, app| assert_eq!(view.read(app).batch_panel().target_count(), 3));
    click(cx, "batch.templates");
    click(cx, "batch.templates.row.0");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| assert_eq!(view.read(app).batch_panel().target_count(), 0));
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
async fn batch_palette_reopens_the_selected_builtin_after_refresh(cx: &mut TestAppContext) {
    let dir = TempDir::new("batch-template-palette-builtin");
    let mut workspace = Workspace::new();
    workspace.set_locale(Locale::Chinese);
    let store = dir.store();
    let (view, cx) =
        cx.add_window_view(move |_, cx| ShelluneView::with_store(cx, workspace, store));
    cx.simulate_resize(design_window());
    cx.update(|window, app| view.update(app, |v, cx| v.toggle_palette(window, cx)));
    cx.run_until_parked();
    cx.simulate_input("内置模板");
    press_key(cx, "down");
    let selected = cx.update(|_, app| view.read(app).palette_selected_title().unwrap());
    assert!(selected.ends_with("系统更新"));
    press_key(cx, "enter");
    press_key(cx, "escape");
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(v.palette_open());
        assert_eq!(v.palette_selected_title().unwrap(), selected);
    });
    press_key(cx, "enter");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(
            panel.operation(1),
            Some(shellune_core::MaintenanceStep::Upgrade)
        );
        assert_eq!(panel.target_count(), 0);
        assert!(!panel.has_active_run());
    });
}

#[gpui::test]
async fn batch_palette_preview_returns_to_filtered_results_then_the_draft(cx: &mut TestAppContext) {
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-palette-draft");
    seed(&dir.store(), batch_hosts());
    let t = parameterized_template();
    let mut other = parameterized_template();
    other.name = "Second probe".into();
    Library::update(dir.store().root(), None, Some(t)).unwrap();
    Library::update(dir.store().root(), None, Some(other)).unwrap();
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 1);
    write_commands(cx, &["uptime"]);
    let draft_focus = cx.update(|window, app| window.focused(app));
    cx.update(|window, app| view.update(app, |v, cx| v.toggle_palette(window, cx)));
    cx.run_until_parked();
    cx.simulate_input("UniqueServiceReview");
    press_key(cx, "down");
    let palette_focus = cx.update(|window, app| window.focused(app));
    let chosen = cx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.palette_titles().len(), 2);
        v.palette_selected_title().unwrap()
    });
    for _ in 0..2 {
        press_key(cx, "enter");
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(!v.palette_open());
            assert!(v.batch_panel().template_browser.is_some());
        });
        press_key(cx, "escape");
        cx.update(|window, app| {
            let v = view.read(app);
            assert!(v.palette_open());
            assert!(v.batch_panel().template_browser.is_none());
            assert_eq!(v.palette_titles().len(), 2);
            assert_eq!(v.palette_selected_title().unwrap(), chosen);
            assert!(palette_focus.is_some() && window.focused(app) == palette_focus);
        });
    }
    cx.simulate_input("ZZZZZZZZ");
    cx.run_until_parked();
    cx.update(|_, app| assert!(view.read(app).palette_titles().is_empty()));
    press_key(cx, "escape");
    cx.update(|window, app| {
        let v = view.read(app);
        assert!(!v.palette_open());
        assert!(draft_focus.is_some() && window.focused(app) == draft_focus);
        assert_eq!(v.batch_panel().commands(app), ["uptime"]);
        assert_eq!(v.batch_panel().target_count(), 1);
        assert!(!v.batch_panel().has_active_run());
    });
}

#[gpui::test]
async fn cancelling_retry_at_second_step_restores_palette_templates(cx: &mut TestAppContext) {
    use crate::app::view::batch::fixture::{HostScript, StepScript};
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-palette-retry");
    seed(&dir.store(), batch_hosts());
    Library::update(dir.store().root(), None, Some(parameterized_template())).unwrap();
    let (view, cx) = hosts_view(cx, dir.store());
    preview_batch(cx, &view, 1);
    write_commands(cx, &["uptime", "date"]);
    let script = HostScript::new(vec![StepScript::ok("up"), StepScript::failing(1, "failed")]);
    let _gate = cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.capture_batch_start(fixture_plan(&["build-01"], script), cx)
                .1
        })
    });
    assert!(settle_batch(cx, &view, |v| v
        .batch_panel()
        .run()
        .is_some_and(crate::app::batch::BatchRunPage::is_finished)));
    click(cx, "batch.run.retry");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert!(panel.is_retry());
        assert_eq!(panel.candidates()[0].starts_at(), 1);
    });
    click(cx, "batch.preview.cancel");
    cx.update(|window, app| view.update(app, |v, cx| v.toggle_palette(window, cx)));
    cx.run_until_parked();
    cx.simulate_input("UniqueServiceReview");
    cx.run_until_parked();
    cx.update(|_, app| {
        let v = view.read(app);
        assert!(!v.batch_panel().is_retry());
        assert_eq!(v.palette_titles().len(), 1);
    });
    press_key(cx, "enter");
    cx.update(|_, app| assert!(view.read(app).batch_panel().template_browser.is_some()));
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
async fn batch_template_actions_fit_small_windows_and_remain_keyboard_reachable(
    cx: &mut TestAppContext,
) {
    for (locale, mode) in [
        (Locale::Chinese, theme::ThemeChoice::Light),
        (Locale::English, theme::ThemeChoice::Dark),
    ] {
        let dir = TempDir::new("batch-template-narrow");
        let mut workspace = Workspace::new();
        workspace.set_locale(locale);
        let store = dir.store();
        let (view, cx) =
            cx.add_window_view(move |_, cx| ShelluneView::with_store(cx, workspace, store));
        let size = size(px(720.), px(480.));
        cx.simulate_resize(size);
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.set_theme_choice_for_test(mode, cx);
                v.set_zoom_for_test(*Zoom::ALL.last().unwrap(), cx);
                v.capture_batch_library(cx);
            })
        });
        cx.run_until_parked();
        press_key(cx, "f4");
        for id in [
            "batch.templates.search",
            "batch.templates.blank",
            "batch.templates.back",
        ] {
            assert_fits_inside(bounds_of(cx, id), size, id);
        }
        press_key(cx, "down");
        press_key(cx, "enter");
        assert_fits_inside(bounds_of(cx, "batch.templates.apply"), size, "apply");
        press_key(cx, "escape");
        press_key(cx, "tab");
        press_key(cx, "enter");
        assert_fits_inside(bounds_of(cx, "batch.templates.save"), size, "save");
        press_key(cx, "escape");
        press_key(cx, "escape");
        cx.update(|_, app| assert!(view.read(app).batch_panel().template_browser.is_none()));
    }
}

#[gpui::test]
async fn batch_template_saved_from_a_task_keeps_the_definition_but_never_its_targets(
    cx: &mut TestAppContext,
) {
    use shellune_core::batch_templates::Step;
    use shellune_storage::batch_templates::Library;
    let dir = TempDir::new("batch-template-saved");
    let store = shellune_storage::BatchStore::at(dir.store().root());
    let mut book = store.load_tasks_upgrading().unwrap();
    let mut saved = saved_task(&["echo {{literal}}", "date"], &["api-02", "build-01"]);
    saved.set_name(Some("Two machines"));
    book.insert(saved.clone());
    store.save_tasks(&book).unwrap();
    let (view, cx) = hosts_view(cx, dir.store());
    cx.update(|_, a| view.update(a, |v, cx| v.capture_batch_library(cx)));
    cx.run_until_parked();
    click(cx, "batch.library.edit.0");
    click(cx, "batch.templates");
    click(cx, "batch.templates.from_draft");
    click(cx, "batch.templates.save");
    let library = Library::load(dir.store().root()).unwrap();
    assert_eq!(library.entries().len(), 1);
    let definition = &library.entries()[0];
    assert_eq!(definition.name, "Two machines");
    assert_eq!(
        definition.steps[0],
        Step::Command {
            text: "echo {{literal}}".into(),
            parameters: false
        }
    );
    click(cx, "batch.templates.row.3");
    click(cx, "batch.templates.apply");
    cx.update(|_, app| {
        let panel = view.read(app).batch_panel();
        assert_eq!(panel.target_count(), 0);
        assert_eq!(panel.name().unwrap().read(app).text(), "Two machines");
        assert_eq!(panel.commands(app), ["echo {{literal}}", "date"]);
        assert!(!panel.has_active_run());
    });
    assert_eq!(store.load_tasks_upgrading().unwrap().tasks(), &[saved]);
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
    cx.simulate_resize(narrow_window());
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_capture_locale(Locale::Chinese, cx);
            v.set_theme_choice_for_test(theme::ThemeChoice::Dark, cx);
            v.set_zoom_for_test(theme::Zoom::Comfortable, cx);
        })
    });
    cx.run_until_parked();
    for selector in [
        "batch.history.problem_step.1",
        "batch.history.retry",
        "batch.history.clear_host",
    ] {
        assert_fits_inside(bounds_of(cx, selector), narrow_window(), selector);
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
        assert_fits_inside(chip, narrow_window(), id);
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
    for size in [narrow_window(), size(px(1120.), px(720.))] {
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
}
