//! Foreground confirmation is the only layer allowed to consume a decision.
//! Every example here uses in-memory workers and an isolated configuration.
use super::*;

fn start_upload(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, path: &str) {
    click(cx, "files.upload");
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.files_question_set_text_for_test(path);
            v.submit_files_change_for_test(cx);
        });
    });
    redraw(cx);
}

#[gpui::test]
fn close_question_rearms_cancel_for_each_session_and_ignores_held_keys(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let (_files, one) = open_transfers(cx, &view, first);
    start_upload(cx, &view, "C:/work/one.txt");
    let second = live_remote_second(cx, &view, first);
    let (_files, two) = open_transfers(cx, &view, second);
    start_upload(cx, &view, "C:/work/two.txt");
    let ask = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |v, cx| v.close_sessions(vec![first, second], cx));
        });
        redraw(cx);
    };
    ask(cx);
    tap(cx, "right");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
    });
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    redraw(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).closing_for_test()),
        Some(first)
    );
    tap(cx, "escape");
    assert!(cx.debug_bounds("session.close.question").is_none());
    assert!(one.cancels().is_empty() && two.cancels().is_empty());
    ask(cx);
    tap(cx, "tab");
    tap(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).closing_for_test()),
        Some(second)
    );
    assert_eq!(one.cancels(), vec![one.starts()[0].transfer]);
    tap(cx, "enter");
    assert_eq!(cx.update(|_, app| view.read(app).closing_for_test()), None);
    assert!(two.cancels().is_empty());
    assert_eq!(
        cx.update(|_, app| view.read(app).transfer_active_count(second)),
        1
    );
}

#[gpui::test]
fn finished_work_dismisses_only_its_own_question_and_does_not_reopen_it(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (_files, queue) = open_transfers(cx, &view, id);
    start_upload(cx, &view, "C:/work/one.txt");
    cx.update(|_, app| {
        view.update(app, |v, cx| v.request_close_session(id, cx));
    });
    redraw(cx);
    assert!(cx.debug_bounds("session.close.question").is_some());
    let heading = bounds_of(cx, "close.group.heading");
    assert!(
        heading.size.height < px(36.) && heading.size.width > px(72.),
        "the section heading fits one line: {heading:?}"
    );
    assert!(!request_real_close(cx, &view));
    redraw(cx);
    assert!(cx.debug_bounds("app.close.question").is_some());
    tap(cx, "enter");
    assert!(cx.debug_bounds("app.close.question").is_none());
    assert!(cx.debug_bounds("session.close.question").is_some());
    assert!(queue.cancels().is_empty());
    let transfer = queue.starts()[0].transfer;
    queue.push(shellune_core::TransferEvent::started(transfer));
    queue.push(shellune_core::TransferEvent {
        transfer,
        update: shellune_core::TransferUpdate::Completed { bytes: 59 },
    });
    pump_files(cx, &view);
    assert!(cx.debug_bounds("session.close.question").is_none());
    assert_eq!(cx.update(|_, app| view.read(app).closing_for_test()), None);
    start_upload(cx, &view, "C:/work/two.txt");
    assert!(cx.debug_bounds("session.close.question").is_none());
    assert_eq!(queue.starts().len(), 2);
    assert!(queue.cancels().is_empty());
}

#[gpui::test]
fn cancelling_quit_restores_the_unsaved_provider_field_and_its_caret(cx: &mut TestAppContext) {
    let dir = TempDir::new("close-with-provider");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Gateway"], "https://gateway.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.workspace");
    click(cx, "settings.ai.edit.0");
    press_key(cx, "secondary-a");
    type_here(cx, "New");
    assert!(
        !cx.update(|window, app| {
            view.update(app, |v, cx| v.on_app_should_terminate(window, cx))
        })
    );
    redraw(cx);
    assert!(cx.debug_bounds("app.close.provider").is_some());
    assert!(cx.debug_bounds("app.close.note").is_none());
    tap(cx, "right");
    tap(cx, "left");
    tap(cx, "space");
    redraw(cx);
    assert!(cx.debug_bounds("app.close.question").is_none());
    assert!(!cx.update(|_, app| view.read(app).terminate_pending_for_test()));
    type_here(cx, " name");
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_provider_editor_name_for_test(app))
            .as_deref(),
        Some("New name")
    );
    assert!(!cx.update(|_, app| view.read(app).ai_provider_leave_pending_for_test()));
}

#[gpui::test]
fn window_close_does_not_answer_the_external_mcp_form_under_the_question(cx: &mut TestAppContext) {
    let dir = TempDir::new("close-with-external-mcp");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    click(cx, "settings.category.external-mcp");
    click(cx, "settings.ext_mcp.add");
    type_here(cx, "Documentation");
    assert!(!request_real_close(cx, &view));
    redraw(cx);
    assert!(cx.debug_bounds("app.close.mcp").is_some());
    assert!(cx.debug_bounds("app.close.provider").is_none());
    tap(cx, "shift-tab");
    tap(cx, "escape");
    type_here(cx, " server");
    cx.update(|window, app| {
        let editor = view.read(app).ext_mcp_editor_for_test().unwrap();
        assert!(editor.name.read(app).focus_handle().is_focused(window));
        assert_eq!(editor.name.read(app).text(), "Documentation server");
    });
    assert!(
        !dir.path()
            .join(shellune_storage::MCP_CLIENTS_FILE_NAME)
            .exists()
    );
}

#[gpui::test]
fn every_selected_host_can_be_reviewed_without_unmounting_the_decisions(cx: &mut TestAppContext) {
    let dir = TempDir::new("review-selected-hosts");
    let book = seed(
        &dir.store(),
        (1..=250)
            .map(|n| {
                stored_host(
                    &format!("node-{n:03}"),
                    &format!("10.0.0.{n}"),
                    22,
                    "ops",
                    None,
                )
            })
            .collect(),
    );
    let (view, cx) = hosts_view(cx, dir.store());
    // Compare absolute positions after removing the modal's entrance offset.
    motion_to(&view, cx, Motion::Reduced);
    cx.update(|_, app| {
        view.update(app, |v, cx| {
            v.select_hosts_in_scope(book.hosts().iter().map(HostConfig::id).collect(), cx);
            v.ask_batch_delete_hosts(cx);
        })
    });
    redraw(cx);
    let keep = bounds_of(cx, "hosts.batch_confirm.cancel");
    let remove = bounds_of(cx, "hosts.batch_confirm.delete");
    assert!(cx.debug_bounds("hosts.batch_confirm.row.0").is_some());
    assert!(cx.debug_bounds("hosts.batch_confirm.row.249").is_none());
    let list = bounds_of(cx, "hosts.batch_confirm.list");
    tap(cx, "end");
    redraw(cx);
    assert!(list.contains(&bounds_of(cx, "hosts.batch_confirm.row.249").center()));
    assert!(cx.debug_bounds("hosts.batch_confirm.row.0").is_none());
    assert_eq!(keep, bounds_of(cx, "hosts.batch_confirm.cancel"));
    assert_eq!(remove, bounds_of(cx, "hosts.batch_confirm.delete"));
    tap(cx, "home");
    redraw(cx);
    assert!(list.contains(&bounds_of(cx, "hosts.batch_confirm.row.0").center()));
    tap(cx, "enter");
    assert!(cx.debug_bounds("hosts.batch_confirm").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().selected_count()),
        250
    );
    assert_eq!(dir.store().load().unwrap(), book);
}

#[gpui::test]
fn a_delete_question_only_accepts_a_deliberate_press_on_its_own_button(cx: &mut TestAppContext) {
    let dir = TempDir::new("review-one-host");
    let book = seed(
        &dir.store(),
        vec![stored_host("app", "10.0.0.1", 22, "ops", None)],
    );
    let (view, cx) = hosts_view(cx, dir.store());
    let ask = |cx: &mut VisualTestContext| {
        click(cx, "hosts.more.0");
        click(cx, "host.menu.delete");
        assert!(cx.debug_bounds("hosts.confirm.target").is_some());
    };
    ask(cx);
    tap(cx, "right");
    // Releasing a key held while a question appeared is never a decision.
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    redraw(cx);
    assert!(cx.debug_bounds("hosts.confirm").is_some());
    tap(cx, "escape");
    assert_eq!(dir.store().load().unwrap(), book);
    ask(cx);
    tap(cx, "enter");
    assert!(cx.debug_bounds("hosts.confirm").is_none());
    assert_eq!(dir.store().load().unwrap(), book);
    ask(cx);
    tap(cx, "tab");
    tap(cx, "space");
    assert!(dir.store().load().unwrap().hosts().is_empty());
    assert!(cx.update(|_, app| view.read(app).book().hosts().is_empty()));
}

#[gpui::test]
fn a_failed_batch_delete_keeps_the_reviewed_selection_for_retry(cx: &mut TestAppContext) {
    let dir = TempDir::new("review-delete-write-failure");
    let book = seed(
        &dir.store(),
        vec![
            stored_host("app", "10.0.0.1", 22, "ops", None),
            stored_host("db", "10.0.0.2", 22, "ops", None),
            stored_host("log", "10.0.0.3", 22, "ops", None),
        ],
    );
    let (view, cx) = hosts_view(cx, dir.store());
    click(cx, "hosts.select.0");
    click(cx, "hosts.select.1");
    let selected = cx.update(|_, app| view.read(app).hosts_state().selected().ids());
    assert_eq!(selected.len(), 2);
    click(cx, "hosts.select.delete");
    std::fs::remove_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path(), "not a directory").unwrap();
    click(cx, "hosts.batch_confirm.delete");
    cx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.book(), &book);
        assert!(v.hosts_state().message().unwrap().failed());
        assert_eq!(v.hosts_state().selected().ids(), selected);
    });
    std::fs::remove_file(dir.path()).unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    dir.store().save(&book).unwrap();
    click(cx, "hosts.select.delete");
    tap(cx, "right");
    tap(cx, "enter");
    let saved = dir.store().load().unwrap();
    assert_eq!(saved.hosts().len(), 1);
    assert!(!selected.contains(&saved.hosts()[0].id()));
}
