//! The terminal's inline command generator wired into the app (T9, R3): Cmd+I /
//! Ctrl+I at the prompt, one request outside any conversation, the risk shown as the
//! higher of the model's and the scanner's, Enter inserting without running, Run
//! always confirmed, Escape cancelling, and the chord left to the program where the
//! card cannot open.

use super::*;
use crate::app::copy::terminal_linkage_ux::terminal_linkage_for;
use crate::app::keymap::{Keymap, TerminalInlineAi};
use crate::app::terminal::inline_ai::{InlineAiFailure, InlineAiPhase};
use shellune_ai::InlineCommandRisk;

/// A window with one live SSH terminal, the assistant pointed at `server` unless it
/// is `None` (no provider configured), the shortcuts of this platform bound and the
/// terminal holding the keyboard.
fn inline_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    server: Option<&shellune_ai::testing::MockAiServer>,
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    Entity<TerminalPane>,
) {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    if let Some(server) = server {
        seed_plain_ai_providers(dir, &["Local"], &server.base_url("/v1"));
    }
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, dir, &secrets, Destination::Hosts);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let session = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_for_test(session).cloned())
        .expect("the live terminal");
    focus_grid(cx, &pane);
    (view, cx, pane)
}

fn focus_grid(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) {
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    cx.run_until_parked();
}

/// The platform's own chord for the generator: Cmd+I on macOS, Ctrl+I elsewhere.
fn inline_chord() -> &'static str {
    let keymap = Keymap::defaults(Platform::current());
    let chord = keymap
        .keystroke("terminal.inline_ai")
        .expect("the generator has a default")
        .to_owned();
    Box::leak(chord.into_boxed_str())
}

fn phase(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> Option<InlineAiPhase> {
    cx.update(|_window, app| pane.read(app).inline_ai_for_test())
        .map(|(phase, _)| phase)
}

fn sent(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> Vec<u8> {
    cx.update(|_window, app| pane.read(app).sent().to_vec())
}

/// Waits for the request out to be answered.
fn wait_for_answer(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> InlineAiPhase {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        match phase(cx, pane) {
            Some(InlineAiPhase::Generating) => {}
            Some(other) => {
                redraw(cx);
                return other;
            }
            None => panic!("the card closed while waiting"),
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the inline request was not answered");
}

fn answer(
    server: &shellune_ai::testing::MockAiServer,
    command: &str,
    explanation: &str,
    risk: &str,
) {
    let json = serde_json::json!({
        "command": command,
        "explanation": explanation,
        "risk": risk,
    })
    .to_string();
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &[&json],
    ));
}

/// Opens the card with the chord, types `request` and presses Enter.
fn ask(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, request: &str) {
    cx.simulate_keystrokes(inline_chord());
    cx.run_until_parked();
    assert_eq!(phase(cx, pane), Some(InlineAiPhase::Editing));
    cx.simulate_input(request);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[gpui::test]
fn the_chord_generates_a_command_and_enter_inserts_it_without_running(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-insert");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = inline_window(cx, &dir, Some(&server));
    let conversation = cx.update(|_window, app| view.read(app).ai_conversation_id_for_test());

    answer(
        &server,
        "ls -S | head -5",
        "Lists the five largest files here.",
        "low",
    );
    cx.simulate_keystrokes(inline_chord());
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), Some(InlineAiPhase::Editing));
    assert!(cx.debug_bounds("terminal.inline_ai").is_some());
    let field = cx
        .update(|_window, app| pane.read(app).inline_ai_field_for_test())
        .expect("the card has a field");
    assert!(
        cx.update(|window, app| field.read(app).focus_handle().is_focused(window)),
        "the field has the keyboard"
    );
    assert!(
        server.recorded_requests().is_empty(),
        "opening sends nothing"
    );

    // What is typed is the field's, never the shell's.
    cx.simulate_input("列出当前目录最大的 5 个文件");
    assert!(sent(cx, &pane).is_empty());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let shown = wait_for_answer(cx, &pane);
    let InlineAiPhase::Result(suggestion) = shown else {
        panic!("a command was proposed: {shown:?}");
    };
    assert_eq!(suggestion.command, "ls -S | head -5");
    assert_eq!(suggestion.explanation, "Lists the five largest files here.");
    assert_eq!(suggestion.risk, InlineCommandRisk::Low);
    assert!(cx.debug_bounds("terminal.inline_ai.command").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.explanation").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.risk.low").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.insert").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.run").is_some());

    // One request, outside any conversation: the shell's facts and the desensitized
    // host go with it, the user name does not, and no history or stream is touched.
    let requests = server.recorded_requests();
    assert_eq!(requests.len(), 1);
    let body = &requests[0].body;
    assert!(body.contains("列出当前目录最大的 5 个文件"), "{body}");
    assert!(body.contains("Session: remote host"), "{body}");
    assert!(body.contains("Host name: web"), "{body}");
    assert!(body.contains("\\\"command\\\""), "{body}");
    assert!(!body.contains("deploy"), "no user name is sent: {body}");
    assert!(
        !body.contains("\"tools\""),
        "a single answer, no tools: {body}"
    );
    assert!(!cx.update(|_window, app| view.read(app).ai_is_streaming_for_test()));
    assert!(
        cx.update(|_window, app| view.read(app).ai_history_messages_for_test(&conversation))
            .is_empty(),
        "nothing is written to the conversation history"
    );
    assert!(!cx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert!(sent(cx, &pane).is_empty(), "nothing reached the shell yet");

    // Enter inserts at the cursor and runs nothing.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None, "the card closed");
    assert_eq!(sent(cx, &pane), b"ls -S | head -5".to_vec());
    assert!(
        cx.update(|_window, app| pane.read(app).pending_paste_text().is_none()),
        "no confirmation for an insert"
    );
    assert!(
        cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
        "the keyboard is back on the grid"
    );
    assert_eq!(server.recorded_requests().len(), 1);
}

#[gpui::test]
fn a_destructive_command_is_high_risk_and_run_still_asks(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-high-risk");
    let server = shellune_ai::testing::MockAiServer::start();
    let (_view, cx, pane) = inline_window(cx, &dir, Some(&server));

    // The model calls it low; the scanner knows better.
    answer(
        &server,
        "rm -rf ./build",
        "Deletes the build folder.",
        "low",
    );
    ask(cx, &pane, "clean the build output");
    let InlineAiPhase::Result(suggestion) = wait_for_answer(cx, &pane) else {
        panic!("a command was proposed");
    };
    assert_eq!(suggestion.risk, InlineCommandRisk::High);
    assert!(cx.debug_bounds("terminal.inline_ai.risk.high").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.risk.low").is_none());

    click(cx, "terminal.inline_ai.run");
    assert_eq!(phase(cx, &pane), None);
    assert_eq!(
        cx.update(|_window, app| pane.read(app).pending_paste_text().map(str::to_owned)),
        Some("rm -rf ./build".to_owned()),
        "run waits for the confirmation"
    );
    assert!(cx.update(|_window, app| pane.read(app).pending_paste_runs()));
    assert!(sent(cx, &pane).is_empty(), "nothing ran");
}

#[gpui::test]
fn run_is_confirmed_for_a_low_risk_command_too(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-run-low");
    let server = shellune_ai::testing::MockAiServer::start();
    let (_view, cx, pane) = inline_window(cx, &dir, Some(&server));
    answer(&server, "df -h", "Shows free disk space.", "low");
    ask(cx, &pane, "free disk space");
    wait_for_answer(cx, &pane);
    click(cx, "terminal.inline_ai.run");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).pending_paste_text().map(str::to_owned)),
        Some("df -h".to_owned())
    );
    assert!(sent(cx, &pane).is_empty());
}

#[gpui::test]
fn escape_cancels_the_request_and_leaves_the_command_line(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-escape");
    let server = shellune_ai::testing::MockAiServer::start();
    let (_view, cx, pane) = inline_window(cx, &dir, Some(&server));

    // A slow answer: the card is still waiting when Escape comes.
    let json = r#"{"command":"ls","explanation":"Lists files.","risk":"low"}"#;
    let payload = serde_json::json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion.chunk",
        "model": "Local-model",
        "choices": [{ "index": 0, "delta": { "content": json }, "finish_reason": null }]
    });
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::from_millis(600),
        frames: vec![
            shellune_ai::testing::SseFrame::immediate(format!("data: {payload}\n\n")),
            shellune_ai::testing::SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: std::time::Duration::ZERO,
    });
    ask(cx, &pane, "list files");
    assert_eq!(phase(cx, &pane), Some(InlineAiPhase::Generating));
    assert!(cx.debug_bounds("terminal.inline_ai.generating").is_some());

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None, "Escape closed the card");
    // The late answer changes nothing: no card comes back, nothing is typed.
    std::thread::sleep(std::time::Duration::from_millis(900));
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None);
    assert!(sent(cx, &pane).is_empty(), "the command line is untouched");

    // Escape on an empty card closes it too, and the next Escape is the shell's.
    cx.simulate_keystrokes(inline_chord());
    cx.run_until_parked();
    assert!(phase(cx, &pane).is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None);
    assert!(sent(cx, &pane).is_empty());
}

#[gpui::test]
fn a_failed_request_says_why_and_retries_without_touching_the_line(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-failure");
    let server = shellune_ai::testing::MockAiServer::start();
    let (_view, cx, pane) = inline_window(cx, &dir, Some(&server));

    // Nothing queued: the mock answers 500.
    ask(cx, &pane, "show the kernel version");
    let shown = wait_for_answer(cx, &pane);
    assert!(
        matches!(shown, InlineAiPhase::Error(InlineAiFailure::Failed(_))),
        "{shown:?}"
    );
    assert!(cx.debug_bounds("terminal.inline_ai.error").is_some());
    assert!(cx.debug_bounds("terminal.inline_ai.retry").is_some());

    // An answer that is not the JSON asked for is a failure of its own.
    server.enqueue(shellune_ai::testing::MockResponse::openai_sse(
        "Local-model",
        &["Sure! You can run uname -r."],
    ));
    click(cx, "terminal.inline_ai.retry");
    assert_eq!(
        wait_for_answer(cx, &pane),
        InlineAiPhase::Error(InlineAiFailure::Unusable)
    );

    // Retry asks the same request again.
    answer(&server, "uname -r", "Prints the kernel release.", "low");
    click(cx, "terminal.inline_ai.retry");
    assert!(matches!(
        wait_for_answer(cx, &pane),
        InlineAiPhase::Result(_)
    ));
    let requests = server.recorded_requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].body.contains("show the kernel version"));
    assert!(sent(cx, &pane).is_empty());
}

#[gpui::test]
fn without_a_provider_the_card_leads_to_the_settings(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-no-provider");
    let (view, cx, pane) = inline_window(cx, &dir, None);
    ask(cx, &pane, "list files");
    assert_eq!(
        phase(cx, &pane),
        Some(InlineAiPhase::Error(InlineAiFailure::NoProvider))
    );
    redraw(cx);
    assert!(cx.debug_bounds("terminal.inline_ai.setup").is_some());
    click(cx, "terminal.inline_ai.setup");
    assert_eq!(phase(cx, &pane), None);
    assert_eq!(
        cx.update(|_window, app| view.read(app).workspace().destination()),
        Destination::Settings
    );
    assert!(sent(cx, &pane).is_empty());
}

#[gpui::test]
fn the_chord_falls_through_with_the_assistant_off_or_a_full_screen_program(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("inline-ai-passthrough");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = inline_window(cx, &dir, Some(&server));
    // Ctrl+I is the chord on Windows and Linux; bind it here on every platform so
    // the fall-through is proven where it matters.
    cx.update(|_window, app| {
        app.bind_keys([gpui::KeyBinding::new(
            "ctrl-i",
            TerminalInlineAi,
            Some(crate::app::TERMINAL_KEY_CONTEXT),
        )]);
    });

    // The assistant off: the chord is the shell's Tab.
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(false, cx)));
    focus_grid(cx, &pane);
    cx.simulate_keystrokes("ctrl-i");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None);
    assert_eq!(sent(cx, &pane), b"\t".to_vec(), "Ctrl+I reached the shell");
    cx.simulate_keystrokes(inline_chord());
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None);

    // On again, a full-screen program owns the screen: the chord is the program's.
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(true, cx)));
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049h", cx));
    });
    focus_grid(cx, &pane);
    let before = sent(cx, &pane).len();
    cx.simulate_keystrokes("ctrl-i");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None, "no card over vim");
    assert_eq!(&sent(cx, &pane)[before..], b"\t");

    // Back at the prompt, the same chord opens the card and is not typed.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049l", cx));
    });
    focus_grid(cx, &pane);
    let before = sent(cx, &pane).len();
    cx.simulate_keystrokes("ctrl-i");
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), Some(InlineAiPhase::Editing));
    assert_eq!(sent(cx, &pane).len(), before);
    assert!(
        server.recorded_requests().is_empty(),
        "no model request at all"
    );
}

#[gpui::test]
fn turning_the_assistant_off_closes_the_card_and_cancels_its_request(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-off-while-open");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = inline_window(cx, &dir, Some(&server));
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::from_millis(400),
        frames: vec![shellune_ai::testing::SseFrame::immediate(
            "data: [DONE]\n\n",
        )],
        tail_delay: std::time::Duration::ZERO,
    });
    ask(cx, &pane, "list files");
    assert_eq!(phase(cx, &pane), Some(InlineAiPhase::Generating));
    cx.update(|_window, app| view.update(app, |view, cx| view.set_ai_enabled(false, cx)));
    redraw(cx);
    assert_eq!(phase(cx, &pane), None);
    std::thread::sleep(std::time::Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(phase(cx, &pane), None);
    assert!(sent(cx, &pane).is_empty());
}

#[gpui::test]
fn the_card_fits_the_smallest_window_in_both_languages(cx: &mut TestAppContext) {
    let dir = TempDir::new("inline-ai-small-window");
    let server = shellune_ai::testing::MockAiServer::start();
    let (view, cx, pane) = inline_window(cx, &dir, Some(&server));
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    // A prompt on the last row, where the card has to stand over the cursor.
    let rows = cx.update(|_window, app| pane.read(app).grid().rows);
    let mut filler = Vec::new();
    for line in 0..rows * 2 {
        filler.extend(format!("line {line}\r\n").as_bytes());
    }
    filler.extend(b"$ ");
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.feed_for_test(&filler, cx)));
    redraw(cx);

    for locale in [Locale::English, Locale::Chinese] {
        if cx.update(|_window, app| view.read(app).workspace().locale()) != locale {
            cx.dispatch_action(ToggleLanguage);
            cx.run_until_parked();
        }
        assert_eq!(
            cx.update(|_window, app| view.read(app).workspace().locale()),
            locale
        );
        focus_grid(cx, &pane);
        answer(
            &server,
            "find . -type f -exec du -h {} + | sort -rh | head -n 5",
            "Finds every file under this folder, measures each one and lists the five largest first, with human-readable sizes.",
            "medium",
        );
        ask(cx, &pane, "list the 5 largest files under this folder");
        assert!(matches!(
            wait_for_answer(cx, &pane),
            InlineAiPhase::Result(_)
        ));
        let strings = terminal_linkage_for(locale);
        assert!(!strings.inline_insert.is_empty());
        let frame = bounds_of(cx, "terminal.viewport");
        let card = bounds_of(cx, "terminal.inline_ai");
        let window = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), narrow_window());
        assert_inside_bounds(card, window, "the card");
        assert!(
            card.left() >= frame.left() - px(0.5) && card.right() <= frame.right() + px(24.0),
            "{locale:?}: the card {card:?} stays over the terminal {frame:?}"
        );
        for part in [
            "terminal.inline_ai.command",
            "terminal.inline_ai.explanation",
            "terminal.inline_ai.risk.medium",
            "terminal.inline_ai.insert",
            "terminal.inline_ai.run",
            "terminal.inline_ai.regenerate",
            "terminal.inline_ai.cancel",
        ] {
            let bounds = bounds_of(cx, part);
            assert_inside_bounds(bounds, card, part);
        }
        click(cx, "terminal.inline_ai.cancel");
        assert_eq!(phase(cx, &pane), None);
    }
    assert!(sent(cx, &pane).is_empty());
}
