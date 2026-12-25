//! AI x terminal linkage wired into the app (T6): the preferences the linkage added,
//! shell integration for local and SSH sessions (R1), clickable file paths (R6) and
//! their settings.

use super::*;
use crate::app::copy::terminal_linkage_ux::terminal_linkage_for;
use crate::app::path_open::OpenPlan;
use crate::app::terminal::{IntegrationStatus, REMOTE_BOOTSTRAP_QUIET, looks_like_shell_prompt};

/// The modifier that opens links on this platform.
fn link_modifier() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Modifiers::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Modifiers::default()
        }
    }
}

/// The centre of one cell of the visible terminal.
fn cell_point(
    cx: &mut VisualTestContext,
    pane: &Entity<TerminalPane>,
    row: usize,
    column: usize,
) -> gpui::Point<Pixels> {
    let cell = cx.update(|_window, app| pane.read(app).cell_size());
    let viewport = bounds_of(cx, "terminal.viewport");
    point(
        viewport.origin.x + px(cell.width * (column as f32 + 0.5)),
        viewport.origin.y + px(cell.height * (row as f32 + 0.5)),
    )
}

fn linkage_preferences() -> shellune_storage::Preferences {
    let mut policy = shellune_core::tool_policy::ToolPolicy::default();
    policy.deny.push("rm -rf".to_owned());
    shellune_storage::Preferences {
        shell_integration: Some(false),
        ai_failure_hint: Some(false),
        ai_redact_context: Some(false),
        tool_policy: Some(policy),
        external_editor: Some("code -g {path}:{line}:{col}".to_owned()),
        ..shellune_storage::Preferences::default()
    }
}

fn use_default_preferences(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn linkage_preferences_terminal_settings_and_narrow_fit(cx: &mut TestAppContext) {
    let dir = TempDir::new("linkage-prefs-and-settings");
    let (view, cx) = settings_view(cx, &dir);

    // 1) A file that never had linkage prefs writes none; existing ones survive unrelated saves.
    use_default_preferences(cx, &view);
    let fresh = cx.update(|_window, app| view.read(app).current_preferences_for_test());
    assert_eq!(fresh.shell_integration, None);
    assert_eq!(fresh.ai_failure_hint, None);
    assert_eq!(fresh.ai_redact_context, None);
    assert_eq!(fresh.tool_policy, None);
    assert_eq!(fresh.external_editor, None);
    assert!(cx.update(|_window, app| view.read(app).ai_redact_context()));

    let saved = linkage_preferences();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&saved, cx);
        });
    });
    assert!(!cx.update(|_window, app| view.read(app).ai_redact_context()));
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_terminal_scrollback(12_345, cx));
    });
    cx.run_until_parked();
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(on_disk.terminal_scrollback, Some(12_345));
    assert_eq!(on_disk.shell_integration, saved.shell_integration);
    assert_eq!(on_disk.ai_failure_hint, saved.ai_failure_hint);
    assert_eq!(on_disk.ai_redact_context, saved.ai_redact_context);
    assert_eq!(on_disk.tool_policy, saved.tool_policy);
    assert_eq!(on_disk.external_editor, saved.external_editor);

    // 2) Terminal settings page toggles shell integration and saves external editor command.
    use_default_preferences(cx, &view);
    click(cx, "settings.category.terminal");
    scroll_fully_into_view(cx, "settings.scroll", "settings.shell_integration");
    assert!(cx.update(|_window, app| view.read(app).shell_integration_enabled_for_test()));
    click(cx, "settings.shell_integration");
    assert!(!cx.update(|_window, app| view.read(app).shell_integration_enabled_for_test()));
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(on_disk.shell_integration, Some(false));

    scroll_fully_into_view(cx, "settings.scroll", "settings.external_editor.input");
    type_into(cx, "settings.external_editor.input", "subl {path}:{line}");
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(
        on_disk.external_editor.as_deref(),
        Some("subl {path}:{line}")
    );

    scroll_fully_into_view(cx, "settings.scroll", "settings.shell_integration");
    click(cx, "settings.shell_integration");
    let on_disk = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(on_disk.shell_integration, Some(true));

    // 3) Both rows fit 720x480 narrow window in English and Chinese.
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    for locale in [Locale::English, Locale::Chinese] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                cx.notify();
            });
        });
        redraw(cx);
        let window = cx.update(|window, _app| window.viewport_size());
        for row in [
            "settings.row.shell-integration",
            "settings.row.external-editor",
        ] {
            scroll_fully_into_view(cx, "settings.scroll", row);
            let bounds = bounds_of(cx, row);
            assert!(
                bounds.origin.x >= px(0.0) && bounds.right() <= window.width + px(0.5),
                "{row} overflows the window in {locale:?}: {bounds:?}"
            );
            let scroll = bounds_of(cx, "settings.scroll");
            assert!(
                bounds.right() <= scroll.right() + px(0.5),
                "{row} is wider than the page in {locale:?}: {bounds:?} in {scroll:?}"
            );
        }
        assert_inside_box(
            bounds_of(cx, "settings.external_editor.input"),
            bounds_of(cx, "settings.row.external-editor"),
            "the editor field",
        );
    }
}

#[gpui::test]
async fn the_block_panel_says_why_a_shell_reports_no_blocks(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("$ ", cx);
    cx.update(|_window, app| {
        pane.update(app, |pane, _cx| {
            pane.apply_presentation(shellune_core::TerminalMode::Integrated);
        });
    });
    for locale in [Locale::English, Locale::Chinese] {
        let linkage = terminal_linkage_for(locale);
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.set_locale(locale, cx));
        });
        for (status, expected) in [
            (IntegrationStatus::LocalOff, linkage.blocks_integration_off),
            (
                IntegrationStatus::Unsupported,
                linkage.blocks_integration_unsupported,
            ),
            (
                IntegrationStatus::InstallFailed,
                linkage.blocks_integration_install_failed,
            ),
            (
                IntegrationStatus::RemoteOff,
                linkage.blocks_remote_integration_off,
            ),
            (
                IntegrationStatus::RemoteSkipped,
                linkage.blocks_remote_integration_skipped,
            ),
            (
                IntegrationStatus::Loaded,
                locale.strings().terminal_no_blocks,
            ),
            (
                IntegrationStatus::Unknown,
                locale.strings().terminal_no_blocks,
            ),
        ] {
            cx.update(|_window, app| {
                pane.update(app, |pane, cx| pane.set_integration_status(status, cx));
            });
            assert_eq!(
                cx.update(|_window, app| pane.read(app).integration_note_for_test()),
                Some(expected),
                "{status:?} in {locale:?}"
            );
        }
        // The not-integrated words differ from the failure words, and a failed
        // script write is not reported as an unsupported shell.
        assert_ne!(
            linkage.blocks_integration_off,
            locale.strings().terminal_blocks_failed
        );
        assert_ne!(
            linkage.blocks_integration_install_failed,
            linkage.blocks_integration_unsupported
        );
    }
}

#[test]
fn a_covered_shell_whose_scripts_could_not_be_written_is_reported_as_a_failure() {
    use crate::app::view::local_integration_status;
    assert_eq!(
        local_integration_status(false, false, true, "/bin/zsh"),
        IntegrationStatus::LocalOff
    );
    assert_eq!(
        local_integration_status(true, true, false, "/bin/zsh"),
        IntegrationStatus::Loaded
    );
    for program in ["/bin/zsh", "/usr/bin/bash", "fish"] {
        assert_eq!(
            local_integration_status(true, false, true, program),
            IntegrationStatus::InstallFailed,
            "{program}"
        );
    }
    // A shell the integration does not cover stays unsupported, write or no write.
    assert_eq!(
        local_integration_status(true, false, true, "/bin/sh"),
        IntegrationStatus::Unsupported
    );
    assert_eq!(
        local_integration_status(true, false, false, "/bin/sh"),
        IntegrationStatus::Unsupported
    );
}

#[test]
fn only_a_shell_prompt_takes_the_ssh_integration_line() {
    for prompt in [
        "$ ",
        "deploy@web:~$ ",
        "root@web:/# ",
        "host% ",
        "PS /> ",
        "~/src \u{276f} ",
    ] {
        assert!(looks_like_shell_prompt(prompt), "{prompt:?}");
    }
    for prompt in [
        "",
        "Password: ",
        "[sudo] password for deploy: ",
        "Enter passphrase for key '/home/deploy/.ssh/id_ed25519': ",
        "请输入密码",
        "Press Enter to continue",
        "Hit any key to continue >",
        "Opt> ",
        "Last login: Tue Dec 15 10:00:00 2026",
        "Login:",
    ] {
        assert!(!looks_like_shell_prompt(prompt), "{prompt:?}");
    }
}

#[gpui::test]
async fn a_local_shell_starts_with_the_integration_only_when_the_switch_is_on(
    cx: &mut TestAppContext,
) {
    let (view, cx, dir) = dialog_view(cx, Vec::new());
    let Some(program) = cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .selected_shell()
            .map(|shell| shell.program().to_owned())
    }) else {
        eprintln!("skipped: this machine lists no local shell");
        return;
    };
    let covered = shellune_terminal::IntegratedShell::from_program(&program);

    for (switch, expected) in [
        (Some(false), IntegrationStatus::LocalOff),
        (
            None,
            if covered.is_some() {
                IntegrationStatus::Loaded
            } else {
                IntegrationStatus::Unsupported
            },
        ),
    ] {
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.use_saved_preferences_for_test(
                    &shellune_storage::Preferences {
                        shell_integration: switch,
                        ..shellune_storage::Preferences::default()
                    },
                    cx,
                );
            });
        });
        go(cx, crate::app::actions::GoToLocalShells);
        let Some(id) = start_local_session(cx, &view) else {
            eprintln!("skipped: no local shell could start");
            return;
        };
        let pane = cx
            .update(|_window, app| view.read(app).pane_of(id).cloned())
            .expect("the local shell has a terminal");
        assert_eq!(
            cx.update(|_window, app| pane.read(app).integration_status_for_test()),
            expected,
            "switch {switch:?} with {program}"
        );
    }
    // The scripts went into this window's own data directory, never the user's.
    if covered.is_some_and(|shell| shell.needs_scripts()) {
        assert!(
            dir.path()
                .join(shellune_terminal::shell_integration::DIRECTORY_NAME)
                .is_dir(),
            "the scripts are written under the data directory"
        );
    }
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
    let selector: &'static str = Box::leak(format!("hosts.connect.{index}").into_boxed_str());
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

#[gpui::test]
async fn a_local_path_lights_up_with_the_modifier_and_opens_in_the_editor_or_the_system(
    cx: &mut TestAppContext,
) {
    let files = TempDir::new("linkage-paths");
    std::fs::create_dir_all(files.path().join("src")).expect("src");
    std::fs::write(files.path().join("src").join("notes.rs"), "fn main() {}\n").expect("file");
    let dir = TempDir::new("linkage-paths-view");
    let (view, cx) = sync_window(
        cx,
        &dir,
        &Arc::new(shellune_storage::MemorySecrets::new()),
        Destination::LocalShells,
    );
    use_default_preferences(cx, &view);
    let cwd = crate::app::files::local_os_to_protocol(&files.path());
    let content = format!(
        "\x1b]7;file://{cwd}\x07\x1b[2J\x1b[Hsee src/notes.rs:3:5 and src/gone.rs:1 now\r\n"
    );
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(content.as_bytes(), Some(window), cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("a terminal");
    let hovered = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| pane.read(app).hovered_link_for_test().map(str::to_owned))
    };
    let opened = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).opened_paths_for_test().to_vec())
    };
    let target = files.path().join("src").join("notes.rs");

    let row = cx
        .update(|_window, app| pane.read(app).visible_text())
        .iter()
        .position(|line| line.starts_with("see src/"))
        .expect("the output is on screen");

    // Without the modifier the path is plain text.
    let on_path = cell_point(cx, &pane, row, 8);
    cx.simulate_mouse_move(on_path, None, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(hovered(cx), None);
    cx.simulate_click(on_path, Modifiers::default());
    cx.run_until_parked();
    assert!(opened(cx).is_empty());

    // With it, the existing file is underlined and a click opens it.
    cx.simulate_mouse_move(on_path, None, link_modifier());
    cx.run_until_parked();
    assert_eq!(hovered(cx), Some(target.to_string_lossy().into_owned()));
    cx.simulate_click(on_path, link_modifier());
    cx.run_until_parked();
    assert_eq!(opened(cx), vec![OpenPlan::System(target.clone())]);

    // A path that does not exist is not a link.
    let on_missing = cell_point(cx, &pane, row, 28);
    cx.simulate_mouse_move(on_missing, None, link_modifier());
    cx.run_until_parked();
    assert_eq!(hovered(cx), None);
    cx.simulate_click(on_missing, link_modifier());
    cx.run_until_parked();
    assert_eq!(opened(cx).len(), 1, "a missing file opens nothing");

    // With an editor command, the editor gets the file, line and column.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_external_editor_for_test("code -g {path}:{line}:{col}", cx);
        });
    });
    cx.simulate_mouse_move(on_path, None, link_modifier());
    cx.simulate_click(on_path, link_modifier());
    cx.run_until_parked();
    assert_eq!(
        opened(cx).last(),
        Some(&OpenPlan::Editor {
            program: "code".to_owned(),
            args: vec!["-g".to_owned(), format!("{}:3:5", target.to_string_lossy())],
        })
    );
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "no path interaction reached the shell"
    );
}

#[gpui::test]
async fn without_a_reported_directory_a_relative_local_path_is_not_guessed(
    cx: &mut TestAppContext,
) {
    // The shell starts in `files`, where `notes.rs` exists, but never reports a
    // directory (no OSC 7): it may have moved since, so the relative name is not a
    // link. The absolute path of the same file still is.
    let files = TempDir::new("linkage-no-cwd");
    std::fs::write(files.path().join("notes.rs"), "fn main() {}\n").expect("file");
    let dir = TempDir::new("linkage-no-cwd-view");
    let (view, cx) = sync_window(
        cx,
        &dir,
        &Arc::new(shellune_storage::MemorySecrets::new()),
        Destination::LocalShells,
    );
    use_default_preferences(cx, &view);
    let absolute = files.path().join("notes.rs");
    let content = format!(
        "\x1b[2J\x1b[Hsee notes.rs:2 here\r\nand {}:2\r\n",
        absolute.to_string_lossy()
    );
    let shell = LocalShell::new("sh", "sh").with_cwd(Some(files.path().to_path_buf()));
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_shell_for_test(shell, content.as_bytes(), Some(window), cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("a terminal");
    let text = cx.update(|_window, app| pane.read(app).visible_text());
    let row = text
        .iter()
        .position(|line| line.starts_with("see notes.rs"))
        .expect("the output is on screen");

    let on_relative = cell_point(cx, &pane, row, 6);
    cx.simulate_mouse_move(on_relative, None, link_modifier());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).hovered_link_for_test().map(str::to_owned)),
        None
    );
    cx.simulate_click(on_relative, link_modifier());
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).opened_paths_for_test().is_empty()),
        "a relative path without a reported directory opens nothing"
    );

    #[cfg(unix)]
    {
        let on_absolute = cell_point(cx, &pane, row + 1, 6);
        cx.simulate_mouse_move(on_absolute, None, link_modifier());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, app| pane.read(app).hovered_link_for_test().map(str::to_owned)),
            Some(absolute.to_string_lossy().into_owned())
        );
    }
}

#[gpui::test]
async fn an_ssh_path_click_reveals_the_file_in_the_session_file_view(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = FileAnswers::accepting();
    let channel = answers.clone();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(channel), cx);
        });
    });
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote terminal");
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(
                b"\x1b]7;file://web/srv/app\x07\x1b[2J\x1b[Herror at lib/run.py:12 here\r\n",
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).files_open_for_test(id)));

    let on_path = cell_point(cx, &pane, 0, 11);
    cx.simulate_mouse_move(on_path, None, link_modifier());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).hovered_link_for_test().map(str::to_owned)),
        Some("/srv/app/lib/run.py".to_owned())
    );
    cx.simulate_click(on_path, link_modifier());
    cx.run_until_parked();

    assert!(
        cx.update(|_window, app| view.read(app).files_open_for_test(id)),
        "the file view opens"
    );
    let listed = answers
        .requests()
        .iter()
        .rev()
        .find_map(|request| match request {
            shellune_core::BrowseRequest::List { request, path } => Some((*request, path.clone())),
            _ => None,
        });
    let (number, path) = listed.expect("the file's directory is listed");
    assert_eq!(path, "/srv/app/lib");
    answers.reply(
        number,
        "/srv/app/lib",
        &[
            ("other.py", shellune_core::FileKind::File),
            ("run.py", shellune_core::FileKind::File),
        ],
    );
    pump_files(cx, &view);
    assert_eq!(
        cx.update(|_window, app| view
            .read(app)
            .files_selected_for_test(id, FileSource::Remote)),
        Some("run.py".to_owned()),
        "the clicked file is selected"
    );
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "no path interaction reached the shell"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn local_split_and_duplicate_use_only_the_source_directory(cx: &mut TestAppContext) {
    let (view, cx, dir) = dialog_view(cx, Vec::new());
    let target = dir.path().join("中文 project");
    std::fs::create_dir(&target).unwrap();
    // Write the observed working directory to a file, independently of the
    // terminal transcript and without passing a command through the PTY.
    let observed = dir.path().join("observed");
    let shell = LocalShell::new("Probe", "/bin/sh")
        .with_args(["-c", r#"pwd -P > "$PROBE_OUTPUT""#])
        .with_env([shellune_core::ShellEnvVar::new(
            "PROBE_OUTPUT",
            observed.to_string_lossy(),
        )])
        .with_cwd(Some(dir.path()));
    let attach = |path: &std::path::Path, cx: &mut VisualTestContext| {
        let report = format!("\x1b]7;file://localhost{}\x07", path.display());
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.attach_local_shell_for_test(shell.clone(), report.as_bytes(), Some(window), cx)
            })
        })
    };
    let first = attach(&target, cx);
    attach(&dir.path(), cx);
    let check = |expected: &std::path::Path, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let expected = expected.canonicalize().unwrap();
        assert!(
            wait_for(|| std::fs::read_to_string(&observed)
                .is_ok_and(|s| std::path::Path::new(s.trim_end()) == expected)),
            "expected {expected:?}, got {:?}",
            std::fs::read_to_string(&observed)
        );
        std::fs::remove_file(&observed).unwrap();
    };
    cx.update(|window, app| view.update(app, |v, cx| v.duplicate_session(first, window, cx)));
    check(&target, cx);
    for axis in [
        shellune_core::SplitAxis::LeftRight,
        shellune_core::SplitAxis::TopBottom,
    ] {
        let origin = attach(&target, cx);
        cx.update(|window, app| {
            view.update(app, |v, cx| v.split_active_for_test(axis, window, cx))
        });
        check(&target, cx);
        let original = cx
            .update(|_, app| view.read(app).shell_of_session_for_test(origin))
            .unwrap();
        assert_eq!(original.cwd(), Some(dir.path().as_path()));
    }
    std::fs::remove_dir(&target).unwrap();
    cx.update(|window, app| view.update(app, |v, cx| v.duplicate_session(first, window, cx)));
    check(&dir.path(), cx);
}

fn open_block_editor(
    view: &Entity<ShelluneView>,
    id: SessionId,
    cx: &mut VisualTestContext,
) -> Entity<TerminalPane> {
    let pane = cx.update(|_, app| view.read(app).pane_for_test(id).unwrap().clone());
    cx.update(|_, app| {
        pane.update(app, |pane, cx| {
            pane.set_presentation(TerminalMode::Integrated, cx);
            if pane.command_blocks().is_empty() {
                let mut bytes = block_bytes("ls previous", "not found", "133;D;1");
                bytes.extend(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
                pane.feed_for_test(&bytes, cx);
            } else {
                pane.feed_for_test(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07", cx);
            }
            let block = pane.command_blocks()[0].id;
            pane.open_block_details_for_test(block, cx);
        })
    });
    cx.run_until_parked();
    click(cx, "terminal.block.detail.more");
    click(cx, "terminal.block.detail.edit");
    assert!(cx.debug_bounds("block.draft.editor").is_some());
    pane
}

#[gpui::test]
fn block_draft_editor_actions_confirmation_guards_and_isolation(cx: &mut TestAppContext) {
    // 1) Cancel / Insert / Run (including narrow Chinese Comfortable fit), prompt recheck,
    //    reviewed-text confirmation binding, and copy-only after switch/disconnect.
    {
        let (view, vcx) = remote_view(cx);
        let id = live_remote(vcx, &view);

        // Narrow Chinese Comfortable layout + Cancel / Run distinctness.
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                v.set_capture_locale(Locale::Chinese, cx);
                v.set_zoom_for_test(Zoom::Comfortable, cx);
            })
        });
        vcx.run_until_parked();
        for (idx, (action, appended)) in [
            ("block.draft.cancel", ""),
            ("block.draft.run", "ls new-dir\r"),
        ]
        .into_iter()
        .enumerate()
        {
            let pane = open_block_editor(&view, id, vcx);
            let before = sent_bytes(&pane, vcx);
            if idx == 0 {
                vcx.simulate_resize(narrow_window());
                vcx.run_until_parked();
                redraw(vcx);
                for key in [
                    "block.draft.cancel",
                    "block.draft.insert",
                    "block.draft.run",
                    "block.draft.copy",
                ] {
                    assert_fits_inside(bounds_of(vcx, key), narrow_window(), key);
                }
            }
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    assert_eq!(v.block_draft_for_test(cx).as_deref(), Some("ls previous"));
                    v.edit_block_draft_for_test("ls new-dir", cx);
                })
            });
            vcx.run_until_parked();
            assert_eq!(sent_bytes(&pane, vcx), before);
            click(vcx, action);
            assert_eq!(
                sent_bytes(&pane, vcx),
                [before.as_slice(), appended.as_bytes()].concat()
            );
            assert!(
                vcx.update(|_, app| view.read(app).block_draft_for_test(app))
                    .is_none()
            );
            if idx == 0 {
                vcx.update(|_, app| {
                    view.update(app, |v, cx| {
                        v.set_capture_locale(Locale::English, cx);
                        v.set_zoom_for_test(Zoom::Regular, cx);
                    })
                });
                vcx.simulate_resize(design_window());
                vcx.run_until_parked();
                redraw(vcx);
            }
        }

        // Multiline confirmation is bound to reviewed text; editing requires fresh confirmation.
        {
            let pane = open_block_editor(&view, id, vcx);
            let before = sent_bytes(&pane, vcx);
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    v.edit_block_draft_for_test("echo a\necho b", cx)
                })
            });
            vcx.run_until_parked();
            click(vcx, "block.draft.run");
            assert_eq!(before, sent_bytes(&pane, vcx));
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    v.edit_block_draft_for_test("echo c\necho d\n", cx)
                })
            });
            vcx.run_until_parked();
            click(vcx, "block.draft.run");
            assert_eq!(before, sent_bytes(&pane, vcx));
            click(vcx, "block.draft.confirm");
            assert_eq!(
                sent_bytes(&pane, vcx),
                [before.as_slice(), b"echo c\recho d\r"].concat()
            );
        }

        // Copy-only after switching tabs or disconnecting.
        for disconnect in [false, true] {
            show_remote_terminal(vcx, &view, id);
            let pane = open_block_editor(&view, id, vcx);
            let before = sent_bytes(&pane, vcx);
            vcx.update(|window, app| {
                view.update(app, |v, cx| {
                    assert!(v.draft_ready_for_test(cx));
                    if disconnect {
                        v.simulate_remote_drop_for_test(
                            id,
                            shellune_core::SessionFailure::AuthenticationFailed,
                            cx,
                        );
                    } else {
                        v.attach_local_session_for_test(b"", Some(window), cx);
                    }
                    assert!(!v.draft_ready_for_test(cx));
                    v.edit_block_draft_for_test("echo keep", cx);
                })
            });
            vcx.run_until_parked();
            click(vcx, "block.draft.copy");
            assert_eq!(
                vcx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
                    .as_deref(),
                Some("echo keep")
            );
            assert_eq!(sent_bytes(&pane, vcx), before);
            vcx.simulate_keystrokes("escape");
            vcx.run_until_parked();
        }
    }
    close_test_windows(cx);

    // 2) Draft editor Insert action (no CR), prompt recheck, and two-window keyboard isolation.
    let (source, pane, initial) = {
        let (view, vcx) = remote_view(cx);
        let id = live_remote(vcx, &view);
        let pane = open_block_editor(&view, id, vcx);
        let before = sent_bytes(&pane, vcx);
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                assert_eq!(v.block_draft_for_test(cx).as_deref(), Some("ls previous"));
                v.edit_block_draft_for_test("ls new-dir", cx);
            })
        });
        vcx.run_until_parked();
        assert_eq!(sent_bytes(&pane, vcx), before);
        click(vcx, "block.draft.insert");
        assert_eq!(
            sent_bytes(&pane, vcx),
            [before.as_slice(), b"ls new-dir"].concat()
        );
        assert!(
            vcx.update(|_, app| view.read(app).block_draft_for_test(app))
                .is_none()
        );
        let pane = open_block_editor(&view, id, vcx);
        let initial = sent_bytes(&pane, vcx);
        (view, pane, initial)
    };
    let (other, vcx) = remote_view(cx);
    let id = live_remote(vcx, &other);
    // Prompt recheck after multiline confirmation refuses send when prompt is dirty.
    {
        let target = open_block_editor(&other, id, vcx);
        let before = sent_bytes(&target, vcx);
        vcx.update(|_, app| {
            other.update(app, |v, cx| {
                v.edit_block_draft_for_test("echo a\necho b", cx)
            })
        });
        vcx.run_until_parked();
        click(vcx, "block.draft.run");
        assert_eq!(sent_bytes(&target, vcx), before);
        assert!(vcx.debug_bounds("block.draft.confirm").is_some());
        vcx.update(|_, app| target.update(app, |p, cx| p.feed_for_test(b"other input", cx)));
        vcx.run_until_parked();
        assert!(!vcx.update(|_, app| other.read(app).draft_ready_for_test(app)));
        click(vcx, "block.draft.copy");
        assert_eq!(sent_bytes(&target, vcx), before);
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, app| other.read(app).block_draft_for_test(app))
                .is_none()
        );
    }
    focus_broadcast_pane(vcx, &other, id);
    let target = vcx.update(|_, app| other.read(app).pane_for_test(id).unwrap().clone());
    let before = sent_bytes(&target, vcx);
    vcx.simulate_keystrokes("x enter escape");
    vcx.run_until_parked();
    assert_eq!(sent_bytes(&pane, vcx), initial);
    assert_eq!(
        vcx.update(|_, app| source.read(app).block_draft_for_test(app))
            .as_deref(),
        Some("ls previous")
    );
    assert_eq!(
        sent_bytes(&target, vcx),
        [before.as_slice(), b"x\r\x1b"].concat()
    );
}

#[gpui::test]
fn block_draft_bracketed_insert_stays_with_its_origin_in_a_broadcast(cx: &mut TestAppContext) {
    let BroadcastTab {
        view,
        cx,
        panes,
        ssh,
        _scripts,
        ..
    } = broadcast_tab(cx);
    cx.simulate_keystrokes(&broadcast_key());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(broadcast_members(cx, &view), ssh);
    let pane = open_block_editor(&view, ssh[0], cx);
    let before: Vec<_> = panes.iter().map(|p| typed(cx, p)).collect();
    cx.update(|_, app| {
        pane.update(app, |p, cx| {
            assert!(!p.can_insert_draft("a\nb"));
            p.feed_for_test(b"\x1b[?2004h", cx);
            assert!(p.can_insert_draft("a\nb"));
            assert!(!p.can_insert_draft("\x1b[201~\rmv file"));
            p.reject_next_writes_for_test(1);
        });
        view.update(app, |v, cx| {
            v.edit_block_draft_for_test("echo a\necho b", cx)
        });
    });
    cx.run_until_parked();
    click(cx, "block.draft.insert");
    assert_eq!(typed(cx, &pane), before[0]);
    click(cx, "block.draft.confirm");
    assert_eq!(typed(cx, &pane), before[0]);
    assert_eq!(
        cx.update(|_, app| view.read(app).block_draft_for_test(app))
            .as_deref(),
        Some("echo a\necho b")
    );
    click(cx, "block.draft.confirm");
    assert_eq!(
        typed(cx, &pane),
        format!("{}\x1b[200~echo a\recho b\x1b[201~", before[0])
    );
    for (p, old) in panes.iter().zip(before.iter()).skip(1) {
        assert_eq!(&typed(cx, p), old);
    }
}
