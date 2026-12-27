//! Pasting several lines asks first and writes only where the question said.

use super::*;

struct TwoPaneHarness {
    first: Entity<TerminalPane>,
    second: Entity<TerminalPane>,
}

impl Render for TwoPaneHarness {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .child(div().flex_1().min_w_0().h_full().child(self.first.clone()))
            .child(div().flex_1().min_w_0().h_full().child(self.second.clone()))
    }
}

fn bare_pane(name: &str, cx: &mut gpui::Context<TerminalPane>) -> TerminalPane {
    TerminalPane::without_process(
        LocalShell::new(name, "test-shell"),
        shellune_core::EventTag::new(shellune_core::SessionId::new(), 0),
        GridSize::new(40, 10),
        shellune_terminal::DEFAULT_FONT_SIZE,
        theme::Appearance::Dark,
        Locale::English,
        cx,
    )
}

fn two_panes(
    cx: &mut TestAppContext,
) -> (
    Entity<TerminalPane>,
    Entity<TerminalPane>,
    &mut VisualTestContext,
) {
    let first = cx.new(|pane_cx| bare_pane("Left shell", pane_cx));
    let second = cx.new(|pane_cx| bare_pane("Right shell", pane_cx));
    let first_pane = first.clone();
    let second_pane = second.clone();
    let (_harness, cx) = cx.add_window_view(move |_window, _cx| TwoPaneHarness {
        first: first_pane,
        second: second_pane,
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    (first, second, cx)
}

/// Mounts the shell on a directory of its own, so a test's saved commands are its own too.
fn snippet_view<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let workspace = Workspace::new();
    let store = dir.store();
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(tall_window());
    cx.run_until_parked();
    (view, cx)
}

fn snippet_sent(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    session: SessionId,
) -> Vec<u8> {
    cx.update(|_window, app| {
        view.read(app)
            .pane_of(session)
            .map(|pane| pane.read(app).sent().to_vec())
            .unwrap_or_default()
    })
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

#[gpui::test]
async fn confirming_a_multiline_paste_writes_only_the_active_pane(cx: &mut TestAppContext) {
    let (left, right, cx) = two_panes(cx);
    let paste = "echo left\necho more\n";
    cx.update(|_window, app| {
        left.update(app, |pane, cx| pane.stage_paste(paste, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| left.read(app).pending_paste_target().map(str::to_owned)),
        Some("Left shell".to_owned())
    );
    assert_eq!(
        cx.update(|_window, app| right.read(app).sent().to_vec()),
        Vec::<u8>::new()
    );
    assert!(cx.update(|_window, app| right.read(app).pending_paste_target().is_none()));

    cx.update(|_window, app| {
        left.update(app, |pane, cx| {
            pane.confirm_paste(cx);
        });
    });
    let expected = encode_paste(paste, TermMode::empty());
    assert_eq!(
        cx.update(|_window, app| left.read(app).sent().to_vec()),
        expected,
        "confirming writes the paste into the pane that asked"
    );
    assert_eq!(
        cx.update(|_window, app| right.read(app).sent().to_vec()),
        Vec::<u8>::new(),
        "the other session receives nothing"
    );
    assert!(cx.update(|_window, app| left.read(app).pending_paste_text().is_none()));

    let other = "echo right\necho rest\n";
    cx.update(|_window, app| {
        right.update(app, |pane, cx| pane.stage_paste(other, cx));
    });
    cx.run_until_parked();
    let left_sent = cx.update(|_window, app| left.read(app).sent().to_vec());
    cx.update(|_window, app| {
        right.update(app, |pane, cx| {
            pane.confirm_paste(cx);
        });
    });
    assert_eq!(
        cx.update(|_window, app| right.read(app).sent().to_vec()),
        encode_paste(other, TermMode::empty())
    );
    assert_eq!(
        cx.update(|_window, app| left.read(app).sent().to_vec()),
        left_sent,
        "confirming the other pane does not write into the first session"
    );
}

#[gpui::test]
async fn the_paste_confirmation_is_a_dialog_over_the_terminal_and_writes_nothing_until_answered(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("paste-dialog");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = snippet_view(cx, &dir);
    let session = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(session).cloned())
        .expect("the session has a terminal");
    let paste = "echo one\necho two\n";
    let before = snippet_sent(cx, &view, session);
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.stage_paste(paste, cx));
    });
    cx.run_until_parked();

    assert_eq!(
        snippet_sent(cx, &view, session),
        before,
        "nothing is written before the dialog is answered"
    );
    let viewport = cx.update(|window, _app| window.viewport_size());
    let dialog = bounds_of(cx, "terminal.paste");
    assert_fits_inside(dialog, viewport, "the paste dialog");
    // Centred over the window, not a card in the corner of the pane (R17).
    let centre = dialog.origin.y + dialog.size.height / 2.0;
    assert!(
        (centre - viewport.height / 2.0).abs() < viewport.height * 0.2,
        "the dialog is not centred over the window: {dialog:?} in {viewport:?}"
    );
    assert!(
        cx.debug_bounds("terminal.paste.target").is_some()
            && cx.debug_bounds("terminal.paste.lines").is_some()
            && cx.debug_bounds("terminal.paste.preview").is_some(),
        "the dialog names the target, the line count and the whole preview"
    );

    // The terminal behind the dialog receives no keys while it is up: the words are
    // spent on the dialog, so a program cannot be typed into through it (R17).
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert_eq!(
        snippet_sent(cx, &view, session),
        before,
        "the terminal behind the dialog takes no input"
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).pending_paste_text().map(str::to_owned)),
        Some(paste.to_owned()),
        "those keys neither confirm nor cancel the paste"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().locale()),
        Locale::English,
        "Ctrl+L is bound to switching language, but no shortcut runs behind the dialog"
    );

    // Escape drops it, writes nothing and gives the keyboard back to the terminal.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        snippet_sent(cx, &view, session),
        before,
        "cancelling the dialog writes nothing"
    );
    assert!(
        !cx.update(|_w, app| view.read(app).paste_prompt_open_for_test(app)),
        "the dialog leaves with the answer"
    );
    assert!(
        cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
        "the keyboard goes back to the terminal that asked"
    );

    // Confirming writes into the session the dialog named.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.stage_paste(paste, cx));
    });
    cx.run_until_parked();
    click(cx, "terminal.paste.confirm");
    assert_eq!(
        snippet_sent(cx, &view, session),
        encode_paste(paste, TermMode::empty()),
        "confirming writes the paste into the terminal that asked for it"
    );
    assert!(
        !cx.update(|_w, app| view.read(app).paste_prompt_open_for_test(app))
            && cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
        "confirming closes the dialog and gives the keyboard back"
    );
}

#[gpui::test]
async fn closing_a_session_cancels_its_waiting_paste_and_confirms_nothing(cx: &mut TestAppContext) {
    // A paste that is still waiting for its answer when the session closes must die
    // with the session: the dialog leaves, the flag the window reads is cleared, and
    // no late answer can write into the closed pane (R7).
    let dir = TempDir::new("paste-close");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = snippet_view(cx, &dir);
    let session = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(session).cloned())
        .expect("the session has a terminal");
    let before = cx.update(|_w, app| pane.read(app).sent().to_vec());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.stage_paste("echo one\necho two\n", cx));
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_w, app| view.read(app).paste_prompt_open_for_test(app)),
        "the multi-line paste is waiting for its answer"
    );

    cx.update(|_window, app| {
        view.update(app, |view, cx| view.close_session(session, cx));
    });
    cx.run_until_parked();

    assert!(
        !cx.update(|_w, app| view.read(app).paste_prompt_open_for_test(app)),
        "the close ends the question instead of leaving a dialog that writes nowhere"
    );
    assert!(
        cx.update(|_w, app| pane.read(app).pending_paste_text().is_none()),
        "the pane itself no longer holds the paste"
    );
    assert!(
        !cx.update(|_w, app| { pane.update(app, |pane, cx| pane.confirm_paste(cx)) }),
        "confirming after the close finds nothing to write"
    );
    assert_eq!(
        cx.update(|_w, app| pane.read(app).sent().to_vec()),
        before,
        "no answer reaches the closed session"
    );
}

#[gpui::test]
async fn the_paste_dialog_writes_only_into_the_session_it_names(cx: &mut TestAppContext) {
    let dir = TempDir::new("paste-target");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = snippet_view(cx, &dir);
    let first = live_remote(cx, &view);
    let second = live_remote_second(cx, &view, first);
    let first_pane = cx
        .update(|_window, app| view.read(app).pane_of(first).cloned())
        .expect("the first session has a terminal");
    let paste = "echo first\necho only\n";
    let first_before = snippet_sent(cx, &view, first);
    let second_before = snippet_sent(cx, &view, second);
    cx.update(|_window, app| {
        first_pane.update(app, |pane, cx| pane.stage_paste(paste, cx));
    });
    cx.run_until_parked();

    // The session on screen is the second one; the dialog still belongs to the pane
    // that asked, so an answer cannot be written into the tab that happens to be up.
    assert!(
        cx.debug_bounds("terminal.paste.target").is_some(),
        "the waiting pane's dialog is found even when another tab is on screen"
    );
    click(cx, "terminal.paste.confirm");
    assert_eq!(
        snippet_sent(cx, &view, first),
        [first_before.clone(), encode_paste(paste, TermMode::empty())].concat(),
        "confirming writes into the session the dialog named"
    );
    assert_eq!(
        snippet_sent(cx, &view, second),
        second_before,
        "the session on screen receives nothing"
    );
}
