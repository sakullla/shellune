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
