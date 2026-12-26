//! Paste review is a boundary between an editable draft and live terminal input.

use super::*;

struct Review<'a> {
    view: Entity<ShelluneView>,
    cx: &'a mut VisualTestContext,
    pane: Entity<TerminalPane>,
    session: SessionId,
}

fn review<'a>(cx: &'a mut TestAppContext, dir: &TempDir, body: &str) -> Review<'a> {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = snippet_view(cx, dir);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = live_remote(cx, &view);
    let pane = cx
        .update(|_, app| view.read(app).pane_of(session).cloned())
        .expect("an SSH terminal");
    cx.update(|_, app| pane.update(app, |pane, cx| pane.stage_paste(body, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal.paste").is_some());
    Review {
        view,
        cx,
        pane,
        session,
    }
}

fn edited(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<String> {
    cx.update(|_, app| view.read(app).paste_editor_text_for_test(app))
}

fn key_up(cx: &mut VisualTestContext, key: &str) {
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn tab_starts_in_the_preview_and_activation_is_scoped_to_the_focused_button(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("paste-keys");
    let Review {
        view, cx, session, ..
    } = review(cx, &dir, "echo one\necho two\n");
    let before = snippet_sent(cx, &view, session);
    let area = cx.update(|_, app| view.read(app).paste_area_for_test());
    cx.simulate_keystrokes("tab");
    assert!(cx.update(|window, app| area.read(app).focus_handle().is_focused(window)));
    cx.simulate_keystrokes("tab");
    assert!(!cx.update(|window, app| area.read(app).focus_handle().is_focused(window)));
    cx.simulate_keystrokes("enter");
    key_up(cx, "enter");
    assert_eq!(edited(cx, &view).as_deref(), Some("echo one\necho two"));
    assert_eq!(snippet_sent(cx, &view, session), before);
    cx.simulate_keystrokes("tab");
    cx.simulate_keystrokes("enter");
    assert_eq!(edited(cx, &view).as_deref(), Some("\necho one\necho two"));
    assert_eq!(snippet_sent(cx, &view, session), before);
    let confirm = if Platform::current() == Platform::MacOs {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    cx.simulate_keystrokes(confirm);
    assert!(edited(cx, &view).is_none());
    assert_eq!(
        snippet_sent(cx, &view, session),
        [
            before,
            encode_paste("\necho one\necho two", TermMode::empty())
        ]
        .concat()
    );
}

#[gpui::test]
async fn hidden_control_cleanup_and_trimming_can_be_undone_without_reopening_the_clipboard(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("paste-hidden");
    let Review {
        view, cx, session, ..
    } = review(cx, &dir, "echo one\x07\r\n\tpwd\u{0085}\u{2028}\r\n");
    let before = snippet_sent(cx, &view, session);
    assert!(cx.debug_bounds("terminal.paste.hidden").is_some());
    click(cx, "terminal.paste.clean");
    assert_eq!(edited(cx, &view).as_deref(), Some("echo one\n\tpwd\n"));
    assert!(cx.debug_bounds("terminal.paste.hidden").is_none());
    click(cx, "terminal.paste.trim");
    assert_eq!(edited(cx, &view).as_deref(), Some("echo one\n\tpwd"));
    click(cx, "terminal.paste.restore");
    assert_eq!(
        edited(cx, &view).as_deref(),
        Some("echo one\x07\n\tpwd\u{0085}\u{2028}\n")
    );
    assert!(cx.debug_bounds("terminal.paste.hidden").is_some());
    assert!(cx.debug_bounds("terminal.paste.restore").is_none());
    cx.simulate_keystrokes("escape");
    assert_eq!(snippet_sent(cx, &view, session), before);
}

#[gpui::test]
async fn an_identical_new_paste_drops_old_edits_and_empty_input_cannot_confirm(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("paste-new-id");
    let body = "echo first\n";
    let Review {
        view,
        cx,
        pane,
        session,
    } = review(cx, &dir, body);
    let before = snippet_sent(cx, &view, session);
    cx.update(|_, app| view.update(app, |view, cx| view.set_paste_editor_text_for_test("", cx)));
    cx.run_until_parked();
    click(cx, "terminal.paste.confirm");
    cx.simulate_keystrokes("enter");
    assert_eq!(edited(cx, &view).as_deref(), Some(""));
    assert_eq!(snippet_sent(cx, &view, session), before);
    cx.update(|_, app| pane.update(app, |pane, cx| pane.stage_paste(body, cx)));
    cx.run_until_parked();
    assert_eq!(edited(cx, &view).as_deref(), Some(body));
    assert!(cx.debug_bounds("terminal.paste.restore").is_none());
    cx.simulate_keystrokes("escape");
    assert_eq!(snippet_sent(cx, &view, session), before);
}

#[gpui::test]
async fn long_paste_review_starts_at_the_top_and_page_keys_leave_the_actions_fixed(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("paste-scroll");
    let body = "echo review\n".repeat(100);
    let Review {
        view, cx, session, ..
    } = review(cx, &dir, &body);
    let before = snippet_sent(cx, &view, session);
    let area = cx.update(|_, app| view.read(app).paste_area_for_test());
    let ratio = |cx: &mut VisualTestContext| cx.update(|_, app| area.read(app).scroll_ratio());
    let footer = bounds_of(cx, "terminal.paste.footer");
    assert_fits_inside(footer, design_window(), "paste controls");
    assert_eq!(ratio(cx), 0.0);
    cx.simulate_keystrokes("pagedown");
    assert!(ratio(cx) > 0.0 && ratio(cx) < 1.0);
    cx.simulate_keystrokes("end");
    assert!(ratio(cx) > 0.99);
    assert_eq!(footer, bounds_of(cx, "terminal.paste.footer"));
    cx.simulate_keystrokes("home");
    assert_eq!(ratio(cx), 0.0);
    assert_eq!(edited(cx, &view).as_deref(), Some(body.as_str()));
    cx.simulate_keystrokes("escape");
    assert_eq!(snippet_sent(cx, &view, session), before);
}

#[gpui::test]
async fn a_late_broadcast_member_cannot_receive_the_tail_of_a_reviewed_command(
    cx: &mut TestAppContext,
) {
    let BroadcastTab {
        view,
        cx,
        ssh,
        panes,
        _scripts,
        ..
    } = broadcast_tab(cx);
    cx.simulate_keystrokes(&broadcast_key());
    cx.simulate_keystrokes("down down space escape");
    cx.run_until_parked();
    assert_eq!(broadcast_members(cx, &view), ssh[..2].to_vec());
    let excluded = typed(cx, &panes[2]);
    cx.update(|_, app| {
        panes[0].update(app, |pane, cx| {
            assert_eq!(
                pane.stage_snippet_with_options(
                    "echo first\necho second",
                    true,
                    shellune_core::SnippetSendMode::LineByLine,
                    800,
                    cx,
                ),
                SnippetOffer::Waiting
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal.paste.recipients").is_some());
    click(cx, "terminal.paste.confirm");
    cx.run_until_parked();
    assert!(typed(cx, &panes[1]).contains("echo first"));
    assert_eq!(typed(cx, &panes[2]), excluded);
    cx.update(|window, app| {
        view.update(app, |view, cx| view.choose_broadcast_for_test(window, cx));
    });
    cx.run_until_parked();
    click(cx, "broadcast.picker.row.2");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(broadcast_members(cx, &view), ssh);
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(850));
    cx.run_until_parked();
    assert!(typed(cx, &panes[1]).contains("echo second"));
    assert_eq!(typed(cx, &panes[2]), excluded);
    type_into_pane(cx, &panes[0], "after");
    cx.run_until_parked();
    assert!(typed(cx, &panes[2]).ends_with("after"));
}
