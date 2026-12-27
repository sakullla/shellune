//! Setting up the shell integration on a remote host.

use super::*;
use crate::app::terminal::{IntegrationStatus, REMOTE_BOOTSTRAP_QUIET};

/// Wheels a scrollable box until the centre of `target` is inside the part of it that is
/// on screen, the way a person scrolls down to a control below the fold.
///
/// Scroll to the target before interacting with a control below the fold.
fn scroll_into_view(cx: &mut VisualTestContext, container: &'static str, target: &'static str) {
    for _ in 0..80 {
        let outer = bounds_of(cx, container);
        let center = bounds_of(cx, target).center();
        let inside_y = center.y >= outer.origin.y - px(0.5)
            && center.y <= outer.origin.y + outer.size.height + px(0.5);
        let inside_x = center.x >= outer.origin.x - px(0.5)
            && center.x <= outer.origin.x + outer.size.width + px(0.5);
        if inside_x && inside_y {
            return;
        }
        assert!(
            center.y >= outer.origin.y - px(0.5),
            "{target} scrolled past {container} without ever being inside it"
        );
        wheel_down(cx, container);
    }
    panic!("{target} never came into view inside {container}");
}

/// Connects host `index` of a dialog view through a scripted attempt whose shell
/// printed `prompt`, and returns its terminal.
fn connect_scripted_at(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    index: usize,
    prompt: &[u8],
) -> Entity<TerminalPane> {
    go(cx, GoToHosts);
    let selector: &'static str = Box::leak(format!("hosts.row.{index}").into_boxed_str());
    click(cx, selector);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(prompt.to_vec()),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    cx.update(|_window, app| view.read(app).pane().cloned())
        .expect("the remote terminal is open")
}

fn sent_text(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> String {
    cx.update(|_window, app| String::from_utf8_lossy(pane.read(app).sent()).into_owned())
}

#[gpui::test]
async fn ssh_remote_integration_bootstrap_safety_guards_and_host_form(cx: &mut TestAppContext) {
    let host_off = stored_host("off-host", "10.0.0.4", 22, "deploy", None);
    let off_id = host_off.id();
    let mut host_on = stored_host("on-host", "10.0.0.5", 22, "deploy", None);
    host_on.set_startup_command(Some("cd /srv"));
    host_on.set_shell_integration(true);
    let mut host_plain_on = stored_host("plain-on", "10.0.0.6", 22, "deploy", None);
    host_plain_on.set_shell_integration(true);

    let (view, cx, dir) = dialog_view(cx, vec![host_off, host_on, host_plain_on]);
    cx.simulate_resize(tall_window());
    cx.run_until_parked();

    // 1) Host without remote integration is sent nothing and reports RemoteOff.
    let pane_off = connect_scripted_at(cx, &view, 0, b"$ ");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 4);
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane_off.read(app).sent().is_empty()));
    assert_eq!(
        cx.update(|_window, app| pane_off.read(app).integration_status_for_test()),
        IntegrationStatus::RemoteOff
    );

    // 2) Host with remote integration + startup command waits for quiet prompt, types once.
    let pane_on = connect_scripted_at(cx, &view, 1, b"$ ");
    assert_eq!(sent_text(cx, &pane_on), "cd /srv\r");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET / 2);
    cx.run_until_parked();
    assert_eq!(sent_text(cx, &pane_on), "cd /srv\r");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET);
    cx.run_until_parked();
    let columns = cx.update(|_window, app| pane_on.read(app).grid().cols);
    let expected = format!(
        "cd /srv\r\u{15}{}\r",
        shellune_terminal::ssh_bootstrap_command(2, columns)
    );
    let sent = sent_text(cx, &pane_on);
    assert_eq!(sent, expected);
    assert!(sent["cd /srv\r".len()..].starts_with("\u{15} "));
    assert_eq!(
        cx.update(|_window, app| pane_on.read(app).integration_status_for_test()),
        IntegrationStatus::Loaded
    );
    cx.update(|_window, app| {
        pane_on.update(app, |pane, cx| pane.feed_live_for_test(b"\r\n$ ", cx));
    });
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 3);
    cx.run_until_parked();
    assert_eq!(sent_text(cx, &pane_on), expected);

    // 3) Full-screen program at start cancels bootstrap permanently.
    let pane_alt = connect_scripted_at(cx, &view, 2, b"\x1b[?1049h menu");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 2);
    cx.run_until_parked();
    cx.update(|_window, app| {
        pane_alt.update(app, |pane, cx| {
            pane.feed_live_for_test(b"\x1b[?1049l$ ", cx)
        });
    });
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 2);
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane_alt.read(app).sent().is_empty()));

    // 4) Password / interactive prompts are never typed into.
    let pane_pwd = connect_scripted_at(cx, &view, 2, b"[sudo] password for deploy: ");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 4);
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane_pwd.read(app).sent().is_empty()));
    for banner in [
        &b"\r\nPassword: "[..],
        b"\r\nPress Enter to continue",
        b"\r\nOpt> ",
    ] {
        cx.update(|_window, app| {
            pane_pwd.update(app, |pane, cx| pane.feed_live_for_test(banner, cx));
        });
        cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 2);
        cx.run_until_parked();
        assert!(cx.update(|_window, app| pane_pwd.read(app).sent().is_empty()));
    }

    // 5) Typing a key before the first prompt settles cancels bootstrap -> RemoteSkipped.
    let pane_key = connect_scripted_at(cx, &view, 2, b"$ ");
    cx.update(|window, app| {
        let handle = pane_key.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    cx.simulate_keystrokes("l");
    cx.run_until_parked();
    assert_eq!(sent_text(cx, &pane_key), "l");
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 4);
    cx.run_until_parked();
    cx.update(|_window, app| {
        pane_key.update(app, |pane, cx| pane.feed_live_for_test(b"\r\n$ ", cx));
    });
    cx.executor().advance_clock(REMOTE_BOOTSTRAP_QUIET * 4);
    cx.run_until_parked();
    assert_eq!(sent_text(cx, &pane_key), "l");
    assert_eq!(
        cx.update(|_window, app| pane_key.read(app).integration_status_for_test()),
        IntegrationStatus::RemoteSkipped
    );

    // 6) Host form saves the remote integration switch.
    go(cx, GoToHosts);
    click(cx, "hosts.more.0");
    click(cx, "host.menu.edit");
    click(cx, "hosts.editor.tab.automation");
    scroll_into_view(cx, "hosts.editor.body", "hosts.editor.shell_integration.on");
    assert!(cx.debug_bounds("hosts.editor.shell_integration").is_some());
    click(cx, "hosts.editor.shell_integration.on");
    click(cx, "hosts.save");
    let book = HostStore::at(dir.path()).load().expect("the file loads");
    assert!(book.host(off_id).expect("the record").shell_integration());
}
