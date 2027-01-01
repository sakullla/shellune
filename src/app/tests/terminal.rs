//! Typing, reading, splitting and logging a terminal.

use super::*;

fn osc_bytes(payload: &str) -> Vec<u8> {
    let mut bytes = b"\x1b]".to_vec();
    bytes.extend_from_slice(payload.as_bytes());
    bytes.push(0x07);
    bytes
}

fn sent_text(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, id: SessionId) -> String {
    cx.update(|_window, app| {
        view.read(app)
            .pane_of(id)
            .map(|pane| String::from_utf8_lossy(pane.read(app).sent()).into_owned())
            .unwrap_or_default()
    })
}

/// A fresh directory for one test's log files.
fn log_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("shellune-logs-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// A `width` x `height` RGBA image of one shade sent with `a=T` and the extra keys,
/// as a program writes it.
fn kitty_rgba(width: usize, height: usize, shade: u8, keys: &str) -> Vec<u8> {
    crate::app::terminal::kitty_image_command(
        &format!("a=T,f=32,s={width},v={height},{keys}"),
        &vec![shade; width * height * 4],
    )
}

/// A Kitty command that names `path` for the terminal to read (`t=f`).
fn kitty_file(path: &std::path::Path, keys: &str) -> Vec<u8> {
    crate::app::terminal::kitty_image_command(
        &format!("a=T,t=f,f=32,s=2,v=2,{keys}"),
        path.to_string_lossy().as_bytes(),
    )
}

/// A 2 x 2 RGBA image on disk, for the file transmission medium.
fn kitty_pixels_on_disk(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("shellune-a10-{name}-{}.rgba", std::process::id()));
    std::fs::write(&path, [90u8; 2 * 2 * 4]).expect("the pixels are written");
    path
}

/// Mounts `pane` in a window of its own and draws it.
fn mount_pane<'a>(
    pane: &Entity<TerminalPane>,
    cx: &'a mut TestAppContext,
) -> &'a mut VisualTestContext {
    let harness_pane = pane.clone();
    let (_harness, cx) = cx.add_window_view(move |_window, _cx| PaneHarness { pane: harness_pane });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx
}

/// What `pane` wrote to its session while `feed` ran.
fn written_while(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, bytes: &[u8]) -> String {
    let before = cx.update(|_window, app| pane.read(app).sent().len());
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.feed_for_test(bytes, cx)));
    cx.run_until_parked();
    redraw(cx);
    let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
    String::from_utf8_lossy(&sent[before.min(sent.len())..]).into_owned()
}

/// Whether a pane is marked as broadcasting.
fn broadcasting(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> bool {
    cx.update(|_window, app| pane.read(app).is_broadcasting())
}

/// A step that waits for `expect` and types `text`.
fn text_step(expect: &str, text: &str, timeout: u16) -> shellune_core::LoginStep {
    shellune_core::LoginStep::new(
        expect,
        shellune_core::SendText::Text { text: text.into() },
        timeout,
    )
    .expect("a valid step")
}

/// A step that waits for `expect` and sends the vault password of `credential`.
fn vault_step(expect: &str, credential: shellune_core::CredentialId) -> shellune_core::LoginStep {
    shellune_core::LoginStep::new(
        expect,
        shellune_core::SendText::VaultSecret {
            credential_id: credential,
        },
        10,
    )
    .expect("a valid step")
}

fn script_status(
    cx: &mut VisualTestContext,
    pane: &Entity<TerminalPane>,
) -> Option<crate::app::automation::ScriptStatus> {
    cx.update(|_window, app| pane.read(app).login_script_status_for_test())
}

#[gpui::test]
fn a_terminal_draws_what_its_shell_wrote_and_sends_what_is_typed(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("hello\r\nworld", cx);
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert_eq!(
        cx.update(|_, app| pane.read(app).visible_text()[0..2].to_vec()),
        ["hello", "world"]
    );
    for part in ["terminal.viewport", "terminal.row.0", "terminal.bar"] {
        assert_fits_inside(bounds_of(cx, part), viewport, part);
    }
    assert!(
        cx.debug_bounds("terminal.row.99").is_none(),
        "no row is drawn that the grid does not have"
    );
    // Text arrives the way an input method commits it, not as key presses.
    cx.simulate_input("echo hi");
    let mut want = b"echo hi".to_vec();
    assert_eq!(cx.update(|_, app| pane.read(app).sent().to_vec()), want);
    for (key, bytes) in [
        ("enter", &b"\r"[..]),
        ("ctrl-c", b"\x03"),
        ("up", b"\x1b[A"),
    ] {
        cx.simulate_keystrokes(key);
        want.extend_from_slice(bytes);
        assert_eq!(
            cx.update(|_, app| pane.read(app).sent().to_vec()),
            want,
            "{key}"
        );
    }

    // R2: the command composer is closed by default and claims no height; the
    // tools menu opens it, the editor holds the keyboard, and closing gives it
    // back to the grid.
    cx.update(|_window, app| {
        crate::app::apply_keymap(app, &Keymap::defaults(Platform::current()));
    });
    assert!(!cx.update(|_, app| pane.read(app).composer_open()));
    assert!(cx.debug_bounds("terminal.composer").is_none());
    let full_viewport = bounds_of(cx, "terminal.viewport").size.height;
    redraw(cx);
    click(cx, "terminal.more");
    redraw(cx);
    assert!(
        cx.debug_bounds("terminal.more.composer").is_some(),
        "the tools menu offers the composer"
    );
    click(cx, "terminal.more.composer");
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_, app| pane.read(app).composer_open()));
    assert!(cx.debug_bounds("terminal.composer").is_some());
    assert!(
        bounds_of(cx, "terminal.viewport").size.height < full_viewport,
        "the open composer takes room above the grid"
    );

    // R2: Tab and Shift+Tab walk editor → delay → send → save → close and wrap;
    // the delay field is editable by keyboard and Enter closes from the button.
    let focus = |cx: &mut VisualTestContext| {
        cx.update(|window, app| pane.read(app).composer_focus_for_test(window, app))
    };
    assert_eq!(focus(cx), Some("editor"));
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("delay"));
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_input("250");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_delay_text_for_test(app)),
        Some("250".to_owned()),
        "the keyboard changes the line interval"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("send"));
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("save"));
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("close"));
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("editor"), "Tab wraps back to the editor");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focus(cx), Some("close"), "Shift+Tab wraps backward");
    cx.run_until_parked();
    redraw(cx);
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    assert!(
        !cx.update(|_, app| pane.read(app).composer_open()),
        "Enter on the focused close button closes the composer"
    );
    cx.dispatch_action(crate::app::keymap::TerminalCommandComposer);
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_, app| pane.read(app).composer_open()));
    assert_eq!(focus(cx), Some("editor"));

    // The multiline editor has the keyboard: typing and Enter edit the draft
    // instead of reaching the shell.
    cx.simulate_input("echo one");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("echo two");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("echo one\necho two".to_owned())
    );
    assert_eq!(
        cx.update(|_, app| pane.read(app).sent().to_vec()),
        want,
        "typing in the composer sends nothing yet"
    );

    // ↑/↓ walk the current host's history; Esc restores the draft that was typed
    // before browsing and leaves the composer open.
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_composer_history(vec!["echo latest".to_owned(), "echo older".to_owned()], cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("echo latest".to_owned())
    );
    assert!(cx.update(|_, app| pane.read(app).composer_browsing_history_for_test()));
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("echo older".to_owned())
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|_, app| pane.read(app).composer_open()));
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("echo one\necho two".to_owned()),
        "Esc restores the original draft"
    );
    assert!(!cx.update(|_, app| pane.read(app).composer_browsing_history_for_test()));

    // R2: with the composer holding focus, Cmd/Ctrl+V and Cmd/Ctrl+C belong to
    // its editor, not the terminal behind it; Cmd+↓ moves the caret to the end.
    let before_edit_keys = cx.update(|_, app| pane.read(app).sent().len());
    cx.write_to_clipboard(ClipboardItem::new_string("PASTED".to_owned()));
    cx.simulate_keystrokes("secondary-v");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("echo one\necho twoPASTED".to_owned()),
        "paste goes into the composer"
    );
    assert_eq!(
        cx.update(|_, app| pane.read(app).sent()[before_edit_keys..].to_vec()),
        Vec::<u8>::new(),
        "paste never reaches the shell"
    );
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.select_row_for_test(0, 0, 3);
            cx.notify();
        });
    });
    cx.simulate_keystrokes("secondary-a");
    cx.simulate_keystrokes("secondary-c");
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(
        copied, "echo one\necho twoPASTED",
        "copy takes the composer selection, not the terminal selection"
    );
    assert_eq!(
        cx.update(|_, app| pane.read(app).sent()[before_edit_keys..].to_vec()),
        Vec::<u8>::new(),
        "copy never reaches the shell"
    );
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_composer_text_for_test("abc", cx);
            cx.notify();
        });
    });
    if Platform::current() == crate::app::nav::Platform::MacOs {
        cx.simulate_keystrokes("secondary-left");
        cx.simulate_keystrokes("secondary-down");
    } else {
        cx.simulate_keystrokes("home");
        cx.simulate_keystrokes("end");
    }
    cx.simulate_input("d");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_text_for_test(app)),
        Some("abcd".to_owned()),
        "editor navigation keys reach the composer"
    );

    // Sending walks the lines with the interval, shows progress and can be
    // stopped midway; the third line never reaches the shell.
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_composer_text_for_test("echo one\necho two\necho three", cx);
            pane.set_composer_delay_for_test(100, cx);
        });
    });
    cx.run_until_parked();
    let before_send = cx.update(|_, app| pane.read(app).sent().len());
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("delay"));
    cx.simulate_keystrokes("tab");
    assert_eq!(focus(cx), Some("send"));
    redraw(cx);
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    redraw(cx);
    let sent_after_first = cx.update(|_, app| {
        String::from_utf8_lossy(&pane.read(app).sent()[before_send..]).into_owned()
    });
    assert!(
        sent_after_first.contains("echo one\r") && !sent_after_first.contains("echo two"),
        "{sent_after_first:?}"
    );
    assert_eq!(
        cx.update(|_, app| pane.read(app).line_sender_progress()),
        Some((1, 3))
    );
    assert!(cx.debug_bounds("terminal.line_sender").is_some());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(120));
    cx.run_until_parked();
    let sent_after_second = cx.update(|_, app| {
        String::from_utf8_lossy(&pane.read(app).sent()[before_send..]).into_owned()
    });
    assert!(
        sent_after_second.contains("echo two\r") && !sent_after_second.contains("echo three"),
        "{sent_after_second:?}"
    );
    assert_eq!(
        cx.update(|_, app| pane.read(app).line_sender_progress()),
        Some((2, 3))
    );
    click(cx, "terminal.line_sender.stop");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| pane.read(app).line_sender_progress()),
        None,
        "Stop aborts the remaining lines"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    let sent_after_stop = cx.update(|_, app| {
        String::from_utf8_lossy(&pane.read(app).sent()[before_send..]).into_owned()
    });
    assert!(
        !sent_after_stop.contains("echo three"),
        "the stopped send never writes the rest: {sent_after_stop:?}"
    );

    // Saving as a snippet prefers the composer text and falls back to the
    // terminal selection when the composer is empty.
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_snippet_text(app)),
        Some("echo one\necho two\necho three".to_owned())
    );
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_composer_text_for_test("", cx);
            pane.select_row_for_test(0, 0, 3);
            cx.notify();
        });
    });
    assert_eq!(
        cx.update(|_, app| pane.read(app).composer_snippet_text(app)),
        Some("hell".to_owned()),
        "an empty composer saves the selection instead"
    );

    // Closing returns focus to the grid; the composer's shortcut toggles it too.
    click(cx, "terminal.composer.close");
    cx.run_until_parked();
    redraw(cx);
    assert!(!cx.update(|_, app| pane.read(app).composer_open()));
    assert!(cx.debug_bounds("terminal.composer").is_none());
    assert_eq!(
        bounds_of(cx, "terminal.viewport").size.height,
        full_viewport,
        "closing gives the grid its full height back"
    );
    let before_closing_keys = cx.update(|_, app| pane.read(app).sent().len());
    cx.simulate_keystrokes("q");
    assert_eq!(
        cx.update(|_, app| pane.read(app).sent()[before_closing_keys..].to_vec()),
        b"q".to_vec(),
        "after closing, typing reaches the shell again"
    );
    cx.dispatch_action(crate::app::keymap::TerminalCommandComposer);
    cx.run_until_parked();
    assert!(
        cx.update(|_, app| pane.read(app).composer_open()),
        "the shortcut opens the composer"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|_, app| pane.read(app).composer_open()));
    let before_escape_keys = cx.update(|_, app| pane.read(app).sent().len());
    cx.simulate_keystrokes("r");
    assert_eq!(
        cx.update(|_, app| pane.read(app).sent()[before_escape_keys..].to_vec()),
        b"r".to_vec()
    );
}

#[gpui::test]
async fn integration_markers_become_blocks_and_the_alternate_screen_stays_classic(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("", cx);
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_presentation(TerminalMode::Integrated, cx);
            let mut bytes = Vec::new();
            bytes.extend(osc_bytes("133;A"));
            bytes.extend(b"$ ");
            bytes.extend(osc_bytes("133;B"));
            bytes.extend(b"echo hello");
            bytes.extend(osc_bytes("133;C"));
            bytes.extend(b"\r\nhello\r\n");
            pane.feed_for_test(&bytes, cx);
        });
    });
    cx.run_until_parked();
    let running = cx.update(|_window, app| pane.read(app).command_blocks());
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].command, "echo hello");
    assert_eq!(running[0].output, "hello");
    assert_eq!(running[0].status, BlockStatus::Running);
    assert!(!running[0].status.is_success());
    assert!(running[0].duration.is_none());
    assert!(cx.debug_bounds("terminal.blocks").is_some());

    std::thread::sleep(std::time::Duration::from_millis(20));
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(&osc_bytes("133;D;0"), cx)
        });
    });
    cx.run_until_parked();
    let finished = cx.update(|_window, app| pane.read(app).command_blocks());
    assert_eq!(finished[0].status, BlockStatus::Exited(0));
    assert!(finished[0].status.is_success());
    assert_eq!(finished[0].output, "hello");
    let duration = finished[0]
        .duration
        .expect("a finished command has a duration");
    assert!(duration.as_millis() >= 1, "{duration:?}");

    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            let mut bytes = Vec::new();
            bytes.extend(osc_bytes("133;B"));
            bytes.extend(b"false");
            bytes.extend(osc_bytes("133;C"));
            bytes.extend(b"\r\nnope\r\n");
            bytes.extend(osc_bytes("133;D"));
            pane.feed_for_test(&bytes, cx);
        });
    });
    let blocks = cx.update(|_window, app| pane.read(app).command_blocks());
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].status, BlockStatus::Exited(0));
    assert_eq!(blocks[1].command, "false");
    assert_eq!(blocks[1].status, BlockStatus::Unknown);
    assert!(
        !blocks[1].status.is_success(),
        "a command-end marker with no exit code is not success"
    );

    // The header counts results, never the plain total.
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal.blocks.condition").is_none());
    let hide = bounds_of(cx, "terminal.blocks.hide").left();
    click(cx, "terminal.blocks.filter.unknown");
    assert!(cx.debug_bounds("terminal.blocks.condition").is_some());
    assert_eq!(bounds_of(cx, "terminal.blocks.hide").left(), hide);
    click(cx, "terminal.blocks.filter.all");
    assert!(cx.debug_bounds("terminal.blocks.condition").is_none());

    // R2: only-in-selection search cannot report command blocks outside a
    // selection, so its block list is empty like the scrollback's.
    click(cx, "terminal.search");
    cx.simulate_input("false");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).blocks, 1);
    click(cx, "terminal.search.selection");
    cx.run_until_parked();
    let selection_search = search_state_of(&pane, cx);
    assert!(selection_search.in_selection);
    assert_eq!(
        selection_search.blocks, 0,
        "command blocks do not leak matches outside the selection"
    );
    click(cx, "terminal.search.selection");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).blocks, 1);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!search_state_of(&pane, cx).open);

    let primary = cx.update(|_window, app| pane.read(app).visible_text());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(b"\x1b[?1049h\x1b[Hinside", cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| pane.read(app).alternate_for_test()),
        "the full-screen program switched to the alternate screen"
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).visible_text()[0].clone()),
        "inside",
        "the alternate screen is the classic grid"
    );
    assert!(
        !cx.update(|_window, app| pane.read(app).shows_blocks_for_test()),
        "command blocks stay hidden on the alternate screen"
    );

    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049l", cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).visible_text()),
        primary,
        "leaving the alternate screen restores the previous grid"
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).command_blocks()),
        blocks,
        "the full-screen program does not rewrite recorded commands"
    );
    assert!(cx.update(|_window, app| pane.read(app).shows_blocks_for_test()));

    let kept = cx.update(|_window, app| pane.read(app).visible_text());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_presentation(TerminalMode::Classic, cx)
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).visible_text()),
        kept,
        "turning command blocks off does not rewrite the grid"
    );
    assert!(!cx.update(|_window, app| pane.read(app).shows_blocks_for_test()));
}

#[gpui::test]
async fn chinese_text_is_sent_as_utf8_and_composition_is_not_sent_early(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("", cx);

    cx.simulate_input("你好");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        "你好".as_bytes().to_vec(),
        "committed Chinese text must reach the shell as UTF-8"
    );

    // A composition that has not been committed yet stays out of the byte stream:
    // it is shown next to the caret until the input method commits it.
    let sent_before = cx.update(|_window, app| pane.read(app).sent().len());
    let marked = cx.update(|window, app| {
        use gpui::EntityInputHandler;
        pane.update(app, |pane, cx| {
            pane.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            pane.marked_text_range(window, cx)
        })
    });
    assert!(marked.is_some(), "the composition must be tracked");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().len()),
        sent_before,
        "an uncommitted composition must not be sent to the shell"
    );
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("terminal.composition").is_some(),
        "the composition must be visible while it is being typed"
    );

    // Committing replaces the composition with its final text and sends it once.
    cx.update(|window, app| {
        use gpui::EntityInputHandler;
        pane.update(app, |pane, cx| {
            pane.replace_text_in_range(None, "你好", window, cx);
        });
    });
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        "你好你好".as_bytes().to_vec(),
        "the committed text is sent and not repeated"
    );

    // Default key mappings keep the bytes every session had before host settings (R2).
    let before_default = cx.update(|_window, app| pane.read(app).sent().len());
    for (key, bytes) in [
        ("backspace", &b"\x7f"[..]),
        ("delete", b"\x1b[3~"),
        ("enter", b"\r"),
    ] {
        cx.simulate_keystrokes(key);
        let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
        assert!(
            sent.ends_with(bytes),
            "default {key} sends {bytes:?}, got {:?}",
            &sent[before_default.min(sent.len())..]
        );
    }

    // A host with GBK and custom key mappings decodes output and encodes input (R2).
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_input_policy(
                shellune_terminal::InputPolicy::from_names(
                    Some("gbk"),
                    Some("bs"),
                    Some("del"),
                    Some("crlf"),
                ),
                cx,
            );
        });
    });
    assert_eq!(
        cx.update(|_window, app| pane.read(app).charset()),
        shellune_terminal::TerminalCharset::Gbk
    );
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(&[0xd6, 0xd0, 0xce, 0xc4, b'\r', b'\n'], cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| pane.read(app).visible_text())
            .iter()
            .any(|line| line == "中文"),
        "GBK output is decoded into the grid"
    );
    let before_custom = cx.update(|_window, app| pane.read(app).sent().len());
    cx.simulate_input("中");
    let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
    assert_eq!(
        &sent[before_custom..],
        &[0xd6, 0xd0],
        "typed text is encoded in the session encoding"
    );
    for (key, bytes) in [
        ("backspace", &b"\x08"[..]),
        ("delete", b"\x7f"),
        ("enter", b"\r\n"),
    ] {
        let before = cx.update(|_window, app| pane.read(app).sent().len());
        cx.simulate_keystrokes(key);
        let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
        assert_eq!(
            &sent[before.min(sent.len())..],
            bytes,
            "custom {key} sends {bytes:?}"
        );
    }

    // Switching back at run time resets partial state and decodes the next bytes
    // as UTF-8; already shown text stays as it is.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_charset(shellune_terminal::TerminalCharset::Gbk, cx);
            pane.feed_for_test(&[0xd6], cx);
            pane.set_charset(shellune_terminal::TerminalCharset::Utf8, cx);
            pane.feed_for_test("文\r\n".as_bytes(), cx);
        });
    });
    cx.run_until_parked();
    let visible = cx.update(|_window, app| pane.read(app).visible_text());
    assert!(
        visible.iter().any(|line| line == "中文") && visible.iter().any(|line| line == "文"),
        "switching encoding keeps old text and decodes new output: {visible:?}"
    );
    let before_utf8 = cx.update(|_window, app| pane.read(app).sent().len());
    cx.simulate_input("文");
    let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
    assert_eq!(&sent[before_utf8..], "文".as_bytes());

    // The terminal tools menu can switch the encoding of this session at run time (R2).
    redraw(cx);
    click(cx, "terminal.more");
    redraw(cx);
    assert!(cx.debug_bounds("terminal.more.charset.gbk").is_some());
    click(cx, "terminal.more.charset.gbk");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).charset()),
        shellune_terminal::TerminalCharset::Gbk
    );

    // A locale already repaired to UTF-8 by startup asks for no notice, while a
    // shell that really starts under a legacy locale names its decoder (R2). An
    // empty stronger variable keeps the host process's own locale out of the case.
    let locale = |value: &str| {
        vec![
            ("LC_ALL".to_owned(), String::new()),
            ("LC_CTYPE".to_owned(), String::new()),
            ("LANG".to_owned(), value.to_owned()),
        ]
    };
    assert_eq!(
        crate::app::terminal::local_shell_charset_repair(&locale("en_US.UTF-8")),
        None
    );
    assert_eq!(
        crate::app::terminal::local_shell_charset_repair(&locale("zh_CN.GBK")),
        Some(shellune_terminal::TerminalCharset::Gbk)
    );

    // A local shell whose effective locale is legacy offers a top notice; the
    // action selects the matching decoder for this session only (R2).
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.set_charset(shellune_terminal::TerminalCharset::Utf8, cx);
            pane.show_local_charset_notice(shellune_terminal::TerminalCharset::Gbk, cx);
        });
    });
    redraw(cx);
    assert!(cx.debug_bounds("terminal.charset_notice").is_some());
    click(cx, "terminal.charset_fix");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).charset()),
        shellune_terminal::TerminalCharset::Gbk
    );
    assert!(!cx.update(|_window, app| pane.read(app).charset_notice_visible()));
    assert!(cx.debug_bounds("terminal.charset_notice").is_none());
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(&[0xce, 0xc4, b'\r', b'\n'], cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| pane.read(app).visible_text())
            .iter()
            .any(|line| line == "文"),
        "the repaired session decodes its legacy output"
    );
}

#[gpui::test]
async fn the_everyday_copy_key_copies_a_selection_and_otherwise_interrupts(
    cx: &mut TestAppContext,
) {
    // Copy and paste are the everyday Ctrl+C / Ctrl+V (⌘C / ⌘V), like every other
    // application. With a selection, Ctrl+C copies it and drops the highlight; with
    // none, it is the program's interrupt.
    let (pane, cx) = pane_with("hello\r\n", cx);
    let keymap = Keymap::defaults(Platform::current());
    cx.update(|_window, app| crate::app::apply_keymap(app, &keymap));
    right_click(cx, "terminal.row.0");
    click(cx, "terminal.menu.select_all");
    cx.write_to_clipboard(ClipboardItem::new_string("before".to_owned()));

    cx.simulate_keystrokes("secondary-c");
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied.contains("hello"),
        "the selection was copied: {copied:?}"
    );
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "a copy sends nothing to the program"
    );

    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        vec![0x03],
        "with the selection gone, Ctrl+C interrupts"
    );

    cx.write_to_clipboard(ClipboardItem::new_string("pasted".to_owned()));
    cx.simulate_keystrokes("secondary-v");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        b"\x03pasted".to_vec(),
        "the everyday paste key pastes"
    );
}

#[gpui::test]
async fn nested_splits_keep_input_and_resize_on_the_active_pane(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).workspace().shells().is_empty()),
        "this test needs a local shell"
    );
    new_default_shell(cx);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.split_active_for_test(SplitAxis::LeftRight, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.split_active_for_test(SplitAxis::TopBottom, window, cx);
        });
    });
    cx.run_until_parked();

    let leaves = cx.update(|_window, app| view.read(app).active_leaf_sessions_for_test());
    assert_eq!(leaves.len(), 3, "one sideways split and one stacked split");
    assert!(leaves.iter().all(|id| id.is_some()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_tabs().len()),
        1,
        "the splits share one tab"
    );
    assert!(
        cx.debug_bounds("pane.active").is_some(),
        "the pane that receives input is marked"
    );
    let sessions: Vec<SessionId> = leaves.into_iter().flatten().collect();
    let (left, middle, bottom) = (sessions[0], sessions[1], sessions[2]);
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(bottom),
        "the newest pane is the active one"
    );

    cx.simulate_input("only-bottom");
    cx.run_until_parked();
    assert!(
        sent_text(cx, &view, bottom).contains("only-bottom"),
        "input reached the active pane"
    );
    assert!(
        sent_text(cx, &view, left).is_empty() && sent_text(cx, &view, middle).is_empty(),
        "the other panes did not receive it"
    );

    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_direction_for_test(Direction::Left, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).active_session()),
        Some(left)
    );
    cx.simulate_input("only-left");
    cx.run_until_parked();
    assert!(sent_text(cx, &view, left).contains("only-left"));
    assert!(
        !sent_text(cx, &view, middle).contains("only-left")
            && !sent_text(cx, &view, bottom).contains("only-left"),
        "moving focus left the other panes untouched"
    );

    let ratios = cx.update(|_window, app| view.read(app).layout_ratios_for_test());
    assert_eq!(ratios.len(), 2);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.resize_direction_for_test(Direction::Right, window, cx);
        });
    });
    let grown = cx.update(|_window, app| view.read(app).layout_ratios_for_test());
    assert_ne!(
        grown[0], ratios[0],
        "the sideways split around the active pane changed"
    );
    assert_eq!(grown[1], ratios[1], "the stacked split did not");

    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_direction_for_test(Direction::Right, window, cx);
            view.focus_direction_for_test(Direction::Down, window, cx);
            view.resize_direction_for_test(Direction::Down, window, cx);
        });
    });
    let stacked = cx.update(|_window, app| view.read(app).layout_ratios_for_test());
    assert_eq!(stacked[0], grown[0], "the sideways split stayed");
    assert_ne!(
        stacked[1], grown[1],
        "only the stacked split around the active pane changed"
    );

    cx.update(|_window, app| {
        view.update(app, |view, cx| view.close_session(middle, cx));
    });
    cx.run_until_parked();
    let remaining = cx.update(|_window, app| view.read(app).active_leaf_sessions_for_test());
    assert_eq!(remaining, vec![Some(left), Some(bottom)]);
    assert_eq!(
        cx.update(|_window, app| view.read(app).open_sessions().len()),
        2,
        "closing one pane left the other sessions running"
    );
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_direction_for_test(Direction::Left, window, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_input("still-left");
    cx.run_until_parked();
    assert!(
        sent_text(cx, &view, left).contains("still-left"),
        "the remaining pane still accepts input"
    );
    assert!(!sent_text(cx, &view, bottom).contains("still-left"));

    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.close_session(bottom, cx);
            view.close_session(left, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).home_is_shown_for_test()),
        "the last pane leaves the hosts home, with its shells and servers"
    );
    assert!(
        cx.debug_bounds("home.local").is_some()
            || cx.debug_bounds("hosts.new").is_some()
            || cx.debug_bounds("session.tab.new").is_some(),
        "the empty state names a next step"
    );
}

#[gpui::test]
async fn the_find_bar_walks_its_parts_activates_them_and_leaks_nothing(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with(&lines_with_needles(), cx);
    click(cx, "terminal.search");
    cx.simulate_input("needle");
    cx.run_until_parked();
    let before = sent_bytes(&pane, cx);
    use crate::app::terminal::SearchPart;

    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Query,
        "opening the bar starts on the query"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Previous,
        "Tab walks to the previous arrow"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Next
    );

    // Enter on the Next arrow steps the match, as Enter on the query does.
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 4
        }
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 2,
            total: 4
        },
        "Enter activates the part the keyboard is on"
    );

    // Away from the query, typing is spent on the bar: the query keeps its text and
    // the shell receives nothing.
    cx.simulate_keystrokes("x");
    cx.simulate_keystrokes("backspace");
    assert_eq!(
        search_state_of(&pane, cx).query,
        "needle",
        "away from the query no key edits it"
    );
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "and nothing reaches the shell"
    );

    // Space on the case switch toggles it.
    cx.simulate_keystrokes("tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Case
    );
    cx.simulate_keystrokes("space");
    assert!(
        search_state_of(&pane, cx).case_sensitive,
        "Space activates the switch"
    );

    // Shift+Tab walks backwards, and the walk wraps.
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Next
    );
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Query,
        "Shift+Tab walks backwards over the arrows to the query"
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_part_for_test()),
        SearchPart::Close,
        "Shift+Tab from the query wraps to the close button"
    );

    // Enter on close closes the bar; the keys are the shell's again.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        !search_state_of(&pane, cx).open,
        "activating the close button closes the bar"
    );
    cx.simulate_keystrokes("x");
    let mut expected = before.clone();
    expected.extend_from_slice(b"x");
    assert_eq!(
        sent_bytes(&pane, cx),
        expected,
        "after the bar closes, typing reaches the program"
    );

    // R2: whole-word, in-selection, wrap-around switches and this session's
    // in-memory query history share the same compact find bar.
    click(cx, "terminal.search");
    cx.run_until_parked();
    click(cx, "terminal.search.clear");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).query, "");
    cx.simulate_input("lin");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 40
        },
        "a substring matches every line"
    );
    click(cx, "terminal.search.whole_word");
    cx.run_until_parked();
    assert!(search_state_of(&pane, cx).whole_word);
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Empty,
        "whole word does not match the middle of needle"
    );
    cx.simulate_input("e");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 40
        },
        "whole-word line matches every line"
    );

    // Search inside the first visible row only: every row holds one `line`.
    let before_selection = search_state_of(&pane, cx).note;
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.select_row_for_test(0, 0, 39);
            cx.notify();
        });
    });
    click(cx, "terminal.search.selection");
    cx.run_until_parked();
    assert!(search_state_of(&pane, cx).in_selection);
    assert_ne!(
        search_state_of(&pane, cx).note,
        before_selection,
        "the selection narrows the matches"
    );
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 1
        }
    );
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.clear_selection_for_test();
            cx.notify();
        });
    });
    click(cx, "terminal.search.selection");
    cx.run_until_parked();
    assert!(!search_state_of(&pane, cx).in_selection);
    // Start again from the top of the matches for the wrap checks.
    click(cx, "terminal.search.clear");
    cx.run_until_parked();
    cx.simulate_input("line");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 40
        }
    );

    // Wrap-around: from the first match Previous reaches the last; with wrap off
    // the ends hold still instead.
    assert!(search_state_of(&pane, cx).wrap);
    click(cx, "terminal.search.previous");
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 40,
            total: 40
        }
    );
    click(cx, "terminal.search.wrap");
    cx.run_until_parked();
    assert!(!search_state_of(&pane, cx).wrap);
    click(cx, "terminal.search.next");
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 40,
            total: 40
        },
        "wrap off stops at the last match"
    );
    click(cx, "terminal.search.previous");
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 39,
            total: 40
        }
    );
    click(cx, "terminal.search.wrap");
    cx.run_until_parked();
    click(cx, "terminal.search.next");
    click(cx, "terminal.search.next");
    assert_eq!(
        search_state_of(&pane, cx).note,
        SearchNote::Position {
            position: 1,
            total: 40
        },
        "wrap on returns from the last match to the first"
    );

    // This session remembers queries in memory; ↑ recalls one and ↓ restores
    // the draft that was typed before browsing.
    click(cx, "terminal.search.clear");
    cx.run_until_parked();
    assert!(search_state_of(&pane, cx).history >= 1);
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).query, "line");
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&pane, cx).query,
        "",
        "Down restores the draft before the history entry"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!search_state_of(&pane, cx).open);
    cx.simulate_keystrokes("y");
    expected.extend_from_slice(b"y");
    assert_eq!(sent_bytes(&pane, cx), expected);
}

/// The shortcut starts the broadcast with every terminal of the tab and only those,
/// the picker cannot tick the remote desktop, and typing reaches the three SSH panes
/// and not the desktop. A pane cleared in the picker gets nothing more and loses its
/// mark; the keyboard starts, chooses and stops all of it (R1).
#[gpui::test]
async fn broadcast_input_reaches_the_chosen_terminals_and_never_the_desktop(
    cx: &mut TestAppContext,
) {
    let BroadcastTab {
        view,
        cx,
        ssh,
        panes,
        desktop,
        desktop_log,
        _scripts,
    } = broadcast_tab(cx);
    let key = broadcast_key();

    cx.simulate_keystrokes(&key);
    cx.run_until_parked();
    assert_eq!(
        broadcast_members(cx, &view),
        ssh,
        "every terminal of the tab is chosen, and the desktop is not"
    );
    assert!(cx.update(|_window, app| view.read(app).broadcast_picker_open_for_test()));
    for pane in &panes {
        assert!(broadcasting(cx, pane), "every member carries the mark");
    }
    // The desktop is the last row: it is listed, says why, and does not tick.
    assert!(cx.debug_bounds("broadcast.picker.note.3").is_some());
    cx.simulate_keystrokes("end space");
    cx.run_until_parked();
    assert!(cx.debug_bounds("broadcast.picker.box.3.off").is_some());
    assert_eq!(
        broadcast_members(cx, &view),
        ssh,
        "the desktop cannot be added"
    );
    assert!(cx.update(|_window, app| {
        !view
            .read(app)
            .broadcast_members_for_test(
                view.read(app)
                    .workspace()
                    .layout()
                    .active_tab_id()
                    .expect("a tab"),
            )
            .contains(&desktop)
    }));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).broadcast_picker_open_for_test()));

    let desktop_inputs = sent(&desktop_log).len();
    type_into_pane(cx, &panes[0], "ls");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    for (index, pane) in panes.iter().enumerate() {
        assert!(
            typed(cx, pane).ends_with("ls\r"),
            "SSH pane {index} received the command: {:?}",
            typed(cx, pane)
        );
    }
    assert_eq!(
        sent(&desktop_log).len(),
        desktop_inputs,
        "nothing typed reached the desktop"
    );
    // The pane with the keys says how far its input reaches; the others say they
    // receive it.
    assert!(cx.debug_bounds("pane.broadcast.focus").is_some());
    assert!(cx.debug_bounds("pane.broadcast.member").is_some());

    // Clearing the third SSH pane takes it out: no more input and no mark.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.choose_broadcast_for_test(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down down space escape");
    cx.run_until_parked();
    assert_eq!(broadcast_members(cx, &view), ssh[..2].to_vec());
    assert!(
        !broadcasting(cx, &panes[2]),
        "a cleared pane loses its mark"
    );
    let before = typed(cx, &panes[2]);
    focus_broadcast_pane(cx, &view, ssh[0]);
    type_into_pane(cx, &panes[0], "pwd");
    cx.run_until_parked();
    assert!(typed(cx, &panes[1]).ends_with("pwd"));
    assert_eq!(
        typed(cx, &panes[2]),
        before,
        "the cleared pane gets nothing"
    );

    // Two members are the least: clearing one more is refused, and says how to stop.
    cx.update(|window, app| {
        view.update(app, |view, cx| view.choose_broadcast_for_test(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down space");
    cx.run_until_parked();
    assert_eq!(broadcast_members(cx, &view), ssh[..2].to_vec());
    assert!(cx.debug_bounds("broadcast.picker.refused").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // The same key stops it, and the panes are on their own again.
    focus_broadcast_pane(cx, &view, ssh[0]);
    cx.simulate_keystrokes(&key);
    cx.run_until_parked();
    assert!(broadcast_members(cx, &view).is_empty());
    for pane in &panes {
        assert!(!broadcasting(cx, pane));
    }
    let second = typed(cx, &panes[1]);
    type_into_pane(cx, &panes[0], "id");
    cx.run_until_parked();
    assert_eq!(
        typed(cx, &panes[1]),
        second,
        "a stopped broadcast sends nothing"
    );

    // Across tabs, two connections to one host carry the numbers of the tab strip.
    let mut host = HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("a valid host");
    host.set_charset(Some("gbk"));
    host.set_backspace_mode(Some("bs"));
    host.set_delete_mode(Some("del"));
    host.set_enter_mode(Some("crlf"));
    let mut scripts = Vec::new();
    let mut singles = Vec::new();
    for _ in 0..2 {
        let mut script = shellune_ssh::ScriptedSession::new();
        let session = script.take_session();
        scripts.push(script);
        singles.push(cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.attach_live_remote_session_for_test(&host, session, cx)
            })
        }));
        cx.run_until_parked();
    }
    assert_eq!(
        cx.update(|_window, app| {
            view.read(app)
                .pane_of(singles[0])
                .expect("the SSH pane exists")
                .read(app)
                .input_policy()
        }),
        shellune_terminal::InputPolicy::from_names(
            Some("gbk"),
            Some("bs"),
            Some("del"),
            Some("crlf")
        ),
        "a pane created from a host uses that host's encoding and key mapping"
    );
    // The default workbench session menu exposes the same runtime encoding switch.
    redraw(cx);
    click(cx, "session.more");
    redraw(cx);
    assert!(cx.debug_bounds("session.more.charset.gbk").is_some());
    cx.simulate_keystrokes("end up up up up up up enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| {
            view.read(app)
                .pane_of(singles[1])
                .expect("the active SSH pane exists")
                .read(app)
                .charset()
        }),
        shellune_terminal::TerminalCharset::Utf8,
        "the workbench menu switches the session encoding"
    );
    focus_broadcast_pane(cx, &view, singles[1]);
    cx.simulate_keystrokes(&key);
    cx.run_until_parked();
    let (rows, strip) = cx.update(|_window, app| {
        let view = view.read(app);
        (
            view.broadcast_picker_rows_for_test(app),
            singles
                .iter()
                .map(|&id| view.tab_label(id).0)
                .collect::<Vec<_>>(),
        )
    });
    let listed = &rows[rows.len() - 2..];
    assert_ne!(strip[0], strip[1], "the strip numbers tabs of one name");
    assert_eq!(
        listed.iter().map(|row| row.0.clone()).collect::<Vec<_>>(),
        strip,
        "the picker names a tab as the strip does"
    );
    for (row, place) in listed
        .iter()
        .zip(["Tab 2 \u{b7} Pane 1", "Tab 3 \u{b7} Pane 1"])
    {
        assert!(row.1.starts_with(place), "the place of {row:?} is {place}");
    }
}

/// A local shell may send a Kitty image as a file on this computer; an SSH session
/// and a serial line may not, and the file is not read for them (R10).
#[gpui::test]
async fn kitty_images_read_local_files_only_in_a_local_pane(cx: &mut TestAppContext) {
    let path = kitty_pixels_on_disk("local-only");
    let tag = || EventTag::new(SessionId::new(), 0);

    // A real shell on a real PTY: the pane says the program runs here.
    let program = if cfg!(windows) { "cmd.exe" } else { "sh" };
    let shell = LocalShell::new("Test shell", program);
    {
        let session = shellune_terminal::LocalSession::spawn(&shell, GridSize::new(40, 10), None)
            .unwrap_or_else(|error| {
                panic!(
                    "the test needs a local shell ({program}) on a PTY to check that a local \
                     pane reads Kitty image files, but it could not be started: {error}"
                )
            });
        let local = cx.new(|pane_cx| {
            TerminalPane::from_local(
                shell,
                session,
                tag(),
                GridSize::new(40, 10),
                shellune_terminal::DEFAULT_FONT_SIZE,
                theme::Appearance::Dark,
                Locale::English,
                pane_cx,
            )
        });
        let lcx = mount_pane(&local, cx);
        assert!(
            lcx.update(|_window, app| local.read(app).allows_local_media_for_test()),
            "a local shell may name local files"
        );
        // `q=2`: nothing is answered, so the shell reads no reply as typed input.
        lcx.update(|_window, app| {
            local.update(app, |pane, cx| {
                pane.feed_for_test(&kitty_file(&path, "i=4,q=2"), cx);
            });
        });
        lcx.run_until_parked();
        redraw(lcx);
        assert_eq!(
            lcx.update(|_window, app| local.read(app).painted_images_for_test()),
            1,
            "the local file is drawn"
        );
        lcx.update(|_window, app| {
            local.update(app, |pane, cx| {
                let _ = pane.close(cx);
            });
        });
    }

    // A serial line: the device is not this computer.
    let (link, _device, _peer) = scripted_serial();
    let serial = cx.new(|pane_cx| {
        TerminalPane::start_serial_with(
            link,
            "COM9",
            "115200 8N1",
            false,
            tag(),
            GridSize::new(40, 10),
            shellune_terminal::DEFAULT_FONT_SIZE,
            theme::Appearance::Dark,
            Locale::English,
            pane_cx,
        )
    });
    let scx = mount_pane(&serial, cx);
    assert!(!scx.update(|_window, app| serial.read(app).allows_local_media_for_test()));
    let answer = written_while(scx, &serial, &kitty_file(&path, "i=4"));
    assert!(
        answer.starts_with("\x1b_Gi=4;EBADF:"),
        "a serial device is refused the file: {answer:?}"
    );
    assert_eq!(
        scx.update(|_window, app| serial.read(app).painted_images_for_test()),
        0
    );
    assert_eq!(
        scx.update(|_window, app| serial.read(app).stored_images_for_test()),
        (0, 0)
    );
    // A serial device may ask for received LF bytes to be shown as CRLF (R2).
    assert!(!scx.update(|_window, app| serial.read(app).serial_receive_lf_as_crlf()));
    scx.update(|_window, app| {
        serial.update(app, |pane, cx| {
            pane.set_serial_receive_lf_as_crlf(true);
            pane.feed_live_for_test(b"one\ntwo", cx);
        });
    });
    scx.run_until_parked();
    let rows = scx.update(|_window, app| serial.read(app).visible_text());
    assert_eq!(rows[0], "one");
    assert_eq!(
        rows[1], "two",
        "received LF starts the next row at column zero"
    );
    // Pixels a remote program sends itself are still drawn.
    scx.update(|_window, app| {
        serial.update(app, |pane, cx| {
            pane.feed_for_test(&kitty_rgba(8, 8, 120, "i=5,q=2"), cx);
        });
    });
    scx.run_until_parked();
    redraw(scx);
    assert_eq!(
        scx.update(|_window, app| serial.read(app).painted_images_for_test()),
        1,
        "a remote session still shows images sent inline"
    );

    // An SSH session, refused before it has even connected.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a probe port");
    let port = closed.local_addr().expect("its address").port();
    drop(closed);
    let request = shellune_ssh::ConnectRequest::new(
        "127.0.0.1",
        port,
        "nobody",
        shellune_core::AuthMethod::KeyFile {
            path: "no-such-key".to_owned(),
            passphrase: None,
        },
        shellune_ssh::PtySize::new(40, 10),
        shellune_ssh::KnownHostKey::Unknown,
    );
    let session = shellune_ssh::RemoteSession::connect(request);
    let remote = cx.new(|pane_cx| {
        TerminalPane::start_remote(
            session,
            tag(),
            "nobody@127.0.0.1",
            GridSize::new(40, 10),
            shellune_terminal::DEFAULT_FONT_SIZE,
            theme::Appearance::Dark,
            Locale::English,
            pane_cx,
        )
    });
    let rcx = mount_pane(&remote, cx);
    assert!(!rcx.update(|_window, app| remote.read(app).allows_local_media_for_test()));
    rcx.update(|_window, app| {
        remote.update(app, |pane, cx| {
            pane.feed_for_test(&kitty_file(&path, "i=4"), cx)
        });
    });
    rcx.run_until_parked();
    redraw(rcx);
    assert_eq!(
        rcx.update(|_window, app| remote.read(app).painted_images_for_test()),
        0,
        "an SSH session is refused the file"
    );
    assert_eq!(
        rcx.update(|_window, app| remote.read(app).stored_images_for_test()),
        (0, 0)
    );
    let _ = std::fs::remove_file(path);
}

#[gpui::test]
async fn a_plain_log_keeps_what_the_terminal_showed_and_never_the_unechoed_keys(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("", cx);
    let dir = log_dir("pane-plain");
    let path = dir.join("pane.log");
    let started = cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.start_log(&path, shellune_terminal::LogFormat::Plain, cx)
        })
    });
    assert_eq!(started, Ok(()));
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(b"\x1b[32mok\x1b[0m done\r\n", cx);
            // Typed without an echo: the program never showed it.
            pane.type_text("hunter2", cx);
            pane.feed_for_test(b"next line\r\n", cx);
        });
    });
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "the keys did reach the program"
    );
    let report = cx
        .update(|_window, app| pane.update(app, |pane, cx| pane.stop_log(cx)))
        .expect("a log was running");
    assert_eq!(report.error, None);
    let text = std::fs::read_to_string(&path).expect("the log was written");
    assert_eq!(text, "ok done\nnext line\n");
    assert!(!text.contains("hunter2"), "unechoed keys are never logged");
    assert!(cx.update(|_window, app| pane.read(app).logging().is_none()));
    let _ = std::fs::remove_dir_all(dir);
}

/// The page of recorded sessions has the title of every page, names only what is not
/// whole, and counts only what a search found.
#[gpui::test]
async fn the_session_logs_name_only_a_recording_that_went_wrong(cx: &mut TestAppContext) {
    use shellune_storage::session_logs::{LogEntry, LogOutcome, SessionLogs};
    let dir = TempDir::new("session-logs-page");
    let outcomes = [
        (LogOutcome::Saved, false),
        (LogOutcome::Partial(512), true),
        (LogOutcome::Unfinished, true),
        (LogOutcome::Failed, true),
    ];
    let entries = outcomes
        .iter()
        .enumerate()
        .map(|(index, (outcome, _))| LogEntry {
            source: format!("web-{index}"),
            target: "deploy@192.0.2.24".to_owned(),
            proxy_host_id: None,
            started_at: 1_700_000_000 - index as u64,
            path: dir.path().join(format!("{index}.log")),
            raw: false,
            outcome: *outcome,
        })
        .collect();
    SessionLogs::update(&dir.path(), |logs| logs.entries = entries).expect("the list is written");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let (view, cx) = hosts_view(cx, dir.store());
    for narrow in [false, true] {
        if narrow {
            cx.simulate_resize(size(px(720.0), px(480.0)));
        }
        redraw(cx);
        let title = title_in_page(cx);
        cx.update(|_, app| view.update(app, |view, cx| view.open_session_logs(None, cx)));
        cx.run_until_parked();
        assert_eq!(title_in_page(cx), title, "narrow: {narrow}");
        for (index, (outcome, marked)) in outcomes.iter().enumerate() {
            let state: &'static str = format!("logs.status.{index}").leak();
            assert_eq!(cx.debug_bounds(state).is_some(), *marked, "{outcome:?}");
        }
        assert!(cx.debug_bounds("header.count").is_none(), "nothing narrows");
        // R4: Session Logs list view omits the empty-shell action footer.
        assert!(cx.debug_bounds("logs.back").is_none());
        assert!(cx.debug_bounds("logs.open").is_none());
        type_here(cx, "web-3");
        redraw(cx);
        assert!(cx.debug_bounds("header.count").is_some());
        assert!(cx.debug_bounds("logs.row.1").is_none());
        click(cx, "logs.close");
    }
}

/// A password a device echoes back is masked in the log; a step whose text never
/// comes fails at its timeout, says which step and why above the grid, and nothing of
/// the later steps is sent; a session that ends stops the script (R3).
#[gpui::test]
async fn a_login_script_masks_an_echoed_password_and_stops_at_a_step_that_never_matches(
    cx: &mut TestAppContext,
) {
    use crate::app::automation::{ScriptFailure, ScriptStatus};

    let (pane, cx) = pane_with("", cx);
    let tag = cx.update(|_window, app| pane.read(app).tag());
    let credential = shellune_core::CredentialId::new();
    let dir = TempDir::new("login-script-mask");
    let log_path = dir.path().join("masked.log");
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.start_log(&log_path, shellune_terminal::LogFormat::Plain, cx)
                .expect("the log starts");
            pane.install_automation(
                vec![
                    vault_step("Password:", credential),
                    text_step("never-appears", "second", 3),
                    text_step("$", "third", 3),
                ],
                &[],
                cx,
            );
            pane.start_login_script(cx);
        });
    });
    cx.run_until_parked();
    let feed = |cx: &mut VisualTestContext, bytes: &[u8]| {
        let bytes = bytes.to_vec();
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.adopt_events(tag, vec![SourceEvent::Data(bytes)], cx);
            });
        });
        cx.run_until_parked();
    };
    feed(cx, b"Password: ");
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "nothing is sent before the vault hands the password over"
    );
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.deliver_login_secret(0, Some(shellune_core::SecretString::new("pa55-echoed")), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        b"pa55-echoed\r".to_vec()
    );
    assert!(matches!(
        script_status(cx, &pane),
        Some(ScriptStatus::Running {
            step: 2,
            total: 3,
            ..
        })
    ));
    redraw(cx);
    assert!(cx.debug_bounds("terminal.login").is_some());
    assert!(cx.debug_bounds("terminal.login.cancel").is_some());
    // The device echoes the password back.
    feed(cx, b"pa55-echoed\r\nmotd\r\n");

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(3_100));
    cx.run_until_parked();
    assert_eq!(
        script_status(cx, &pane),
        Some(ScriptStatus::Failed {
            step: 2,
            total: 3,
            reason: ScriptFailure::TimedOut { secs: 3 }
        })
    );
    redraw(cx);
    assert!(cx.debug_bounds("terminal.login.dismiss").is_some());
    feed(cx, b"never-appears\r\n$ ");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        b"pa55-echoed\r".to_vec(),
        "no later step is sent after the failure"
    );
    click(cx, "terminal.login.dismiss");
    // (GPUI keeps the bounds of a selector once drawn, so the model is asked.)
    assert!(!cx.update(|_window, app| pane.read(app).login_strip_shown_for_test()));

    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            let _ = pane.stop_log(cx);
        });
    });
    let logged = std::fs::read_to_string(&log_path).expect("the log was written");
    assert!(logged.contains("******"), "{logged:?}");
    assert!(!logged.contains("pa55-echoed"), "{logged:?}");

    // A session that ends stops a waiting step.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.install_automation(vec![text_step("never", "x", 30)], &[], cx);
            pane.start_login_script(cx);
            pane.adopt_events(tag, vec![SourceEvent::Lost("reset".to_owned())], cx);
        });
    });
    cx.run_until_parked();
    let status = script_status(cx, &pane);
    assert!(
        matches!(
            status,
            Some(ScriptStatus::Failed {
                step: 1,
                reason: ScriptFailure::SessionEnded,
                ..
            })
        ),
        "{status:?}"
    );
}
