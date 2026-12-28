//! Remote desktops, over a scripted link.

use super::*;

/// The saved record of an RDP host that refuses any certificate it cannot trust.
fn desktop_record_rejecting_certificates(name: &str) -> shellune_core::ConnectionRecord {
    let mut config = shellune_core::RdpConfig::new(name, "rdp.example.com", Some("desk"))
        .expect("a valid RDP record");
    config.set_certificate(shellune_core::RdpCertificatePolicy::Reject);
    shellune_core::ConnectionRecord::Rdp(config)
}

/// Applies whatever the scripted link has queued, the way the poll does.
fn pump_desktop(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|_window, cx| {
        view.update(cx, |view, cx| {
            if let Some(pane) = view.desktop_of(id).cloned() {
                pane.update(cx, |pane, cx| {
                    pane.pump_once(cx);
                });
            }
        });
    });
    cx.run_until_parked();
}

/// Gives the desktop pane the keyboard without clicking it.
fn focus_desktop(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    let handle = cx.update(|_window, app| {
        view.read(app)
            .desktop_of(id)
            .expect("the surface is mounted")
            .read(app)
            .focus_handle()
            .clone()
    });
    cx.update(|window, _app| window.focus(&handle));
    cx.run_until_parked();
}

/// A saved RDP connection, with the clipboard on or off.
fn rdp_record_sharing(name: &str, clipboard: bool) -> shellune_core::ConnectionRecord {
    let mut config = shellune_core::RdpConfig::new(name, "rdp.example.com", Some("desk"))
        .expect("a valid RDP record");
    config.set_clipboard(clipboard);
    shellune_core::ConnectionRecord::Rdp(config)
}

/// Releases a key the way the window reports it.
fn release_key(cx: &mut VisualTestContext, keystroke: &str) {
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(keystroke).expect("a keystroke"),
    });
}

/// Gives the desktop pane the keyboard and draws the frame that reports it, which is
/// when the window tells the pane it took the keyboard.
///
/// The window is made the active one first: a test window starts inactive, and an
/// inactive window reports no focus to anything in it.
fn focus_desktop_drawn(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: SessionId) {
    cx.update(|window, _app| window.activate_window());
    cx.run_until_parked();
    focus_desktop(view, cx, id);
    redraw(cx);
    cx.run_until_parked();
}

/// Takes the keyboard away from everything and draws the frame that reports it.
fn blur_drawn(cx: &mut VisualTestContext) {
    cx.update(|window, _app| window.blur());
    redraw(cx);
    cx.run_until_parked();
}

#[gpui::test]
async fn a_desktop_authentication_challenge_opens_a_masked_password_form(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
    let (link, _) = ScriptedLink::new(vec![LinkEvent::State {
        state: LinkState::Failed(LinkFailure::CredentialsRequired),
        failure: LinkFailure::CredentialsRequired,
        detail: 0,
        reason: String::new(),
    }]);
    let id = mount_scripted_desktop(&view, cx, &desktop_record("login"), link);
    redraw(cx);
    for (w, h) in [(1120., 720.), (380., 540.)] {
        cx.simulate_resize(gpui::size(px(w), px(h)));
        cx.run_until_parked();
        redraw(cx);
        let card = bounds_of(cx, "desktop.signin.card");
        let pane = bounds_of(cx, "desktop.signin");
        assert!(
            card.size.width >= px(300.) && card.size.width <= px(442.),
            "card {card:?}, pane {pane:?}"
        );
        assert!(
            card.size.height < pane.size.height
                && (card.center().y - pane.center().y).abs() < px(2.),
            "card {card:?}, pane {pane:?}"
        );
        assert!(bounds_of(cx, "desktop.signin.password").size.width > card.size.width - px(60.));
    }
    assert!(cx.debug_bounds("desktop.signin.password").is_some());
    assert!(cx.debug_bounds("desktop.signin.user").is_some());
    assert!(cx.update(|_, app| {
        let phase = view.read(app).desktop_of(id).unwrap().read(app).phase();
        phase.wants_poll() && !phase.accepts_input()
    }));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|_, app| {
        view.read(app)
            .desktop_of(id)
            .unwrap()
            .read(app)
            .phase()
            .failure()
            .is_some()
    }));
}

#[gpui::test]
async fn r5_single_feedback_reconnect_keeps_frame_blocks_input_and_sanitizes_secrets(
    cx: &mut TestAppContext,
) {
    // 1. Diagnostic sanitization covers password=, pwd=, passwd=, token=.
    let raw = "auth failed password=SuperSecret99 pwd=AnotherPass passwd=ThirdPass token=Tok123";
    let clean = sanitize_diagnostic(raw);
    for secret in ["SuperSecret99", "AnotherPass", "ThirdPass", "Tok123"] {
        assert!(
            !clean.contains(secret),
            "sanitize_diagnostic must strip {secret}: {clean}"
        );
    }

    // 2. Live desktop fails: last picture remains visible, single banner shown, no plaintext secret.
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.simulate_resize(design_window());
    let (link, log) = ScriptedLink::new(live_desktop_events());
    let feed = link.feed();
    let id = mount_scripted_desktop(&view, cx, &desktop_record("r5-desk"), link);
    let pane = cx
        .update(|_window, app| view.read(app).desktop_of(id).cloned())
        .expect("desktop mounted");

    // Notice dismissal returns keyboard focus to the desktop surface.
    feed.feed(vec![LinkEvent::Notice(
        crate::app::desktop::Notice::ClipboardTooLarge(crate::app::desktop::ClipboardKind::Text),
    )]);
    pump_desktop(&view, cx, id);
    redraw(cx);
    assert!(cx.debug_bounds("desktop.notice").is_some());
    cx.update(|window, app| {
        pane.update(app, |pane, cx| pane.dismiss_notices(window, cx));
    });
    cx.run_until_parked();
    assert!(
        cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
        "dismissing desktop notices returns keyboard focus to the desktop pane"
    );

    // Emit failure with secret in reason.
    feed.feed(vec![LinkEvent::State {
        state: LinkState::Failed(LinkFailure::Authentication),
        failure: LinkFailure::Authentication,
        detail: 0,
        reason: raw.to_owned(),
    }]);
    pump_desktop(&view, cx, id);
    redraw(cx);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("desktop.picture").is_some(),
        "last desktop picture stays visible after disconnect"
    );
    assert!(
        cx.debug_bounds("terminal.failure").is_some(),
        "single failure banner states the reason over the last picture"
    );
    let diagnostic = cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .status(id)
            .and_then(|s| s.diagnostic().map(str::to_owned))
            .unwrap_or_default()
    });
    for secret in ["SuperSecret99", "AnotherPass", "ThirdPass", "Tok123"] {
        assert!(
            !diagnostic.contains(secret),
            "workspace diagnostic must not expose {secret}: {diagnostic}"
        );
    }

    // Manual reconnect via pane.start(): last frame stays visible, input is blocked.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.start(None, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| {
            let phase = pane.read(app).phase();
            phase.wants_poll() && !phase.accepts_input()
        }),
        "reconnecting desktop polls events while blocking remote input"
    );
    assert!(
        cx.debug_bounds("desktop.picture").is_some(),
        "manual reconnect preserves the last picture until the first new frame arrives"
    );
    let old_inputs = log.lock().expect("log lock").inputs.len();
    cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    cx.simulate_keystrokes("a b c");
    let body_center = bounds_of(cx, "desktop.body").center();
    cx.simulate_click(body_center, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        log.lock().expect("log lock").inputs.len(),
        old_inputs,
        "inputs during reconnect must not enter the old link"
    );
}

#[gpui::test]
async fn a_saved_desktop_password_is_never_shown_back_and_a_blank_field_keeps_it(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("desktop-secret-edit");
    let (view, cx) = hosts_view(cx, dir.store());
    cx.simulate_resize(size(px(1400.0), px(1300.0)));
    cx.run_until_parked();

    let id = save_desktop_password_form(cx, &view, "connection.protocol.vnc", "vnc-pass", true);
    cx.update(|_window, cx| {
        view.update(cx, |view, cx| view.edit_connection_for_test(id, cx));
    });
    cx.run_until_parked();
    let draft = cx
        .update(|_window, app| view.read(app).hosts_state().protocol_draft().cloned())
        .expect("the form is open");
    assert_eq!(
        draft.text(ConnectionFormField::Secret),
        "",
        "the saved password is not put back in the field"
    );
    assert!(
        draft.keeps_secret(),
        "a blank field on an edit keeps the saved password"
    );
    click(cx, "connection.save");
    assert_eq!(
        cx.update(|_window, app| view.read(app).saved_secret_for_test(id)),
        Some("vnc-pass".to_owned()),
        "saving without typing keeps what was saved"
    );
}

/// Opening a desktop, pressing in it and closing its tab: regions are drawn in the order
/// they arrive, a press names the remote pixel, and nothing stays held afterwards.
#[gpui::test]
fn a_desktop_draws_in_order_maps_a_press_and_lets_go_on_close(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    let desktop = (320u32, 200u32);
    let (link, log) = ScriptedLink::new(vec![
        LinkEvent::State {
            state: LinkState::Connected,
            failure: LinkFailure::None,
            detail: 0,
            reason: String::new(),
        },
        LinkEvent::Frame(solid(0, 0, 320, 200, desktop, [16, 32, 48, 255])),
        LinkEvent::Frame(solid(8, 8, 16, 16, desktop, [200, 100, 50, 255])),
    ]);
    let id = mount_scripted_desktop(&view, cx, &desktop_record("desk"), link);
    cx.update(|_window, app| {
        let view = view.read(app);
        let pane = view.desktop_of(id).expect("mounted").read(app);
        let surface = pane.surface();
        let inner = (8 * 320 + 8) * 4;
        assert_eq!(
            surface.size(),
            desktop,
            "open: the first frame sets the size"
        );
        assert_eq!(surface.applied(), 2, "open: no region is dropped");
        assert_eq!(
            surface.pixels()[0..4],
            [16, 32, 48, 255],
            "open: background"
        );
        assert_eq!(
            surface.pixels()[inner..inner + 4],
            [200, 100, 50, 255],
            "open: the later region is on top"
        );
        assert!(pane.is_live(), "open: the surface is live");
        assert_eq!(
            view.workspace().session(id).map(|session| session.state()),
            Some(&SessionState::Connected),
            "open: the record says so"
        );
    });
    let surface = bounds_of(cx, "desktop.surface");
    let centre = surface.center();
    let expected = crate::app::desktop::to_remote(surface, desktop, centre)
        .expect("the centre of the picture is on the desktop");
    cx.simulate_mouse_down(centre, MouseButton::Left, Modifiers::default());
    match sent(&log).last() {
        Some(DesktopInput::Pointer { x, y, buttons }) => {
            assert_eq!((*x, *y), expected, "press: the remote pixel is named");
            assert!(buttons.contains(Buttons::LEFT), "press: the button is held");
        }
        other => panic!("press: a pointer press was not sent: {other:?}"),
    }
    // The tab is closed with the button still down.
    cx.update(|_window, cx| view.update(cx, |view, cx| view.close_session(id, cx)));
    let log = log.lock().expect("the log is not poisoned").clone();
    assert_eq!(log.shutdowns, 1, "close: the worker stops exactly once");
    assert!(
        matches!(log.inputs.last(), Some(DesktopInput::Pointer { buttons, .. }) if !buttons.any_button()),
        "close: the held button is released: {:?}",
        log.inputs.last()
    );
    assert!(
        !cx.update(|_, app| view.read(app).open_sessions())
            .contains(&id),
        "close: the session left the workspace"
    );
}

/// A refused certificate, by the saved policy or by the person, answers the server's own
/// request and does not leave the worker holding the connection.
#[gpui::test]
fn a_refused_certificate_answers_the_server_and_releases_the_connection(cx: &mut TestAppContext) {
    let mut wrong = Vec::new();
    for (name, record, flags, asks) in [
        (
            "refused by the saved policy",
            desktop_record_rejecting_certificates("desk"),
            1,
            false,
        ),
        ("refused on screen", desktop_record("desk"), 0, true),
    ] {
        let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
        let (link, log) = ScriptedLink::new(vec![LinkEvent::Certificate {
            request_id: 9,
            host: "rdp.example.com".to_owned(),
            subject: "CN=rdp".to_owned(),
            issuer: "CN=ca".to_owned(),
            fingerprint: "AA:BB".to_owned(),
            flags,
        }]);
        let id = mount_scripted_desktop(&view, cx, &record, link);
        let asked = cx.debug_bounds("desktop.certificate").is_some();
        if asked != asks {
            wrong.push(format!(
                "{name}: the question on screen is {asked}, not {asks}"
            ));
        }
        if asked {
            if !log.lock().expect("log").answers.is_empty() {
                wrong.push(format!("{name}: answered before the person did"));
            }
            click(cx, "desktop.certificate.reject");
        }
        let log = log.lock().expect("log").clone();
        if log.answers != [(9, false)] || log.shutdowns != 1 {
            wrong.push(format!(
                "{name}: answers {:?}, {} shutdowns",
                log.answers, log.shutdowns
            ));
        }
        let state = cx.update(|_, app| {
            view.read(app)
                .workspace()
                .session(id)
                .map(|session| session.state().clone())
        });
        if state != Some(SessionState::Failed(SessionFailure::HostKeyRejected)) {
            wrong.push(format!("{name}: the record says {state:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The clipboard goes out once, a remote copy lands here without going back, and with
/// sharing off it does not land at all.
#[gpui::test]
fn the_clipboard_is_offered_once_never_echoed_and_kept_when_sharing_is_off(
    cx: &mut TestAppContext,
) {
    use crate::app::desktop::ClipboardEntry;
    let offers = |inputs: &[DesktopInput]| {
        inputs
            .iter()
            .filter(|input| matches!(input, DesktopInput::Clipboard(_)))
            .count()
    };
    let paste = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("ctrl-v");
        release_key(cx, "ctrl-v");
        cx.simulate_modifiers_change(Modifiers::none());
    };
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    let (link, log) = ScriptedLink::new(live_desktop_events());
    let feed = link.feed();
    let id = mount_scripted_desktop(&view, cx, &desktop_record("desk"), link);
    focus_desktop_drawn(&view, cx, id);

    let before = sent(&log).len();
    cx.write_to_clipboard(ClipboardItem::new_string("粘贴 this".to_owned()));
    paste(cx);
    let first = sent(&log)[before..].to_vec();
    assert_eq!(
        first.first(),
        Some(&DesktopInput::Clipboard(vec![ClipboardEntry::text(
            "粘贴 this"
        )])),
        "first paste: the content goes before the shortcut"
    );
    assert_eq!(
        first.len(),
        5,
        "first paste: Control and V, down and up: {first:?}"
    );
    let before = sent(&log).len();
    paste(cx);
    let again = sent(&log)[before..].to_vec();
    assert_eq!(
        offers(&again),
        0,
        "second paste: not offered twice: {again:?}"
    );
    assert_eq!(
        again.len(),
        4,
        "second paste: the shortcut still goes: {again:?}"
    );

    let theirs = |text: &str| LinkEvent::Clipboard {
        entries: vec![ClipboardEntry::text(text)],
    };
    feed.feed(vec![theirs("远端 text")]);
    pump_desktop(&view, cx, id);
    let here = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        here(cx).as_deref(),
        Some("远端 text"),
        "remote copy: it lands here"
    );
    let before = sent(&log).len();
    blur_drawn(cx);
    focus_desktop_drawn(&view, cx, id);
    paste(cx);
    assert_eq!(
        offers(&sent(&log)[before..]),
        0,
        "remote copy: it is not offered back"
    );

    let (link, _log) = ScriptedLink::new(live_desktop_events());
    let feed = link.feed();
    let id = mount_scripted_desktop(&view, cx, &rdp_record_sharing("private", false), link);
    cx.write_to_clipboard(ClipboardItem::new_string("mine".to_owned()));
    feed.feed(vec![theirs("theirs")]);
    pump_desktop(&view, cx, id);
    assert_eq!(
        here(cx).as_deref(),
        Some("mine"),
        "sharing off: nothing lands"
    );
}

/// The toolbar folds to a handle when it is idle. The handle takes no press, resting the
/// pointer on it or Alt+Shift+T brings the bar back, and an unencrypted session says so in
/// words wherever the bar under it is missing.
#[gpui::test]
fn the_desktop_toolbar_folds_to_a_handle_that_leaves_the_picture_alone(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    let vnc = shellune_core::ConnectionRecord::Vnc(
        shellune_core::VncConfig::new("monitor", "10.0.0.41").expect("a valid VNC record"),
    );
    let wait = |cx: &mut VisualTestContext, millis: u64| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(millis));
        cx.run_until_parked();
        redraw(cx);
    };
    let drawn = |cx: &mut VisualTestContext, selector: &str| {
        redraw(cx);
        cx.debug_bounds(selector).is_some()
    };
    let on_strip = |cx: &mut VisualTestContext| {
        cx.update(|window, app| view.read(app).keyboard_on_tab_strip(window))
    };
    const BAR: &str = "desktop.controls";
    const HANDLE: &str = "desktop.controls.handle";
    const WORDS: &str = "desktop.controls.handle.unencrypted";
    const CHIP: &str = "session.desktop.unencrypted";
    for (record, plain) in [(desktop_record("desk"), false), (vnc, true)] {
        let (link, log) = ScriptedLink::new(live_desktop_events());
        let id = mount_scripted_desktop(&view, cx, &record, link);
        focus_desktop_drawn(&view, cx, id);
        assert!(drawn(cx, BAR), "plain {plain}: the first picture shows it");
        wait(cx, 3000);
        assert!(!drawn(cx, BAR), "plain {plain}: idle");
        assert!(drawn(cx, HANDLE), "plain {plain}: the handle stays");
        assert_eq!(drawn(cx, CHIP), plain, "the bar under the session");
        assert!(!drawn(cx, WORDS), "plain {plain}: said once");

        // A press on the handle is the remote window's, and so is what follows it there.
        let handle = bounds_of(cx, HANDLE).center();
        let surface = bounds_of(cx, "desktop.surface");
        let below = surface.center();
        cx.simulate_mouse_move(below, None, Modifiers::default());
        cx.simulate_mouse_move(handle, None, Modifiers::default());
        cx.simulate_click(handle, Modifiers::default());
        let expected = crate::app::desktop::to_remote(surface, (640, 400), handle)
            .expect("the handle is over the picture");
        assert!(
            sent(&log).iter().any(|input| matches!(input,
                DesktopInput::Pointer { x, y, buttons }
                    if (*x, *y) == expected && buttons.contains(Buttons::LEFT))),
            "plain {plain}: the press names the remote pixel under the handle"
        );
        cx.simulate_mouse_move(handle + point(px(3.0), px(0.0)), None, Modifiers::default());
        wait(cx, 1000);
        assert!(!drawn(cx, BAR), "plain {plain}: working under the handle");

        // Coming back and staying unfolds it; passing by does not.
        cx.simulate_mouse_move(below, None, Modifiers::default());
        cx.simulate_mouse_move(handle, None, Modifiers::default());
        cx.simulate_mouse_move(below, None, Modifiers::default());
        wait(cx, 1000);
        assert!(!drawn(cx, BAR), "plain {plain}: passing by");
        cx.simulate_mouse_move(handle, None, Modifiers::default());
        wait(cx, 400);
        assert!(drawn(cx, BAR), "plain {plain}: resting");
        cx.simulate_mouse_move(below, None, Modifiers::default());
        wait(cx, 3000);
        assert!(!drawn(cx, BAR), "plain {plain}: idle again");

        // The chord is the toolbar's while the desktop has the keys, also without the
        // window's own bars, and none of it is typed into the session.
        for hide in ["", "alt-shift-f", "f11"] {
            if !hide.is_empty() {
                press_key(cx, hide);
            }
            assert_eq!(drawn(cx, WORDS), plain && !hide.is_empty(), "{hide}");
            let before = sent(&log).len();
            press_key(cx, "alt-shift-t");
            assert!(drawn(cx, BAR), "{hide}: unfolded");
            assert!(drawn(cx, "desktop.status_badge"), "{hide}");
            wait(cx, 3000);
            assert!(drawn(cx, BAR), "{hide}: it stays while the keys are on it");
            press_key(cx, "alt-shift-t");
            assert!(!drawn(cx, BAR), "{hide}: folded");
            assert!(!on_strip(cx), "{hide}");
            assert_eq!(sent(&log).len(), before, "{hide}: nothing was sent");
            // Escape leaves the bar, which then folds by itself.
            press_key(cx, "alt-shift-t");
            press_key(cx, "escape");
            wait(cx, 3000);
            assert!(!drawn(cx, BAR), "{hide}: left");
            if !hide.is_empty() {
                press_key(cx, hide);
            }
        }
    }
    // Anywhere else the chord is still the way to the tab strip.
    let mut script = shellune_ssh::ScriptedSession::new();
    let session = script.take_session();
    let host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_live_remote_session_for_test(&host, session, cx)
        })
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(!on_strip(cx));
    press_key(cx, "alt-shift-t");
    assert!(on_strip(cx), "a terminal's chord goes to the strip");
}
