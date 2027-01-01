//! Which open session a host card leads back to.

use super::*;

/// The same loopback address through two bastions names different machines.
/// A store reload while the session picker is open must invalidate the choice.
#[gpui::test]
async fn switching_hosts_requires_the_original_ssh_route_even_after_opening_the_picker(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-changed-ssh-route");
    let mut a = stored_host("jump-a", "192.0.2.10", 22, "gateway", None);
    let mut b = stored_host("jump-b", "192.0.2.11", 22, "gateway", None);
    for jump in [&mut a, &mut b] {
        jump.set_auth(Some(shellune_core::AuthMethodKind::Agent));
    }
    let mut host = stored_host("app", "127.0.0.1", 22, "ops", None);
    let id = host.id();
    host.set_jumps([a.id()]);
    seed(&dir.store(), vec![host.clone(), a.clone(), b.clone()]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let is_open =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).record_is_open(id));
    let dial = |cx: &mut VisualTestContext| {
        click(cx, "hosts.more.0");
        click(cx, "host.menu.connect");
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                assert_eq!(view.remote_state().unwrap().host().id(), id);
                view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
        cx.run_until_parked();
        let session = cx.update(|_, app| view.read(app).active_session().unwrap());
        click(cx, "nav.hosts");
        session
    };
    let reload = |cx: &mut VisualTestContext, updated: &HostConfig| {
        let mut book = dir.store().load().unwrap();
        book.apply(&HostEdit::replace(updated.clone())).unwrap();
        dir.store().save(&book).unwrap();
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx)
            })
        });
        cx.run_until_parked();
    };
    let first = dial(cx);
    let second = dial(cx);
    assert!(is_open(cx));
    click(cx, "hosts.row.0");
    assert!(cx.debug_bounds("hosts.session.1").is_some());
    host.set_jumps([b.id()]);
    reload(cx, &host);
    assert!(!is_open(cx));
    click(cx, "hosts.session.0");
    assert_eq!(destination_of(&view, cx), Destination::Hosts);
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        vec![first, second]
    );
    let third = dial(cx);
    assert!(is_open(cx));
    click(cx, "hosts.row.0");
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(third)
    );
    click(cx, "nav.hosts");
    // The active panes and palette never acquire an edited path.
    let entries = cx.update(|_, app| view.read(app).palette_entries_for_test());
    for (session, jump) in [(first, &a), (second, &a), (third, &b)] {
        let expected = format!("{} → {}", jump.target(), host.target());
        assert_eq!(
            cx.update(|_, app| view.read(app).session_target_for_test(session)),
            expected
        );
        assert!(entries.iter().any(|entry| entry.command
            == crate::app::palette::Command::Switch(session)
            && entry.detail.contains(&expected)));
    }
    // Changing an intermediate hop in place also changes the route.
    b.set_address("192.0.2.12").unwrap();
    reload(cx, &b);
    assert!(!is_open(cx));

    // R7: the workspace menu disconnects every session in this window and keeps the
    // closed records for the session management page.
    click(cx, "header.primary");
    click(cx, "launcher.more");
    assert!(
        cx.debug_bounds("launcher.sessions.reconnect_all.disabled")
            .is_some(),
        "three live sessions leave reconnect all disabled"
    );
    assert!(
        cx.debug_bounds("launcher.sessions.disconnect_all")
            .is_some()
    );
    click(cx, "launcher.sessions.disconnect_all");
    assert!(
        cx.update(|_, app| view.read(app).open_sessions().is_empty()),
        "disconnect all closed every open session"
    );
    let records = cx.update(|_, app| {
        view.read(app)
            .workspace()
            .sessions()
            .items()
            .iter()
            .map(|session| (session.id(), session.state().clone()))
            .collect::<Vec<_>>()
    });
    assert_eq!(records.len(), 3, "closed session records stay in the list");
    assert!(
        records
            .iter()
            .all(|(_, state)| matches!(state, SessionState::Closed)),
        "disconnect all marks every record closed: {records:?}"
    );

    // The session management page searches by host name and address, filters to
    // connected sessions, and keeps the existing closed-record actions.
    click(cx, "header.primary");
    click(cx, "launcher.more");
    assert!(
        cx.debug_bounds("launcher.sessions.disconnect_all.disabled")
            .is_some(),
        "closed records alone leave disconnect all disabled"
    );
    click(cx, "launcher.sessions.manage");
    assert_eq!(destination_of(&view, cx), Destination::Sessions);
    assert!(cx.debug_bounds("sessions.page").is_some());
    assert!(cx.debug_bounds("row.0").is_some());
    assert!(cx.debug_bounds("row.2").is_some());
    type_into(cx, "sessions.search", "app");
    redraw(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    clear_field(cx, "sessions.search", 3);
    type_into(cx, "sessions.search", "127.0.0.1");
    redraw(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    click(cx, "sessions.connected_only");
    redraw(cx);
    assert!(cx.debug_bounds("sessions.empty").is_some());
    assert!(cx.debug_bounds("row.0").is_none());
    click(cx, "sessions.connected_only");
    redraw(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    right_click(cx, "row.0");
    assert!(
        cx.debug_bounds("session.menu.reopen").is_some(),
        "the existing closed-session menu stays available"
    );
}
