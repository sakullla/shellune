//! Closing sessions, windows and the application, and confirming a delete.

//! Foreground confirmation is the only layer allowed to consume a decision.
//! Every example here uses in-memory workers and an isolated configuration.
use super::*;

/// Asks the application-level handler a question the platform would ask (R9, R13).
///
/// The window is checked out for the duration of a `VisualTestContext` update, and the
/// application-level handlers have to see the real window, so they run through the app
/// and the applied handle is registered as the main one first.
fn ask_application<R>(cx: &mut TestAppContext, ask: impl FnOnce(&mut gpui::App) -> R) -> R {
    cx.update(|app| {
        let handle = app
            .windows()
            .first()
            .and_then(|handle| handle.downcast::<ShelluneView>())
            .expect("the test window shows the shell");
        crate::app::AppHub::register_window_for_test(app, handle);
        ask(app)
    })
}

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
async fn closing_the_application_lists_the_transfers_and_stopping_is_confirmed(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let (_files, first_transfers) = open_transfers(cx, &view, first);
    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/a.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();
    let first_task = first_transfers.starts()[0].transfer;

    let second = live_remote_second(cx, &view, first);
    let (_files, second_transfers) = open_transfers(cx, &view, second);
    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/b.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();
    let second_task = second_transfers.starts()[0].transfer;

    assert!(
        !request_real_close(cx, &view),
        "a window with running transfers does not close on the first request"
    );
    cx.run_until_parked();
    assert!(cx.update(|_window, app| view.read(app).closing_app_for_test()));
    assert!(cx.debug_bounds("app.close.question").is_some());
    assert!(cx.debug_bounds("app.close.task.0").is_some());
    assert!(cx.debug_bounds("app.close.task.1").is_some());
    let first_line = cx
        .update(|_window, app| view.read(app).interrupt_line_for_test(first_task))
        .expect("the first task is listed");
    let second_line = cx
        .update(|_window, app| view.read(app).interrupt_line_for_test(second_task))
        .expect("the second task is listed");
    assert!(first_line.contains("C:/work/a.txt"), "{first_line}");
    assert!(second_line.contains("C:/work/b.txt"), "{second_line}");
    assert!(
        first_transfers.cancels().is_empty() && second_transfers.cancels().is_empty(),
        "asking does not stop either transfer"
    );

    click(cx, "app.close.cancel");
    assert!(!cx.update(|_window, app| view.read(app).closing_app_for_test()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(first)),
        1
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(second)),
        1
    );

    assert!(!request_real_close(cx, &view));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("app.close.confirm").is_some(),
        "confirming is an explicit action"
    );
    // The confirmation removes the window, so the cancels are read from the
    // channels after it returns and the window is not drawn again.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.confirm_close_app_for_test(window, cx));
    });
    assert_eq!(first_transfers.cancels(), vec![first_task]);
    assert_eq!(second_transfers.cancels(), vec![second_task]);
}

#[gpui::test]
async fn a_termination_with_running_transfers_is_refused_then_allowed(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (_files, transfers) = open_transfers(cx, &view, id);

    // Nothing is running, so an ordinary quit is not slowed down by a question.
    assert!(
        ask_application(cx, crate::app::allow_termination),
        "a shell with no running work lets the application quit"
    );

    click(cx, "files.upload");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/c.txt");
            view.submit_files_change_for_test(cx);
        });
    });
    cx.run_until_parked();
    let task = transfers.starts()[0].transfer;

    // Cmd+Q arrives as a termination request, not as a window close.
    assert!(
        !ask_application(cx, crate::app::allow_termination),
        "a termination with a running transfer is refused"
    );
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).closing_app_for_test()),
        "the refusal asks the question instead of quitting"
    );
    assert!(
        cx.update(|_window, app| view.read(app).terminate_pending_for_test()),
        "the refusal is remembered, because the question is drawn in the window"
    );
    assert!(
        cx.update(|_window, app| view.read(app).open_sessions())
            .contains(&id),
        "the session survives the refused termination"
    );
    assert!(
        transfers.cancels().is_empty(),
        "asking does not stop the transfer"
    );

    click(cx, "app.close.cancel");
    assert!(!cx.update(|_window, app| view.read(app).closing_app_for_test()));
    assert!(
        !cx.update(|_window, app| view.read(app).terminate_pending_for_test()),
        "cancelling the question also forgets the refused termination"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(id)),
        1,
        "the cancelled question leaves the transfer running"
    );

    // A window the red button hid still has to show the question, or the quit looks
    // broken: the refusal reveals it instead of drawing into a hidden window.
    let hidden = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.on_window_should_close(Platform::MacOs, cx)
        })
    });
    assert!(!hidden, "the red button hides the window");
    assert!(cx.update(|_window, app| view.read(app).is_hidden_for_reopen()));
    assert!(
        !ask_application(cx, crate::app::allow_termination),
        "a Cmd+Q of a hidden window with a running transfer is refused"
    );
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).is_hidden_for_reopen()),
        "the window with the question is put back on screen"
    );
    assert!(
        cx.debug_bounds("app.close.question").is_some(),
        "the question is drawn where the user can answer it"
    );
    click(cx, "app.close.cancel");
    assert_eq!(
        cx.update(|_window, app| view.read(app).transfer_active_count(id)),
        1,
        "the second cancelled question leaves the transfer running"
    );

    // Asking again is refused again: the transfer is still there.
    assert!(
        !ask_application(cx, crate::app::allow_termination),
        "a third Cmd+Q asks the same question"
    );
    cx.run_until_parked();

    // Confirming stops the work and asks once more, which is now allowed.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.confirm_close_app_for_test(window, cx));
    });
    assert_eq!(transfers.cancels(), vec![task]);
    assert!(
        cx.update(|_window, app| view.read(app).app_close_confirmed_for_test()),
        "the answer is remembered for the termination that follows"
    );
    assert!(
        !cx.update(|_window, app| view.read(app).terminate_pending_for_test()),
        "the request is not left waiting once it was answered"
    );
    assert!(
        ask_application(cx, crate::app::allow_termination),
        "the termination asked after the confirmation really ends the application"
    );
}

#[gpui::test]
async fn t7_a3_confirm_close_app_and_close_all_sessions_preserve_all_window_tabs_on_quit(
    cx: &mut TestAppContext,
) {
    use shellune_core::SavedWindowBounds;

    let dir = TempDir::new("t7-a3-confirm-close-quit");
    seed(
        &dir.store(),
        vec![stored_host("busy-node", "10.88.0.1", 22, "ops", None)],
    );
    let secrets: Arc<dyn shellune_storage::SecretStore> =
        Arc::new(shellune_storage::MemorySecrets::new());

    let handle1 = cx.add_window(|_window, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            secrets.clone(),
        )
    });
    let mut vcx1 = gpui::VisualTestContext::from_window(handle1.into(), cx);
    vcx1.simulate_resize(design_window());
    vcx1.run_until_parked();
    let view1 = handle1.root(&mut vcx1).expect("view1");
    let win1_id = vcx1
        .update(|_window, app| view1.read(app).window_id_for_test())
        .expect("win1 id");

    let b1 = SavedWindowBounds::new(80, 90, 960, 640, false).expect("b1");
    let b2 = SavedWindowBounds::new(1080, 90, 920, 620, false).expect("b2");
    vcx1.update(|window, app| {
        view1.update(app, |view, cx| {
            let _ = view.attach_local_session_for_test(b"w1-keep-on-quit", Some(window), cx);
            view.set_window_bounds_for_test(b1, cx);
            view.open_new_window(cx);
        });
    });
    vcx1.run_until_parked();

    let (_, _, handle2) = vcx1.update(|_window, app| {
        crate::app::AppHub::sibling_windows(Some(win1_id), &dir.path(), app)[0]
    });
    let mut vcx2 = gpui::VisualTestContext::from_window(handle2.into(), cx);
    vcx2.simulate_resize(design_window());
    vcx2.run_until_parked();
    let view2 = handle2.root(&mut vcx2).expect("view2");

    // Window 2 opens a live remote session with an active transfer and checkpoints its layout.
    let s2 = live_remote(&mut vcx2, &view2);
    let (_files2, _transfers2) = open_transfers(&mut vcx2, &view2, s2);
    click(&mut vcx2, "files.upload");
    vcx2.update(|_window, app| {
        view2.update(app, |view, cx| {
            view.files_question_set_text_for_test("C:/work/confirm-quit.bin");
            view.submit_files_change_for_test(cx);
            view.set_window_bounds_for_test(b2, cx);
        });
    });
    vcx2.run_until_parked();

    // Quit is refused because Window 2 has an active transfer.
    assert!(!cx.update(crate::app::allow_termination));
    vcx2.run_until_parked();
    assert!(vcx2.update(|_window, app| view2.read(app).closing_app_for_test()));

    // Simulate `confirm_close_app`: Window 2 calls `close_all_sessions` (which turns
    // `layout_persist = false` and empties its live tabs) before `cx.quit()` fires `begin_app_quit`.
    vcx2.update(|_window, app| {
        view2.update(app, |view, cx| view.close_all_sessions(cx));
    });
    vcx2.run_until_parked();
    assert_eq!(
        vcx2.update(|_window, app| view2.read(app).workspace().layout().tabs().len()),
        0,
        "close_all_sessions cleared Window 2's live tabs"
    );

    // Fire `begin_app_quit` and tear down both windows.
    cx.update(crate::app::AppHub::begin_app_quit);
    vcx1.update(|window, _app| window.remove_window());
    vcx2.run_until_parked();
    vcx2.update(|window, _app| window.remove_window());
    cx.run_until_parked();

    let saved = shellune_storage::WorkspaceStore::at(dir.path())
        .load()
        .expect("workspace.json preserved after confirmed multi-window quit");
    assert_eq!(
        saved.windows().len(),
        2,
        "both windows must remain in workspace.json after confirm_close_app + begin_app_quit"
    );
    assert_eq!(saved.windows()[0].bounds(), Some(b1));
    assert_eq!(saved.windows()[1].bounds(), Some(b2));
    assert_eq!(
        saved.windows()[0].tabs().len(),
        1,
        "Window 1's tab survives confirmed quit"
    );
    assert_eq!(
        saved.windows()[1].tabs().len(),
        1,
        "Window 2's previously published tab must NOT be overwritten with an empty workspace after close_all_sessions"
    );
}
