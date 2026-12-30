//! A lost connection: what comes back, in which tab, and what is never sent twice.

use super::*;

/// One remote tab that connected through the form and then lost its server.
///
/// The host signs in with a remembered password on a port nothing serves: every dial
/// after the first is the real one-click dial a saved host gets, through
/// `connect_remote`'s chain, `dial_chain` and `session_for_form`, and the poll loop
/// that would read the refusal never runs. The first connection is scripted because
/// nothing could answer a real one; the password is remembered only after it.
fn lost_remote_tab<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    x11: X11Forwarding,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    let (view, cx, id, remember) = connected_remote_tab(cx, dir, x11, Vec::new());
    lose_remote_session(&view, cx, id);
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![id]
    );
    remember();
    (view, cx, id)
}

/// The remote sessions the window knows, whether or not they have a tab.
fn remote_session_ids(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Vec<SessionId> {
    cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .sessions()
            .items()
            .iter()
            .filter(|session| session.kind().is_remote())
            .map(|session| session.id())
            .collect()
    })
}

/// Asserts that the session is dialling again as its `generation`th attempt, in the
/// one tab it always had.
fn assert_redialled_in_place(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    id: SessionId,
    generation: u32,
    how: &str,
) {
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![id],
        "{how}: the tab keeps its place and no second tab is opened"
    );
    assert_eq!(
        remote_session_ids(view, cx),
        vec![id],
        "{how}: no second session record was made"
    );
    assert_eq!(
        session_state(cx, view, id),
        Some(SessionState::Connecting),
        "{how}: the original session is the one connecting"
    );
    assert_eq!(
        cx.update(|_window, app| view
            .read(app)
            .workspace()
            .session(id)
            .map(|session| session.generation())),
        Some(generation),
        "{how}: the record moved on exactly once"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).attempt_generation_for_test(id)),
        Some(generation),
        "{how}: an attempt was dialled for that generation"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        1,
        "{how}: exactly one attempt is running"
    );
}

/// Ends the running attempt of `id` the way a refusing server does.
fn refuse_attempt(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.fail_attempt_for_test(
                id,
                shellune_ssh::ConnectError::Refused {
                    target: "127.0.0.1:1".to_owned(),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
}

/// The reconnect shortcut of this platform, as the window binds it by default.
fn reconnect_keystroke() -> String {
    Keymap::defaults(Platform::current())
        .keystroke("session.reconnect")
        .expect("the reconnect has a default shortcut")
        .to_owned()
}

fn assert_pointer_target(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = bounds_of(cx, selector);
    assert!(
        bounds.size.width >= px(24.0) && bounds.size.height >= px(24.0),
        "{selector} is a pointer target smaller than 24x24: {bounds:?}"
    );
}

/// A book holding one saved record of another protocol, as a previous run left it.
fn seed_connections(store: &HostStore, records: Vec<shellune_core::ConnectionRecord>) {
    let mut book = HostBook::new();
    for record in records {
        book.insert_connection(record)
            .expect("the connection is inserted");
    }
    store.save(&book).expect("the book saves");
}

/// Keep this attempt pending while the test clock also drives transport polling.
fn hold_reconnect(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.install_scripted_session(id, shellune_ssh::ScriptedSession::new(), cx)
        })
    });
}

fn wait_for_loading_card(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(crate::app::CONNECT_STATE_FLOOR);
    cx.run_until_parked();
}

/// Polls the pane until what was pushed has really arrived.
///
/// The session reads and writes on its own threads, so a byte handed to the device and
/// a byte written to it are both asynchronous: a single poll would assert on the state
/// of a race rather than on the rule.
fn pump_serial_until(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    id: SessionId,
    mut done: impl FnMut(&TerminalPane) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        pump_serial(view, cx, id);
        let reached = cx.update(|_window, app| {
            view.read(app)
                .pane_of(id)
                .is_some_and(|pane| done(pane.read(app)))
        });
        if reached || std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Applies whatever the device has sent since the last poll, the way the poll does.
fn pump_serial(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|_window, cx| {
        view.update(cx, |view, cx| {
            if let Some(pane) = view.pane_of(id).cloned() {
                pane.update(cx, |pane, cx| {
                    pane.pump_once(cx);
                });
            }
        });
    });
    cx.run_until_parked();
}

/// One in-memory port driven as a real session, with the bounds a test needs.
///
/// The session is the crate's own - reader thread, writer thread, bounded queue and
/// close - over the in-memory FakePort; this machine has no serial device and no virtual
/// pair, so a fake is the only way to move bytes, and nothing here is evidence about a
/// UART, a driver or a cable.
fn scripted_serial_port(
    device: &str,
    spec: shellune_serial::testing::FakeSpec,
    close_timeout: std::time::Duration,
) -> (SerialLink, Arc<FakePort>) {
    let port = shellune_serial::testing::fake(device, spec);
    let limits = shellune_serial::SessionLimits {
        close_timeout,
        ..shellune_serial::SessionLimits::default()
    };
    let session = shellune_serial::testing::session_over_with(
        Arc::clone(&port),
        shellune_serial::SerialConfig::default(),
        limits,
    );
    (SerialLink::holding(session), port)
}

/// A link whose device reports a read failure, as an unplugged adapter does.
fn unplugged_serial(device: &str) -> (SerialLink, Arc<FakePort>) {
    let spec = shellune_serial::testing::FakeSpec::new().failing_reads(
        shellune_serial::SerialError::new(shellune_serial::SerialCause::Disconnected)
            .at(device)
            .with_detail("the device was removed"),
    );
    scripted_serial_port(device, spec, std::time::Duration::from_secs(2))
}

/// Whether the banner of `id` is on screen, as the window decides it.
fn banner_shown(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, id: SessionId) -> bool {
    cx.update(|_window, app| view.read(app).banner_shown_for_test(id, app))
}

/// Polls every Telnet attempt of the window until `session` has a terminal, and
/// returns it.
fn telnet_pane_for(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> Entity<TerminalPane> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.update(|_window, app| {
            view.update(app, |view, cx| view.poll_telnet_for_test(cx));
        });
        cx.run_until_parked();
        if let Some(pane) = cx.update(|_window, app| view.read(app).pane_of(session).cloned()) {
            return pane;
        }
        let state = cx.update(|_window, app| {
            view.read(app)
                .workspace()
                .session(session)
                .map(|session| session.state().clone())
        });
        assert!(
            std::time::Instant::now() < deadline,
            "the Telnet session never got a terminal; it is {state:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Pumps a pane until its screen shows `text`, and returns the screen.
fn telnet_screen_until(
    cx: &mut VisualTestContext,
    pane: &Entity<TerminalPane>,
    text: &str,
) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.pump_once(cx);
            });
        });
        cx.run_until_parked();
        let screen = cx.update(|_window, app| pane.read(app).visible_text().join("\n"));
        if screen.contains(text) {
            return screen;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the Telnet screen never showed {text:?}; it shows {screen:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The one Telnet session of a window.
fn telnet_session(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<SessionId> {
    cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .sessions()
            .items()
            .iter()
            .rev()
            .find(|session| matches!(session.kind(), SessionKind::Telnet { .. }))
            .map(Session::id)
    })
}

#[gpui::test]
async fn a_remote_reconnect_with_a_saved_password_dials_again_in_its_own_tab(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("reconnect-in-place");
    let (view, cx, id) = lost_remote_tab(cx, &dir, X11Forwarding::Off);
    go(cx, GoToLocalShells);

    // The palette offers the reconnect of the pane on screen, with its shortcut.
    cx.update(|_window, app| {
        let view = view.read(app);
        assert_eq!(view.reconnect_candidate(), Some(id));
        assert!(
            view.palette_shortcut(copy::ENGLISH.session_reconnect)
                .is_some(),
            "the palette lists the reconnect with the key that does it"
        );
    });

    // The tab menu offers it too, and that is the press this test makes.
    right_click(cx, "session.tab.0");
    assert!(
        cx.debug_bounds("tab.menu.reconnect").is_some(),
        "an ended session's tab menu offers the reconnect"
    );
    click(cx, "tab.menu.reconnect");
    assert_redialled_in_place(&view, cx, id, 1, "the tab menu");
    assert!(
        cx.update(|_window, app| view
            .read(app)
            .remote_state()
            .is_some_and(|panel| matches!(panel.status(), RemoteStatus::Connecting))),
        "the form says it is connecting"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).reconnect_candidate()),
        None,
        "a session that is connecting is not offered another reconnect"
    );

    // The server refuses: the same tab says so and can be tried again.
    refuse_attempt(&view, cx, id);
    assert!(matches!(
        session_state(cx, &view, id),
        Some(SessionState::Failed(_))
    ));
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![id],
        "a failed reconnect keeps its tab"
    );

    // The form's own retry dials in the same tab as well. A refused dial is a reach
    // failure, so the sign-in fields are folded until the user asks for them; the
    // password is typed into the field that is really on screen.
    click(cx, "remote.edit_auth");
    type_into(cx, "remote.password", "hunter2-secret");
    click(cx, "remote.retry");
    assert_redialled_in_place(&view, cx, id, 2, "the form's retry");

    // And so does the shortcut, once that attempt failed too.
    refuse_attempt(&view, cx, id);
    cx.simulate_keystrokes(&reconnect_keystroke());
    cx.run_until_parked();
    assert_redialled_in_place(&view, cx, id, 3, "the shortcut");
}

/// A remote reconnect that asks nothing runs under a banner over the last screen: a
/// bar that says it is working and Cancel. Cancel goes back to that screen and the
/// reason it ended; a reconnect that connects replaces the screen (ADR-6).
#[gpui::test]
async fn a_reconnect_runs_under_a_banner_over_the_last_screen_and_can_be_cancelled(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("banner-reconnect");
    let (view, cx, id, remember) = connected_remote_tab(cx, &dir, X11Forwarding::Off, Vec::new());
    while cx.update(|_window, app| view.read(app).workspace().motion()) != Motion::Reduced {
        cx.update(|_window, app| view.update(app, |view, cx| view.cycle_motion(cx)));
        cx.run_until_parked();
    }
    lose_remote_session(&view, cx, id);
    remember();
    click(cx, "terminal.failure.next");
    assert_eq!(session_state(cx, &view, id), Some(SessionState::Connecting));
    assert!(cx.update(|_window, app| view.read(app).pane_of(id).is_none()));
    assert!(!banner_shown(cx, &view, id));
    hold_reconnect(&view, cx, id);
    wait_for_loading_card(cx);
    assert!(banner_shown(cx, &view, id), "the reconnect has its banner");
    let banner = bounds_of(cx, "terminal.reconnecting");
    let grid = bounds_of(cx, "terminal.viewport");
    assert!(
        banner.bottom() <= grid.top() + px(0.5),
        "the last screen is under the banner: {banner:?} over {grid:?}"
    );
    assert!(
        cx.debug_bounds("progress.still").is_some(),
        "the banner says it is working (still under reduced motion)"
    );
    assert_pointer_target(cx, "terminal.reconnecting.cancel");

    click(cx, "terminal.reconnecting.cancel");
    assert!(
        matches!(
            session_state(cx, &view, id),
            Some(SessionState::Failed(_) | SessionState::Disconnected(_))
        ),
        "cancel ends the attempt and the session states why it ended again"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).pending_attempt_count()),
        0,
        "nothing is dialling any more"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs()),
        vec![id]
    );
    assert!(banner_shown(cx, &view, id));
    redraw(cx);
    let banner = bounds_of(cx, "terminal.failure");
    let grid = bounds_of(cx, "terminal.viewport");
    assert!(
        banner.bottom() <= grid.top() + px(0.5),
        "the last screen is back"
    );

    // Reconnect again, and let it connect: the new terminal takes the screen's place.
    click(cx, "terminal.failure.next");
    assert_eq!(session_state(cx, &view, id), Some(SessionState::Connecting));
    accept_attempt(&view, cx, id);
    assert_eq!(session_state(cx, &view, id), Some(SessionState::Connected));
    assert!(cx.update(|_window, app| view.read(app).pane_of(id).is_some()));
    assert!(!banner_shown(cx, &view, id), "a live session has no banner");
    assert!(
        !cx.update(|_window, app| view.read(app).keeps_reconnect_screen_for_test(id)),
        "the kept screen is forgotten once the new terminal is there"
    );
}

#[gpui::test]
async fn t6_auto_reconnect_backoff_controls_and_hard_no_retry_guards(cx: &mut TestAppContext) {
    // Unit verify hard no-retry guard matrix first.
    assert!(
        crate::app::view::auto_reconnect_blocked(
            &SessionFailure::HostIdentityChanged {
                algorithm: "ssh-ed25519".to_owned(),
                stored: "SHA256:old".to_owned(),
                presented: "SHA256:new".to_owned(),
            },
            false,
            false,
        ),
        "HostIdentityChanged must NEVER auto-reconnect"
    );
    assert!(
        crate::app::view::auto_reconnect_blocked(&SessionFailure::HostKeyRejected, false, false),
        "HostKeyRejected must NEVER auto-reconnect"
    );
    assert!(
        crate::app::view::auto_reconnect_blocked(
            &SessionFailure::AuthenticationFailed,
            false,
            false,
        ),
        "AuthenticationFailed must NEVER auto-reconnect"
    );
    assert!(
        crate::app::view::auto_reconnect_blocked(&SessionFailure::ConnectionLost, true, false),
        "Locked Vault must NEVER auto-reconnect"
    );
    assert!(
        crate::app::view::auto_reconnect_blocked(&SessionFailure::ConnectionLost, false, true),
        "Manual disconnect must NEVER auto-reconnect"
    );
    assert!(
        !crate::app::view::auto_reconnect_blocked(&SessionFailure::ConnectionLost, false, false),
        "Transient ConnectionLost is eligible for auto-reconnect when unlocked and not manual"
    );

    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);

    // Enable global auto-reconnect.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_auto_reconnect_for_test(
                shellune_core::AutoReconnectConfig {
                    enabled: true,
                    max_attempts: 4,
                    initial_delay_secs: 3,
                    max_delay_secs: 30,
                },
                cx,
            );
        });
    });
    cx.run_until_parked();

    // Hard guard: HostIdentityChanged must NOT schedule auto-reconnect.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.simulate_remote_drop_for_test(
                id,
                SessionFailure::HostIdentityChanged {
                    algorithm: "ssh-ed25519".to_owned(),
                    stored: "SHA256:old".to_owned(),
                    presented: "SHA256:new".to_owned(),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(id)),
        None,
        "HostIdentityChanged never schedules auto-reconnect"
    );

    // Hard guard: AuthenticationFailed must NOT schedule auto-reconnect.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.simulate_remote_drop_for_test(id, SessionFailure::AuthenticationFailed, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(id)),
        None,
        "AuthenticationFailed never schedules auto-reconnect"
    );

    // Transient ConnectionLost schedules attempt 1/4 with initial delay 3s and renders countdown banner.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.simulate_remote_drop_for_test(id, SessionFailure::ConnectionLost, cx);
        });
    });
    cx.run_until_parked();
    let state = cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(id));
    assert_eq!(state, Some((1, 4, 3, true)));
    assert!(
        cx.debug_bounds("terminal.auto_reconnect.retry_now")
            .is_some()
            && cx.debug_bounds("terminal.auto_reconnect.cancel").is_some()
            && cx.debug_bounds("terminal.failure").is_none(),
        "countdown banner exposes Retry now and Cancel without stacking a duplicate failure banner"
    );

    // Cancelling stops the loop and marks manual disconnect so subsequent drops don't loop.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.cancel_auto_reconnect_for_test(id, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(id)),
        None
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.mark_manual_disconnect_for_test(id);
            view.simulate_remote_drop_for_test(id, SessionFailure::ConnectionLost, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(id)),
        None,
        "manual disconnect blocks automatic retry scheduling"
    );
}

#[gpui::test]
async fn a_serial_session_reconnects_in_its_own_tab_without_replaying_the_old_queue(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("serial-reconnect");
    // The record is really saved, because the reconnect reads it back from the book the
    // way the application does: a session that is reopened is the one the user saved.
    let record = serial_record("console", "COM3");
    let mut book = HostBook::new();
    book.insert_connection(record.clone())
        .expect("the serial record is saved");
    let store = dir.store();
    store.save(&book).expect("the book saves");
    let (view, cx) = cx
        .add_window_view(move |_window, cx| ShelluneView::with_store(cx, Workspace::new(), store));
    cx.run_until_parked();

    let (old_link, old_device) = unplugged_serial("COM3");
    let id = cx.update(|_window, cx| {
        view.update(cx, |view, cx| {
            view.attach_scripted_serial_for_test(
                &record,
                old_link,
                "COM3",
                "115200 8N1, none flow control",
                false,
                cx,
            )
        })
    });
    cx.run_until_parked();
    // The device goes away, which is what the reconnect entry answers.
    pump_serial_until(&view, cx, id, |pane| !pane.state().accepts_input());
    cx.run_until_parked();
    assert!(
        matches!(
            session_state(cx, &view, id),
            Some(SessionState::Disconnected(_))
        ),
        "the session ended before it is reopened"
    );
    let (old_pane, old_tag, name, kind, tabs) = cx.update(|_window, app| {
        let view = view.read(app);
        let pane = view.pane_of(id).expect("the pane is there").clone();
        let session = view.workspace().session(id).expect("the session is listed");
        (
            pane.clone(),
            pane.read(app).tag(),
            session.title().to_owned(),
            session.kind().clone(),
            view.open_sessions(),
        )
    });
    assert_eq!(tabs, vec![id], "one tab was open before the reconnect");

    // The device the record names is the in-memory pair here; the port of the previous
    // attempt is gone, and the queue it still held went with it.
    let (new_link, new_device, _new_peer) = scripted_serial();
    cx.update(|_window, cx| {
        view.update(cx, |view, _cx| {
            view.queue_scripted_serial_for_test("COM3", new_link);
        });
    });
    cx.update(|_window, cx| {
        view.update(cx, |view, cx| view.reconnect_session(id, cx));
    });
    cx.run_until_parked();

    let (new_pane, state, generation, device, tabs, kind_after, name_after) =
        cx.update(|_window, app| {
            let view = view.read(app);
            let pane = view
                .pane_of(id)
                .expect("the reconnected pane is there")
                .clone();
            let session = view.workspace().session(id).expect("the session is listed");
            let device = pane
                .read(app)
                .serial()
                .map(|serial| serial.device().to_owned());
            (
                pane.clone(),
                session.state().clone(),
                session.generation(),
                device,
                view.open_sessions(),
                session.kind().clone(),
                session.title().to_owned(),
            )
        });
    assert_ne!(
        new_pane.entity_id(),
        old_pane.entity_id(),
        "a reconnect is a new pane, not the old one restarted"
    );
    assert_eq!(tabs, vec![id], "the tab, its identity and its place stay");
    assert_eq!(
        (&kind_after, name_after.as_str()),
        (&kind, name.as_str()),
        "the session is still the same serial connection, named the same"
    );
    assert_eq!(
        state,
        SessionState::Connected,
        "the new attempt really opened a device"
    );
    assert_eq!(
        generation, 1,
        "the reconnect is another generation, so a late event can be told apart"
    );
    assert_eq!(
        device.as_deref(),
        Some("COM3"),
        "the device is the one the record names, never a similar port that happens to be attached"
    );
    assert!(
        old_device.written().is_empty(),
        "the port of the previous attempt received nothing that could be replayed: {:?}",
        old_device.written()
    );
    assert!(
        new_device.written().is_empty()
            && cx.update(|_window, app| new_pane.read(app).sent().is_empty()),
        "nothing typed into the lost session is sent again: {:?}",
        new_device.written()
    );

    // An event that still carries the previous generation is refused instead of being
    // drawn into the terminal that replaced it.
    let accepted = cx.update(|_window, app| {
        new_pane.update(app, |pane, cx| {
            pane.adopt_events(
                old_tag,
                vec![SourceEvent::Data(b"stale-from-the-old-port\r\n".to_vec())],
                cx,
            )
        })
    });
    assert!(
        !accepted,
        "an event of the previous attempt must be refused"
    );
    let screen = cx.update(|_window, app| new_pane.read(app).visible_text().join("\n"));
    assert!(
        !screen.contains("stale-from-the-old-port"),
        "the old port's output reached the new terminal: {screen:?}"
    );

    // The reconnected device really is the one driving the tab.
    new_device.push_from_device(b"alive\r\n");
    pump_serial_until(&view, cx, id, |pane| {
        pane.visible_text().iter().any(|row| row.contains("alive"))
    });
    let screen = cx.update(|_window, app| new_pane.read(app).visible_text().join("\n"));
    assert!(
        screen.contains("alive"),
        "the reconnected device reaches the tab: {screen:?}"
    );
}

/// The first connection to a Telnet host asks once whether to go on without
/// encryption; the answer is kept. The session then runs in an ordinary terminal: the
/// log records it, a resize reaches the device as NAWS, the bar keeps saying it is
/// unencrypted, nothing offers files, forwarding or X11, and a lost session
/// reconnects (R6).
#[gpui::test]
async fn a_telnet_host_asks_once_then_runs_a_logged_resized_reconnectable_terminal(
    cx: &mut TestAppContext,
) {
    use shellune_telnet::testserver::{self, TestServer};

    let mut server = TestServer::start().expect("the Telnet test server starts");
    let dir = TempDir::new("telnet-session");
    let mut record = shellune_core::TelnetConfig::new("switch", server.host()).expect("telnet");
    record.set_port(u32::from(server.port())).expect("port");
    record.set_auto_reconnect(Some(shellune_core::AutoReconnectConfig {
        enabled: true,
        ..shellune_core::AutoReconnectConfig::default()
    }));
    let id = record.id();
    seed_connections(
        &dir.store(),
        vec![shellune_core::ConnectionRecord::Telnet(record)],
    );
    let (view, cx) = hosts_view(cx, dir.store());

    // The first connection asks, and nothing is dialled until it is answered.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.connect_saved_connection(id, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        Some(id)
    );
    assert!(cx.debug_bounds("telnet.confirm").is_some());
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().sessions().count()),
        0,
        "nothing starts before the answer"
    );
    click(cx, "telnet.confirm.cancel");
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        None
    );
    assert_eq!(server.observed().connections, 0, "a cancel dials nothing");

    cx.update(|_window, app| {
        view.update(app, |view, cx| view.connect_saved_connection(id, cx));
    });
    cx.run_until_parked();
    click(cx, "telnet.confirm.connect");
    match dir.store().load().expect("the file loads").connection(id) {
        Some(shellune_core::ConnectionRecord::Telnet(config)) => {
            assert!(
                config.plaintext_confirmed(),
                "the answer is kept on the record"
            );
        }
        other => panic!("the record is still a Telnet one, got {other:?}"),
    }
    let session = telnet_session(cx, &view).expect("a Telnet session is registered");
    let pane = telnet_pane_for(cx, &view, session);
    telnet_screen_until(cx, &pane, "login:");
    assert!(
        matches!(
            cx.update(|_window, app| view
                .read(app)
                .workspace()
                .session(session)
                .map(|session| session.state().clone())),
            Some(SessionState::Connected)
        ),
        "the session is connected"
    );
    assert!(
        cx.debug_bounds("session.telnet.unencrypted").is_some(),
        "the bar says the session is not encrypted"
    );
    // A Telnet session is a terminal and nothing more.
    let caps = cx.update(|_window, app| view.read(app).workspace().capabilities(session));
    assert!(caps.allows(Capability::Terminal));
    for missing in [Capability::Files, Capability::Forwarding, Capability::X11] {
        assert!(!caps.allows(missing), "Telnet offers no {missing:?}");
    }

    // The session log records what the device printed.
    let log_path = dir.path().join("telnet.log");
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.start_log(&log_path, shellune_terminal::LogFormat::Plain, cx)
                .expect("the log starts");
        });
    });
    type_into_pane(cx, &pane, &format!("{}\r", testserver::USER));
    telnet_screen_until(cx, &pane, "Password:");
    type_into_pane(cx, &pane, &format!("{}\r", testserver::PASSWORD));
    telnet_screen_until(cx, &pane, testserver::WELCOME);
    type_into_pane(cx, &pane, "hello-telnet\r");
    telnet_screen_until(cx, &pane, "you typed: hello-telnet");
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            let _ = pane.stop_log(cx);
        });
    });
    let logged = std::fs::read_to_string(&log_path).expect("the log was written");
    assert!(
        logged.contains("you typed: hello-telnet"),
        "the log has the session's output: {logged:?}"
    );
    assert!(
        !logged.contains(testserver::PASSWORD),
        "the password the device did not echo is not in the log"
    );

    // A resize reaches the device as NAWS, with the grid the pane measured.
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.pump_once(cx);
        });
    });
    let grid = cx.update(|_window, app| pane.read(app).grid());
    let expected = (
        u16::try_from(grid.cols).expect("cols"),
        u16::try_from(grid.rows).expect("rows"),
    );
    assert!(
        server.wait_until(std::time::Duration::from_secs(10), |observed| {
            observed.window_size() == Some(expected)
        }),
        "the device was told the new size {expected:?}, saw {:?}",
        server.observed().window_sizes
    );

    // A lost session schedules its reconnect, and the reconnect dials again in the
    // same tab.
    let tag = cx.update(|_window, app| pane.read(app).tag());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.adopt_events(
                tag,
                vec![SourceEvent::Lost("connection reset by peer".to_owned())],
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).auto_reconnect_state_for_test(session))
            .is_some(),
        "the record's automatic reconnect is scheduled"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.reconnect_session(session, cx));
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).telnet_attempt_pending_for_test(session)),
        "the reconnect dials again"
    );
    let again = telnet_pane_for(cx, &view, session);
    assert_ne!(again.entity_id(), pane.entity_id(), "a new terminal");
    telnet_screen_until(cx, &again, "login:");
    assert!(server.observed().connections >= 2);
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        None,
        "the question is not asked again"
    );
    server.stop();
}
