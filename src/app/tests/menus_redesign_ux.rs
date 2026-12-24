//! Menu tests of the redesign: layered session and terminal menus, the launcher and the one-line disconnect notice (ADR-6, ADR-7, ADR-8).

use super::*;

use crate::app::copy::menus_redesign_ux::menus_redesign_ux_for;
use crate::app::workspace::short_reason;

/// Rests the pointer on `selector` until its tooltip is drawn, and returns its words.
fn tooltip_words(cx: &mut VisualTestContext, selector: &'static str) -> String {
    hover(cx, selector);
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    crate::app::components::take_shown_tooltip().unwrap_or_default()
}

/// Waits out the submenu's hover delay.
fn wait_submenu_delay(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(
        crate::app::components::SUBMENU_HOVER_DELAY + std::time::Duration::from_millis(20),
    );
    cx.run_until_parked();
}

/// The open submenu row of the head's "more" menu, and whether its keys are in it.
fn more_keys(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> (Option<usize>, bool) {
    let (_, open, inside) = cx.update(|_window, app| view.read(app).session_more_keys_for_test());
    (open, inside)
}

fn armed(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<SplitAxis> {
    cx.update(|_window, app| {
        view.read(app)
            .workspace()
            .layout()
            .armed_split()
            .map(|(_, axis)| axis)
    })
}

/// The chord that opens a launcher row in a split on the right on this platform.
fn split_right_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    }
}

/// The window's copy chord on this platform.
fn copy_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    }
}

#[test]
fn a_disconnect_reason_is_said_in_a_few_words() {
    for locale in [Locale::English, Locale::Chinese] {
        let strings = menus_redesign_ux_for(locale);
        assert_eq!(
            short_reason(
                "the connection could not be established: jump host hop 2: authentication failed (publickey)",
                locale
            ),
            copy::fill(strings.reason_auth_hop, &[("hop", "2")])
        );
        assert_eq!(
            short_reason("the server rejected the credentials", locale),
            strings.reason_auth
        );
        assert_eq!(
            short_reason(
                "the SSH session to web stopped: keepalive timed out",
                locale
            ),
            strings.reason_timeout
        );
        assert_eq!(
            short_reason("the connection was refused", locale),
            strings.reason_refused
        );
        assert_eq!(
            short_reason(
                "the connection could not be established: failed to lookup address information: nodename nor servname provided",
                locale
            ),
            strings.reason_unreachable
        );
        assert_eq!(
            short_reason("the connection was lost", locale),
            strings.reason_remote_closed
        );
        assert_eq!(
            short_reason("the shell exited with code 127", locale),
            copy::fill(strings.reason_exit_code, &[("code", "127")])
        );
    }
    // A reason none of the shapes match gives its first sentence, cut short.
    assert_eq!(
        short_reason(
            "the channel was closed. Something else follows",
            Locale::English
        ),
        "the channel was closed"
    );
    let long = short_reason(&"x".repeat(200), Locale::English);
    assert!(
        long.chars().count() <= 48 && long.ends_with('\u{2026}'),
        "{long}"
    );
}

/// Opens the right-click menu of the terminal drawn by `viewport`.
fn open_context_menu(cx: &mut VisualTestContext) {
    let viewport = bounds_of(cx, "terminal.viewport");
    let inside = point(viewport.origin.x + px(40.0), viewport.origin.y + px(40.0));
    cx.simulate_mouse_down(inside, MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(inside, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
}

/// Switches the window to `locale`.
fn speak(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, locale: Locale) {
    if cx.update(|_window, app| view.read(app).workspace().locale()) != locale {
        cx.dispatch_action(ToggleLanguage);
        cx.run_until_parked();
    }
}

/// Walks Down in the session's menu until the row of `submenu` is marked.
fn walk_to_submenu(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, submenu: &str) {
    let row = cx
        .update(|_window, app| view.read(app).session_more_row_of_for_test(app, submenu))
        .expect("the submenu's row");
    for _ in 0..30 {
        if cx.update(|_window, app| view.read(app).session_more_keys_for_test().0) == Some(row) {
            return;
        }
        press_key(cx, "down");
    }
    panic!("Down reaches the {submenu} row");
}

/// The submenus of the session's menu, with what each holds for an SSH terminal.
const SESSION_SUBMENUS: [(&str, &str, &[&str]); 4] = [
    (
        "session.more.snippets_menu",
        "session.more.snippets_menu.menu",
        &[
            "session.more.bar_snippets",
            "session.more.snippets",
            "session.more.snippet_quick_bar",
        ],
    ),
    (
        "session.more.logs",
        "session.more.logs.menu",
        &["session.more.log_start", "session.more.log_history"],
    ),
    (
        "session.more.transfers_menu",
        "session.more.transfers_menu.menu",
        &[
            "session.more.transfers",
            "session.more.trzsz_upload",
            "session.more.forwards",
            "session.more.global_forwards",
        ],
    ),
    (
        "session.more.display",
        "session.more.display.menu",
        &["session.more.command_blocks", "session.more.highlights"],
    ),
];

/// Every command the right-click menu, its "More", the session's menu and its Tools and
/// Tab submenus held before they were divided anew is in exactly one of the places a user
/// looks for it: the right-click menu, the bar, the session's menu or the tab's menu
/// (ADR-1, R1).
#[gpui::test]
async fn every_command_of_the_former_menus_has_one_new_place(cx: &mut TestAppContext) {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Place {
        /// The right-click menu, or its Split submenu.
        Context(Option<&'static str>),
        /// The bar under the terminal.
        Bar,
        /// The session's menu, or one of its submenus.
        More(Option<&'static str>),
        /// The tab's right-click menu.
        Tab,
    }
    use Place::{Bar, Context, More, Tab};
    const SPLIT: Option<&str> = Some("terminal.menu.split");
    const SNIPPETS: Option<&str> = Some("session.more.snippets_menu");
    const LOGS: Option<&str> = Some("session.more.logs");
    const TRANSFERS: Option<&str> = Some("session.more.transfers_menu");
    const DISPLAY: Option<&str> = Some("session.more.display");
    let moved: &[(&str, Place, &str)] = &[
        // The right-click menu.
        (
            "context: open link",
            Context(None),
            "terminal.menu.open_link",
        ),
        (
            "context: copy link",
            Context(None),
            "terminal.menu.copy_link",
        ),
        ("context: copy", Context(None), "terminal.menu.copy"),
        ("context: paste", Context(None), "terminal.menu.paste"),
        (
            "context: select all",
            Context(None),
            "terminal.menu.select_all",
        ),
        ("context: find", Context(None), "terminal.menu.search"),
        (
            "context: jump to bottom",
            Context(None),
            "terminal.menu.jump_bottom",
        ),
        ("context: clear", Context(None), "terminal.menu.clear"),
        ("context: snippets", More(SNIPPETS), "session.more.snippets"),
        ("context: send to AI", Context(None), "terminal.menu.ask_ai"),
        (
            "context: split right",
            Context(SPLIT),
            "terminal.menu.split_right",
        ),
        (
            "context: split down",
            Context(SPLIT),
            "terminal.menu.split_down",
        ),
        // Its "More" submenu.
        (
            "context more: save to note",
            Context(None),
            "terminal.menu.save_note",
        ),
        (
            "context more: trzsz upload",
            More(TRANSFERS),
            "session.more.trzsz_upload",
        ),
        (
            "context more: start log",
            More(LOGS),
            "session.more.log_start",
        ),
        (
            "context more: session logs",
            More(LOGS),
            "session.more.log_history",
        ),
        (
            "context more: command history",
            More(None),
            "session.more.command_history",
        ),
        (
            "context more: highlights",
            More(DISPLAY),
            "session.more.highlights",
        ),
        // The session's menu.
        ("more: copy", Context(None), "terminal.menu.copy"),
        (
            "more: command blocks",
            More(DISPLAY),
            "session.more.command_blocks",
        ),
        ("more: smaller", More(None), "terminal.more.font.decrease"),
        ("more: font size", More(None), "terminal.more.font.reset"),
        ("more: larger", More(None), "terminal.more.font.increase"),
        ("more: close session", More(None), "session.more.close"),
        // Its Tools submenu.
        (
            "tools: insert snippet",
            More(SNIPPETS),
            "session.more.bar_snippets",
        ),
        (
            "tools: manage snippets",
            More(SNIPPETS),
            "session.more.snippets",
        ),
        ("tools: batch", More(None), "session.more.batch"),
        (
            "tools: snippet bar",
            More(SNIPPETS),
            "session.more.snippet_quick_bar",
        ),
        ("tools: monitor", Bar, "session.monitor"),
        (
            "tools: split right",
            Context(SPLIT),
            "terminal.menu.split_right",
        ),
        (
            "tools: split down",
            Context(SPLIT),
            "terminal.menu.split_down",
        ),
        (
            "tools: choose, right",
            Context(SPLIT),
            "terminal.menu.split_right_with",
        ),
        (
            "tools: choose, down",
            Context(SPLIT),
            "terminal.menu.split_down_with",
        ),
        (
            "tools: transfers",
            More(TRANSFERS),
            "session.more.transfers",
        ),
        (
            "tools: host forwards",
            More(TRANSFERS),
            "session.more.forwards",
        ),
        (
            "tools: all forwards",
            More(TRANSFERS),
            "session.more.global_forwards",
        ),
        // Its Tab submenu.
        ("tab: duplicate", Tab, "tab.menu.duplicate"),
        ("tab: rename", Tab, "tab.menu.rename"),
        ("tab: colours", Tab, "tab.menu.accents"),
        ("tab: detach pane", Tab, "tab.menu.detach_pane"),
        ("tab: close others", Tab, "tab.menu.close_others"),
        ("tab: close to the right", Tab, "tab.menu.close_right"),
    ];

    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let _second = live_remote_second(cx, &view, first);
    show_remote_terminal(cx, &view, first);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.split_active_for_test(SplitAxis::TopBottom, window, cx)
        });
    });
    cx.run_until_parked();
    // The split leaves a waiting pane beside the terminal, which stays the focused one.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            assert!(
                view.workspace_mut_for_test()
                    .layout_mut()
                    .focus_session(first)
            );
            view.activate(first, cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(first).cloned())
        .expect("the terminal");
    // Output taller than the screen, scrolled back, ending in a link the menu opens on.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(&b"see https://example.com/guide here\r\n".repeat(200), cx);
        });
    });
    cx.run_until_parked();
    let grid = bounds_of(cx, "terminal.viewport");
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: grid.center(),
        delta: gpui::ScrollDelta::Lines(point(0.0, 10.0)),
        ..Default::default()
    });
    cx.run_until_parked();
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.select_for_test((0, 0), (0, 3), cx));
    });
    cx.run_until_parked();
    let link = bounds_of(cx, "terminal.row.1");
    let cell = cx.update(|_window, app| pane.read(app).cell_size());
    let link = point(link.left() + px(cell.width * 10.0), link.center().y);

    let open = |cx: &mut VisualTestContext, place: &Place| {
        cx.update(|_window, app| match place {
            Bar => true,
            Context(_) => pane.read(app).context_menu_open(),
            More(_) => view.read(app).session_more_open(),
            Tab => view.read(app).tab_menu_open(),
        })
    };
    // A selector keeps its last bounds after it is gone, so only the first opening of a
    // submenu tells that its rows were not drawn before.
    let mut seen = std::collections::BTreeSet::new();
    for (command, place, selector) in moved {
        let submenu = match place {
            Bar => None,
            Context(submenu) => {
                cx.simulate_mouse_down(link, MouseButton::Right, Modifiers::default());
                cx.simulate_mouse_up(link, MouseButton::Right, Modifiers::default());
                cx.run_until_parked();
                *submenu
            }
            More(submenu) => {
                click(cx, "session.more");
                *submenu
            }
            Tab => {
                right_click(cx, "session.tab.0");
                None
            }
        };
        assert!(open(cx, place), "{command}: its menu opens");
        if let Some(submenu) = submenu {
            assert!(
                !seen.insert(submenu) || cx.debug_bounds(selector).is_none(),
                "{command}: {selector} waits in {submenu}"
            );
            click(cx, submenu);
        }
        assert!(
            cx.debug_bounds(selector).is_some(),
            "{command}: {selector} is in {place:?}"
        );
        if *place == Bar {
            continue;
        }
        press_key(cx, "escape");
        if submenu.is_some() {
            press_key(cx, "escape");
        }
        assert!(!open(cx, place), "{command}: Escape closed its menu");
    }

    // Nothing is in both menus, whichever language names it.
    for locale in [Locale::English, Locale::Chinese] {
        speak(&view, cx, locale);
        cx.run_until_parked();
        let context = cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.context_menu_labels_for_test(cx))
        });
        let more =
            cx.update(|_window, app| view.read(app).session_more_labels_for_test(first, app));
        for label in &context {
            assert!(
                !more.contains(label),
                "{label:?} is in the right-click menu and in the session's: {more:?}"
            );
        }
        for labels in [&context, &more] {
            let unique: std::collections::BTreeSet<_> = labels.iter().collect();
            assert_eq!(
                unique.len(),
                labels.len(),
                "a menu repeats a row: {labels:?}"
            );
        }
    }
}

/// The rows of the session menu's "Split" submenu.
const DESKTOP_SPLITS: [&str; 4] = [
    "session.more.split_right",
    "session.more.split_down",
    "session.more.split_right_with",
    "session.more.split_down_with",
];

/// The right button of a remote desktop is the remote computer's, so the ways to split it
/// are in the session's menu, whole at every size and reached from the keyboard. A
/// terminal has them in its right-click menu only (ADR-1, R1, R9).
#[gpui::test]
async fn a_remote_desktop_splits_from_the_session_menu(cx: &mut TestAppContext) {
    let vnc = shellune_core::ConnectionRecord::Vnc(
        shellune_core::VncConfig::new("screen", "vnc.example.com").expect("a VNC record"),
    );
    for record in [desktop_record("desk"), vnc] {
        let (view, cx) = remote_view(cx);
        cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        let (link, log) = ScriptedLink::new(live_desktop_events());
        let id = mount_scripted_desktop(&view, cx, &record, link);
        redraw(cx);
        let panes = |cx: &mut VisualTestContext| {
            cx.update(|_window, app| view.read(app).workspace().layout().leaves().len())
        };
        assert_eq!(panes(cx), 1);

        for locale in [Locale::English, Locale::Chinese] {
            speak(&view, cx, locale);
            for window in [design_window(), narrow_window()] {
                cx.simulate_resize(window);
                for zoom in Zoom::ALL {
                    let what = format!("{locale:?} {window:?} {zoom:?}");
                    cx.update(|_window, app| {
                        view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx));
                    });
                    cx.run_until_parked();
                    redraw(cx);
                    let viewport = cx.update(|window, _app| window.viewport_size());
                    click(cx, "session.more");
                    let menu = bounds_of(cx, "session.more.menu");
                    assert_fits_inside(menu, viewport, &what);
                    assert_inside_box(bounds_of(cx, "session.more.split"), menu, &what);
                    click(cx, "session.more.split");
                    redraw(cx);
                    let card = bounds_of(cx, "session.more.split.menu");
                    assert_fits_inside(card, viewport, &what);
                    let label_size =
                        cx.update(|_window, app| view.read(app).metrics_for_test().label_size());
                    let words = cx.update(|_window, app| {
                        view.read(app).session_more_labels_for_test(id, app)
                    });
                    let strings = locale.strings();
                    let ux = copy::ux_for(locale);
                    let labels = [
                        strings.pane_split_right,
                        strings.pane_split_down,
                        ux.host_connect_split_right,
                        ux.host_connect_split_down,
                    ];
                    for (item, label) in DESKTOP_SPLITS.into_iter().zip(labels) {
                        let row = bounds_of(cx, item);
                        assert_inside_box(row, card, item);
                        assert!(
                            row.top() >= card.top() && row.bottom() <= card.bottom() + px(0.5),
                            "{what}: {item} is on screen"
                        );
                        assert!(
                            row.size.width >= label_size * 0.6 * label.chars().count() as f32,
                            "{what}: {label:?} is cut in {row:?}"
                        );
                        assert_eq!(words.iter().filter(|word| **word == label).count(), 1);
                    }
                    press_key(cx, "escape");
                    press_key(cx, "escape");
                    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
                }
            }
        }

        // From the keyboard, with the desktop holding it: "choose, below" asks what opens
        // under this pane, and "split right" puts a waiting pane of its target beside it.
        let (more_chord, ..) = interface_keys();
        let keys_sent = |log: &Arc<std::sync::Mutex<crate::app::desktop::scripted::Log>>| {
            let log = log.lock().expect("the log");
            log.inputs
                .iter()
                .filter(|input| matches!(input, DesktopInput::Key { .. }))
                .count()
        };
        let sent = keys_sent(&log);
        for choose in [true, false] {
            cx.update(|window, app| {
                let focus = view.read(app).desktop_of(id).expect("the desktop").clone();
                window.focus(focus.read(app).focus_handle());
            });
            cx.run_until_parked();
            press_key(cx, more_chord);
            redraw(cx);
            let viewport = cx.update(|window, _app| window.viewport_size());
            assert_fits_inside(
                bounds_of(cx, "session.more.menu"),
                viewport,
                "the menu opened by its key",
            );
            walk_to_submenu(&view, cx, "split");
            press_key(cx, "right");
            assert!(
                cx.debug_bounds("session.more.split_right.selected")
                    .is_some()
            );
            if choose {
                press_key(cx, "end");
                press_key(cx, "enter");
                assert_eq!(armed(&view, cx), Some(SplitAxis::TopBottom));
                assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
                press_key(cx, "escape");
                assert_eq!(panes(cx), 1);
            } else {
                press_key(cx, "enter");
                assert_eq!(panes(cx), 2, "a waiting pane beside the desktop");
            }
            assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
        }
        assert_eq!(
            keys_sent(&log),
            sent,
            "no key of the menu went to the desktop"
        );
        close_test_windows(cx);
    }
}

/// What the former menus of a remote desktop, a serial line, an SSH and a local terminal
/// offered is in the session's, the terminal's or the tab's menu of the same session, and
/// only a remote desktop has "Split" in the session's (ADR-1, R1).
#[gpui::test]
async fn every_kind_of_session_keeps_the_commands_of_its_former_menus(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let ssh = live_remote(cx, &view);
    let local = cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(b"$ ", Some(window), cx)
        })
    });
    let (link, _device, _peer) = scripted_serial();
    let serial = mount_scripted_serial(&view, cx, "bench", "COM3", false, link);
    let (link, _log) = ScriptedLink::new(live_desktop_events());
    let desktop = mount_scripted_desktop(&view, cx, &desktop_record("desk"), link);
    redraw(cx);

    let locale = Locale::English;
    let (strings, ux) = (locale.strings(), copy::ux_for(locale));
    let redesign = menus_redesign_ux_for(locale);
    let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
    let splits = [
        strings.pane_split_right,
        strings.pane_split_down,
        ux.host_connect_split_right,
        ux.host_connect_split_down,
    ];
    // Every session's; then a terminal's, in the session's menu.
    let shared = [
        redesign.manage_snippets,
        ux.hosts_batch_open,
        strings.nav_transfers,
        ux.session_global_forwards,
        strings.session_close,
    ];
    let of_terminals = [
        redesign.insert_snippet,
        redesign.snippet_bar,
        ops.history_open_menu,
        ux.terminal_log_start,
        redesign.view_logs,
        copy::inband_for(locale).menu_upload,
        strings.terminal_mode_blocks,
        ops.highlights_menu_entry,
    ];
    let of_context = [strings.terminal_copy, ux.terminal_clear_scrollback];
    for (id, what) in [
        (ssh, "SSH"),
        (local, "local"),
        (serial, "serial"),
        (desktop, "desktop"),
    ] {
        show_remote_terminal(cx, &view, id);
        redraw(cx);
        let more = cx.update(|_window, app| view.read(app).session_more_labels_for_test(id, app));
        let pane = cx.update(|_window, app| view.read(app).pane_of(id).cloned());
        let context = pane.as_ref().map_or_else(Vec::new, |pane| {
            cx.update(|_window, app| {
                pane.update(app, |pane, cx| pane.context_menu_labels_for_test(cx))
            })
        });
        assert_eq!(pane.is_none(), what == "desktop");
        for label in shared {
            assert!(more.contains(&label), "{what}: {label:?} in {more:?}");
        }
        for label in of_terminals {
            assert_eq!(more.contains(&label), pane.is_some(), "{what}: {label:?}");
        }
        for label in of_context {
            assert_eq!(
                context.contains(&label),
                pane.is_some(),
                "{what}: {label:?}"
            );
        }
        assert_eq!(more.contains(&redesign.host_forwards), what == "SSH");
        for label in splits.into_iter().chain([redesign.split_submenu]) {
            assert_eq!(more.contains(&label), pane.is_none(), "{what}: {label:?}");
            assert_eq!(
                context.contains(&label),
                pane.is_some(),
                "{what}: {label:?}"
            );
        }
        let monitored =
            cx.update(|_window, app| view.read(app).session_bar_has_monitor_for_test(id, app));
        assert_eq!(monitored, matches!(what, "SSH" | "local"), "{what}");

        // The tab's own commands, in the tab's menu.
        let index = cx
            .update(|_window, app| view.read(app).open_tabs())
            .iter()
            .position(|tab| *tab == id)
            .expect("its tab");
        let tab = cx.update(|_window, app| view.read(app).tab_menu_selectors_for_test(id, app));
        for selector in [
            "tab.menu.duplicate",
            "tab.menu.rename",
            "tab.menu.accents",
            "tab.menu.close",
            "tab.menu.close_others",
            "tab.menu.close_right",
        ] {
            let last = index == 3 && selector == "tab.menu.close_right";
            assert!(tab.contains(&(selector, !last)), "{what}: {selector}");
        }
        // Split, its pane can leave the tab again.
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.split_active_for_test(SplitAxis::LeftRight, window, cx)
            });
        });
        cx.run_until_parked();
        if what != "local" {
            let tab = cx.update(|_window, app| view.read(app).tab_menu_selectors_for_test(id, app));
            assert!(tab.contains(&("tab.menu.detach_pane", true)), "{what}");
        }
    }
}

/// The session's menu and its submenus stay whole or scroll inside the window at every
/// size, text size and language, and hold no command of another menu (ADR-1, R1).
#[gpui::test]
async fn the_session_menu_and_the_bar_fit_at_every_size_and_language(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    let _files = open_files(cx, &view, id);
    click(cx, "files.close");
    for locale in [Locale::English, Locale::Chinese] {
        speak(&view, cx, locale);
        for window in [design_window(), narrow_window()] {
            cx.simulate_resize(window);
            for zoom in Zoom::ALL {
                let what = format!("{locale:?} {window:?} {zoom:?}");
                cx.update(|_window, app| {
                    view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx));
                });
                cx.run_until_parked();
                redraw(cx);
                redraw(cx);
                // The bar: what it draws is in order and apart, and the menu's button and
                // the target never give way.
                let viewport = cx.update(|window, _app| window.viewport_size());
                let hidden =
                    cx.update(|_window, app| view.read(app).session_bar_hidden_for_test(id, app));
                let mut left = bounds_of(cx, "session.context").right();
                for control in ["session.files", "session.sidebar", "session.monitor"] {
                    if hidden.contains(&control) {
                        continue;
                    }
                    let bounds = bounds_of(cx, control);
                    assert!(
                        bounds.left() >= left - px(0.5),
                        "{what}: {control} overlaps what stands before it"
                    );
                    left = bounds.right();
                }
                assert!(
                    bounds_of(cx, "session.more").left() >= left - px(0.5),
                    "{what}"
                );
                if window == design_window() {
                    assert!(hidden.is_empty(), "{what}: one press each, not {hidden:?}");
                }

                click(cx, "session.more");
                let menu = bounds_of(cx, "session.more.menu");
                assert_fits_inside(menu, viewport, &format!("{what}: the menu"));
                for (submenu, card, items) in SESSION_SUBMENUS {
                    click(cx, submenu);
                    redraw(cx);
                    let card = bounds_of(cx, card);
                    assert_fits_inside(card, viewport, &format!("{what}: {submenu}"));
                    assert!(
                        card.left() >= menu.right() - px(1.0)
                            || card.right() <= menu.left() + px(1.0),
                        "{what}: {submenu} opens beside the menu: {card:?} {menu:?}"
                    );
                    for item in items {
                        assert_inside_box(bounds_of(cx, item), card, item);
                    }
                }
                // End brings the last row into view where the menu has to scroll.
                press_key(cx, "escape");
                press_key(cx, "end");
                redraw(cx);
                let close = bounds_of(cx, "session.more.close");
                assert!(
                    close.top() >= menu.top() - px(0.5)
                        && close.bottom() <= menu.bottom() + px(0.5),
                    "{what}: Close session is reached from the keyboard: {close:?} {menu:?}"
                );
                press_key(cx, "escape");
                assert!(!cx.update(|_window, app| view.read(app).session_more_open()));

                open_context_menu(cx);
                assert_fits_inside(
                    bounds_of(cx, "terminal.menu"),
                    viewport,
                    &format!("{what}: the right-click menu"),
                );
                click(cx, "terminal.menu.split");
                assert_fits_inside(
                    bounds_of(cx, "terminal.menu.split.menu"),
                    viewport,
                    &format!("{what}: the Split submenu"),
                );
                press_key(cx, "escape");
                press_key(cx, "escape");
            }
        }
    }
}

/// A bar too narrow for every control folds Monitor first, then AI/Notes, then files,
/// and the session's menu offers what was folded (ADR-1, R1).
#[gpui::test]
async fn a_narrowing_bar_folds_the_monitor_then_the_sidebar_then_files(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let _files = open_files(cx, &view, id);
    click(cx, "files.close");
    let order = ["session.monitor", "session.sidebar", "session.files"];
    let mut seen = 0;
    let mut width = 720.0;
    while width >= 120.0 {
        cx.simulate_resize(size(px(width), px(480.0)));
        cx.run_until_parked();
        redraw(cx);
        redraw(cx);
        let hidden = cx.update(|_window, app| view.read(app).session_bar_hidden_for_test(id, app));
        let mut expected = order[..hidden.len()].to_vec();
        expected.reverse();
        assert_eq!(hidden, expected, "at {width}");
        if hidden.len() > seen {
            seen = hidden.len();
            click(cx, "session.more");
            for control in &hidden {
                let entry = bar_entry_selector(control);
                assert!(cx.debug_bounds(entry).is_some(), "{entry} at {width}");
            }
            press_key(cx, "escape");
        }
        width -= 10.0;
    }
    assert!(seen >= 2, "the narrowest bars folded controls, not {seen}");
}

/// In a split tab the session's menu acts on the pane it was opened for: its log, its
/// command blocks and its font change, and the other pane's do not (ADR-1, R1).
#[gpui::test]
async fn the_session_menu_of_a_split_acts_on_its_own_pane_only(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let second = live_remote_second(cx, &view, first);
    show_remote_terminal(cx, &view, first);
    let index = cx
        .update(|_window, app| view.read(app).open_tabs())
        .iter()
        .position(|tab| *tab == second)
        .expect("the second tab");
    right_click(
        cx,
        Box::leak(format!("session.tab.{index}").into_boxed_str()),
    );
    click(cx, "tab.menu.merge_split_right");
    redraw(cx);
    let pane = |cx: &mut VisualTestContext, id| {
        cx.update(|_window, app| view.read(app).pane_of(id).cloned())
            .expect("a terminal")
    };
    let panes = [(first, pane(cx, first)), (second, pane(cx, second))];
    let state = |cx: &mut VisualTestContext, pane: &Entity<TerminalPane>| {
        cx.update(|_window, app| {
            let pane = pane.read(app);
            (
                pane.logging().is_some(),
                pane.presentation(),
                pane.font_size(),
                pane.sent().to_vec(),
            )
        })
    };
    for (at, (id, target)) in panes.iter().enumerate() {
        let other = &panes[1 - at].1;
        cx.update(|_window, app| view.update(app, |view, cx| view.activate(*id, cx)));
        cx.run_until_parked();
        redraw(cx);
        assert_eq!(
            cx.update(|_window, app| view.read(app).active_session()),
            Some(*id)
        );
        let untouched = state(cx, other);
        let before = state(cx, target);

        click(cx, "session.more");
        click(cx, "session.more.logs");
        click(cx, "session.more.log_start");
        click(cx, "session.more");
        click(cx, "session.more.display");
        click(cx, "session.more.command_blocks");
        click(cx, "session.more");
        click(cx, "terminal.more.font.increase");
        press_key(cx, "escape");
        let after = state(cx, target);
        assert!(after.0 && !before.0, "the log started here");
        assert_ne!(after.1, before.1, "the command blocks switched here");
        assert!(after.2 > before.2, "the font grew here");
        assert_eq!(state(cx, other), untouched, "the other pane is as it was");

        click(cx, "session.more");
        click(cx, "session.more.logs");
        click(cx, "session.more.log_stop");
        assert!(!state(cx, target).0);
        assert_eq!(state(cx, other), untouched);

        // The right-click menu's chooser arms a split of this pane too.
        cx.update(|_window, app| {
            target.update(app, |_pane, cx| {
                cx.emit(crate::app::terminal::PaneRequest::SplitWith(
                    SplitAxis::TopBottom,
                ));
            });
        });
        cx.run_until_parked();
        let armed_pane = cx.update(|_window, app| {
            let layout = view.read(app).workspace().layout();
            let (pane, axis) = layout.armed_split().expect("a split is armed");
            assert_eq!(axis, SplitAxis::TopBottom);
            layout
                .leaves()
                .into_iter()
                .find(|leaf| leaf.id() == pane)
                .and_then(|leaf| leaf.session())
        });
        assert_eq!(armed_pane, Some(*id));
        press_key(cx, "escape");
    }
}

/// What a switched-off feature or a session without a terminal cannot do is not offered,
/// and a submenu left empty goes with it (ADR-1, R1).
#[gpui::test]
async fn the_menus_offer_only_what_the_session_and_the_settings_allow(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    // Without a selection, neither of its commands; with one, both.
    open_context_menu(cx);
    for selector in ["terminal.menu.ask_ai", "terminal.menu.save_note"] {
        assert!(cx.debug_bounds(selector).is_none(), "{selector}");
    }
    for selector in [
        "terminal.menu.open_link",
        "terminal.menu.copy_link",
        "terminal.menu.jump_bottom",
        "terminal.menu.snippets",
        "terminal.menu.more",
    ] {
        assert!(cx.debug_bounds(selector).is_none(), "{selector}");
    }
    press_key(cx, "escape");
    let select = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.select_for_test((0, 0), (0, 3), cx));
        });
        cx.run_until_parked();
    };
    select(cx);
    open_context_menu(cx);
    for selector in ["terminal.menu.ask_ai", "terminal.menu.save_note"] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    press_key(cx, "escape");

    // Each goes with its own feature.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ai_enabled(false, cx);
            view.set_command_history_enabled(false, cx);
        });
    });
    cx.run_until_parked();
    // A selector keeps its last bounds after it is gone, so the rows are asked.
    let offers = |cx: &mut VisualTestContext, label: &str| {
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.context_menu_labels_for_test(cx).contains(&label)
            })
        })
    };
    let ask_ai = copy::ai_for(Locale::English).terminal_ask_ai;
    let save_note = copy::notes_for(Locale::English).terminal_save_selection;
    select(cx);
    assert!(!offers(cx, ask_ai) && offers(cx, save_note));
    cx.update(|_window, app| view.update(app, |view, cx| view.set_notes_enabled(false, cx)));
    cx.run_until_parked();
    select(cx);
    assert!(!offers(cx, ask_ai) && !offers(cx, save_note));
    click(cx, "session.more");
    assert!(cx.debug_bounds("session.more.command_history").is_none());
    press_key(cx, "escape");

    // The bar's monitor is marked while its panel is open and closes it again.
    click(cx, "session.monitor");
    assert!(cx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
    click(cx, "session.monitor");
    assert!(!cx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));

    // A closed session has no terminal to log or to draw, so those submenus are left out
    // whole while the window's own tools stay.
    let submenus = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).session_more_submenus_for_test(id, app))
    };
    assert_eq!(submenus(cx), SESSION_SUBMENUS.map(|(row, _, _)| row));
    cx.update(|_window, app| view.update(app, |view, cx| view.close_session(id, cx)));
    cx.run_until_parked();
    assert_eq!(
        submenus(cx),
        ["session.more.snippets_menu", "session.more.transfers_menu"]
    );
}

/// The palette's monitor entry names the shortcut the user bound to it (R1).
#[gpui::test]
async fn the_palette_names_the_bound_monitor_shortcut(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let _id = live_remote(cx, &view);
    let shortcut = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| {
            view.read(app)
                .palette_entries_for_test()
                .into_iter()
                .find(|entry| entry.command == crate::app::palette::Command::ToggleMonitorPanel)
                .expect("the monitor entry")
                .shortcut
        })
    };
    assert_eq!(shortcut(cx), None, "nothing is bound by default");
    let label = cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let mut keymap = Keymap::defaults(Platform::current());
            keymap
                .set("monitor.toggle_panel", "ctrl-alt-m")
                .expect("a free combination");
            view.use_saved_preferences_for_test(
                &shellune_storage::Preferences {
                    keymap: Some(keymap.to_preferences(None)),
                    ..Default::default()
                },
                cx,
            );
            view.keymap().label("monitor.toggle_panel")
        })
    });
    assert!(label.is_some());
    assert_eq!(shortcut(cx), label);
}

/// The head's "more" menu is walked from the keyboard while the terminal keeps it: the
/// arrows move, Right opens a submenu and moves into it, Left comes back, Escape closes
/// the submenu before the menu, and Enter runs a submenu's row (ADR-6).
#[gpui::test]
async fn the_session_menu_and_its_submenus_answer_the_keyboard(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    click(cx, "session.more");
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    let before = cx.update(|_window, app| pane.read(app).sent().to_vec());
    let snippets = cx
        .update(|_window, app| view.read(app).session_more_row_of_for_test(app, "snippets"))
        .expect("the snippets row");
    walk_to_submenu(&view, cx, "snippets");
    assert!(
        cx.debug_bounds("session.more.snippets_menu.selected")
            .is_some(),
        "the keyboard's row is drawn as selected"
    );
    press_key(cx, "right");
    assert_eq!(more_keys(&view, cx), (Some(snippets), true));
    assert!(
        cx.debug_bounds("session.more.bar_snippets.selected")
            .is_some()
    );
    press_key(cx, "down");
    assert!(cx.debug_bounds("session.more.snippets.selected").is_some());
    press_key(cx, "left");
    assert_eq!(
        more_keys(&view, cx),
        (None, false),
        "Left goes back to the menu"
    );
    press_key(cx, "right");
    press_key(cx, "escape");
    assert_eq!(more_keys(&view, cx), (None, false));
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "Escape closes the submenu first and leaves the menu up"
    );
    walk_to_submenu(&view, cx, "transfers");
    press_key(cx, "enter");
    assert!(more_keys(&view, cx).1, "Enter opens a submenu too");
    press_key(cx, "end");
    assert!(
        cx.debug_bounds("session.more.global_forwards.selected")
            .is_some()
    );
    press_key(cx, "home");
    assert!(cx.debug_bounds("session.more.transfers.selected").is_some());
    press_key(cx, "enter");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Transfers)
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        before,
        "no key of the menu reached the program"
    );
}

/// The terminal's "more" chord opens the session's menu with its first row marked, in
/// focus mode too, so a trzsz upload is run from the keyboard alone (ADR-1, R1, R9).
#[gpui::test]
async fn the_more_chord_reaches_a_trzsz_upload_without_the_pointer(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let prompts = cx.update(|_window, app| crate::app::file_prompt::ScriptedPrompts::install(app));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    cx.run_until_parked();
    let (more_chord, ..) = interface_keys();
    let before = cx.update(|_window, app| pane.read(app).sent().to_vec());
    for focus_mode in [false, true] {
        if focus_mode {
            cx.dispatch_action(crate::app::keymap::ToggleFocusMode);
            cx.run_until_parked();
            redraw(cx);
            assert!(cx.update(|_window, app| view.read(app).focus_mode()));
        }
        press_key(cx, more_chord);
        redraw(cx);
        assert!(
            cx.update(|_window, app| view.read(app).session_more_open()
                && !pane.read(app).more_menu_open_for_test()),
            "the chord opens the session's menu, not the pane's own"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).session_more_keys_for_test().0),
            Some(0),
            "the first row is marked"
        );
        let viewport = cx.update(|window, _app| window.viewport_size());
        assert_fits_inside(
            bounds_of(cx, "session.more.menu"),
            viewport,
            "session.more.menu",
        );
        // The chord again neither stacks a second menu nor reaches the program.
        press_key(cx, more_chord);
        walk_to_submenu(&view, cx, "transfers");
        press_key(cx, "right");
        press_key(cx, "down");
        assert!(
            cx.debug_bounds("session.more.trzsz_upload.selected")
                .is_some(),
            "the upload is marked"
        );
        press_key(cx, "enter");
        assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
        assert_eq!(
            prompts.answer(None),
            Some(crate::app::file_prompt::PathRequest::FILES),
            "Enter asked which files to send"
        );
        cx.run_until_parked();
        assert!(
            cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
            "the terminal has the keyboard again"
        );
    }
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        before,
        "no key of the menu reached the program"
    );
}

/// The terminal's right-click menu keeps its ways to split in one submenu, which the
/// pointer and the keyboard open (ADR-1).
#[gpui::test]
async fn the_terminal_menu_splits_from_its_submenu(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    open_context_menu(cx);
    let menu = bounds_of(cx, "terminal.menu");
    assert_inside_box(
        bounds_of(cx, "terminal.menu.split"),
        menu,
        "terminal.menu.split",
    );
    assert!(cx.debug_bounds("terminal.menu.split_right").is_none());

    // The pointer resting on Split opens it beside the menu.
    hover(cx, "terminal.menu.split");
    wait_submenu_delay(cx);
    let sub = bounds_of(cx, "terminal.menu.split.menu");
    assert!(
        sub.left() >= menu.right() - px(1.0) || sub.right() <= menu.left() + px(1.0),
        "{sub:?} beside {menu:?}"
    );
    for item in [
        "terminal.menu.split_right",
        "terminal.menu.split_down",
        "terminal.menu.split_right_with",
        "terminal.menu.split_down_with",
    ] {
        assert_inside_box(bounds_of(cx, item), sub, item);
    }
    // Moving across the menu's other rows on the way does not close it at once.
    hover(cx, "terminal.menu.clear");
    hover(cx, "terminal.menu.split.menu");
    wait_submenu_delay(cx);
    assert!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test().0)
            .is_some(),
        "a pointer that reaches the submenu keeps it open"
    );
    press_key(cx, "escape");
    assert!(
        cx.update(|_window, app| pane.read(app).context_menu_open()),
        "Escape closes the submenu first"
    );
    press_key(cx, "escape");
    assert!(!cx.update(|_window, app| pane.read(app).context_menu_open()));

    // From the keyboard: End reaches Split, Right opens it with its first row marked,
    // Left comes back.
    open_context_menu(cx);
    press_key(cx, "end");
    let split = cx.update(|_window, app| pane.read(app).menu_cursor_for_test());
    press_key(cx, "right");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test()),
        (split, true)
    );
    assert!(
        cx.debug_bounds("terminal.menu.split_right.selected")
            .is_some(),
        "the submenu's first row is marked"
    );
    press_key(cx, "left");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).context_submenu_for_test()),
        (None, false)
    );
    assert!(cx.update(|_window, app| pane.read(app).context_menu_open()));

    // Enter on "choose, below" opens the launcher armed for a split of this pane, with the
    // keyboard in its search.
    press_key(cx, "enter");
    press_key(cx, "end");
    press_key(cx, "enter");
    assert!(!cx.update(|_window, app| pane.read(app).context_menu_open()));
    assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
    assert_eq!(armed(&view, cx), Some(SplitAxis::TopBottom));
    let sent = cx.update(|_window, app| pane.read(app).sent().to_vec());
    cx.simulate_input("web");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        sent,
        "typing goes to the launcher"
    );
    press_key(cx, "escape");
}

/// Session actions fit in two levels at 720x480 with the largest text size.
#[gpui::test]
async fn the_session_menu_is_layered_and_every_command_is_two_presses_away(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let _second = live_remote_second(cx, &view, first);
    show_remote_terminal(cx, &view, first);
    largest_text_size(&view, cx);
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();

    click(cx, "session.more");
    let viewport = cx.update(|window, _app| window.viewport_size());
    let menu = bounds_of(cx, "session.more.menu");
    assert_fits_inside(menu, viewport, "session.more.menu");
    let hidden = cx
        .update(|_window, app| view.read(app).session_bar_hidden_for_test(first, app))
        .len();
    let rows = cx
        .update(|_window, app| view.read(app).session_more_row_count_for_test(app))
        .expect("the menu is open");
    assert_eq!(rows, 8 + hidden);
    for (_, _, items) in SESSION_SUBMENUS {
        for nested in items {
            assert!(
                cx.debug_bounds(nested).is_none(),
                "{nested} is off the top level"
            );
        }
    }
    for gone in [
        "session.more.tools",
        "session.more.tab",
        "session.more.duplicate",
        "session.more.split_right",
        "terminal.more.copy",
        "terminal.more.mode",
    ] {
        assert!(cx.debug_bounds(gone).is_none(), "{gone} left this menu");
    }
    for top in [
        "session.more.snippets_menu",
        "session.more.command_history",
        "session.more.logs",
        "session.more.batch",
        "session.more.transfers_menu",
        "session.more.display",
        "terminal.more.font",
        "session.more.close",
    ] {
        assert_inside_box(bounds_of(cx, top), menu, top);
    }

    // The pointer resting on a submenu's row opens it after the delay, beside the menu.
    hover(cx, "session.more.transfers_menu");
    assert_eq!(
        more_keys(&view, cx).0,
        None,
        "it waits for the pointer to rest"
    );
    wait_submenu_delay(cx);
    let row = cx
        .update(|_window, app| {
            view.read(app)
                .session_more_row_of_for_test(app, "transfers")
        })
        .expect("the transfers row");
    assert_eq!(more_keys(&view, cx).0, Some(row));

    // A press opens another at once, and a command in it runs and closes the menus.
    click(cx, "session.more.snippets_menu");
    assert!(cx.debug_bounds("session.more.bar_snippets").is_some());
    click(cx, "session.more.transfers_menu");
    click(cx, "session.more.transfers");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Transfers)
    );
}

/// The "+" launcher has no target switch (ADR-7): a row's icons and Cmd/Ctrl or Alt
/// with Enter open it in a split, the arrows mark a row Enter opens, and a launcher
/// opened for a split says so in a chip that clears back to a new tab.
#[gpui::test]
async fn the_launcher_opens_rows_in_splits_from_their_icons_keys_and_modifiers(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let first = live_remote(cx, &view);
    show_remote_terminal(cx, &view, first);

    click(cx, "header.primary");
    redraw(cx);
    assert!(cx.debug_bounds("launcher.target").is_none());
    assert!(cx.debug_bounds("launcher.target.chip").is_none());
    let row = bounds_of(cx, "launcher.host.0");
    let icon = bounds_of(cx, "launcher.host.0.split_down");
    assert_inside_box(icon, row, "launcher.host.0.split_down");
    assert!(cx.debug_bounds("launcher.hint").is_some());
    let actions = bounds_of(cx, "launcher.actions");
    for action in [
        "menu.quick",
        "menu.new_host",
        "menu.import",
        "launcher.more",
    ] {
        let bounds = bounds_of(cx, action);
        assert_inside_box(bounds, actions, action);
        assert!(
            (bounds.center().y - actions.center().y).abs() < px(1.0),
            "{action} is on the one line of actions"
        );
    }
    // The less frequent ways wait under "...".
    click(cx, "launcher.more");
    assert!(cx.debug_bounds("shell.custom").is_some());
    assert!(cx.debug_bounds("menu.new_window").is_some());

    // The row's icon opens it in a split below.
    click(cx, "launcher.host.0.split_down");
    assert!(!cx.update(|_window, app| view.read(app).shell_menu_open()));
    assert_eq!(armed(&view, cx), Some(SplitAxis::TopBottom));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, _cx| view.workspace_mut_for_test().disarm()));
    show_remote_terminal(cx, &view, first);

    // The arrows mark a row and the modifier with Enter opens it in a split.
    click(cx, "header.primary");
    let hosts_at = cx.update(|_window, app| view.read(app).workspace().shells().len());
    for _ in 0..=hosts_at {
        press_key(cx, "down");
    }
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
    cx.simulate_keystrokes(split_right_chord());
    cx.run_until_parked();
    assert!(!cx.update(|_window, app| view.read(app).shell_menu_open()));
    assert_eq!(armed(&view, cx), Some(SplitAxis::LeftRight));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_window, app| view.update(app, |view, _cx| view.workspace_mut_for_test().disarm()));
    show_remote_terminal(cx, &view, first);

    // Opened for a split from the right-click menu, the launcher says so in a chip;
    // clearing it opens a new tab instead.
    open_context_menu(cx);
    click(cx, "terminal.menu.split");
    click(cx, "terminal.menu.split_right_with");
    redraw(cx);
    let chip = bounds_of(cx, "launcher.target.chip");
    assert!(
        chip.right() <= bounds_of(cx, "launcher.search").right(),
        "the chip sits in the search row"
    );
    assert_eq!(armed(&view, cx), Some(SplitAxis::LeftRight));
    click(cx, "launcher.target.clear");
    assert_eq!(armed(&view, cx), None, "the chip clears back to a new tab");
    assert!(cx.update(|_window, app| view.read(app).shell_menu_open()));
    press_key(cx, "escape");
}

/// With more hosts than the launcher can show at 720x480, the arrows bring the row
/// they mark into the list's view, so Enter never opens a row out of sight (R8).
#[gpui::test]
async fn the_launcher_arrows_keep_the_marked_row_in_view(cx: &mut TestAppContext) {
    let dir = TempDir::new("launcher-scroll");
    let hosts: Vec<HostConfig> = (0..40)
        .map(|index| stored_host(&format!("host-{index:02}"), "10.0.0.5", 22, "deploy", None))
        .collect();
    seed(&dir.store(), hosts);
    let (view, cx) = hosts_view(cx, HostStore::at(dir.path()));
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    click(cx, "header.primary");
    redraw(cx);
    let shells = cx.update(|_window, app| view.read(app).workspace().shells().len());
    let count = shells + 40;
    let last = "launcher.host.39";
    let picker = bounds_of(cx, "shell.picker");
    assert!(
        bounds_of(cx, last).bottom() > picker.bottom(),
        "the list holds more hosts than fit"
    );

    // The menu's entrance rises a few pixels while the frames are drawn, and the
    // list scrolls by the bounds of the frame before, so a row may sit up to that
    // rise past the edge; a row out of sight is a whole row or more away.
    let rise = px(6.5);
    let in_view = |cx: &mut VisualTestContext, selector: &'static str| {
        let picker = bounds_of(cx, "shell.picker");
        let row = bounds_of(cx, selector);
        assert!(
            row.top() >= picker.top() - rise && row.bottom() <= picker.bottom() + rise,
            "{selector} is in the launcher's view: {row:?} in {picker:?}"
        );
    };
    // Up from no row marks the last one, at the list's foot.
    press_key(cx, "up");
    redraw(cx);
    redraw(cx);
    in_view(cx, last);
    // Down wraps to the first row, back at the top.
    press_key(cx, "down");
    redraw(cx);
    redraw(cx);
    let row = |at: usize| -> &'static str {
        let name = if at < shells {
            format!("shell.choice.{at}")
        } else {
            format!("launcher.host.{}", at - shells)
        };
        Box::leak(name.into_boxed_str())
    };
    in_view(cx, row(0));
    // Walking down the list keeps each marked row in view.
    for at in 1..count {
        press_key(cx, "down");
        redraw(cx);
        in_view(cx, row(at));
    }
    press_key(cx, "escape");
}

/// A dropped session states itself in one line at 1120 and 720 wide - the headline and
/// the reason in a few words - and its details are a read-only block whose selected
/// words Cmd/Ctrl+C copies (ADR-8, R4).
#[gpui::test]
async fn the_disconnect_notice_is_one_short_line_and_its_details_select_and_copy(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let diagnostic = "keepalive timed out after 3 missed replies from 10.0.0.5:22 (no response \
                      to keepalive@openssh.com within 45s); the transport was torn down";
    lose_pane_with(&view, cx, id, diagnostic);
    let strings = menus_redesign_ux_for(Locale::English);
    for window in [design_window(), narrow_window()] {
        cx.simulate_resize(window);
        cx.run_until_parked();
        let banner = bounds_of(cx, "terminal.failure");
        let line =
            cx.update(|_window, app| view.read(app).metrics_for_test().large_control_height());
        assert!(
            (banner.size.height - line).abs() <= px(1.5),
            "the notice is one line at {window:?}: {banner:?}"
        );
        for part in [
            "terminal.failure.headline",
            "terminal.failure.next",
            "terminal.failure.details",
            "terminal.failure.dismiss",
        ] {
            assert_inside_box(bounds_of(cx, part), banner, part);
        }
    }
    let said = tooltip_words(cx, "terminal.failure.headline");
    assert!(
        said.contains(strings.reason_timeout) && !said.contains("keepalive@openssh.com"),
        "the notice says the reason in a few words: {said:?}"
    );

    cx.simulate_resize(design_window());
    cx.run_until_parked();
    // The Enter keycap is inside the Reconnect button: "[Reconnect Enter]".
    assert_inside_box(
        bounds_of(cx, "terminal.failure.enter"),
        bounds_of(cx, "terminal.failure.next"),
        "terminal.failure.enter",
    );
    click(cx, "terminal.failure.details");
    redraw(cx);
    let text = bounds_of(cx, "terminal.failure.diagnostic");
    let from = point(text.left() + px(12.0), text.top() + px(12.0));
    let to = point(text.left() + px(80.0), text.top() + px(12.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the diagnostic");
    assert!(
        !selected.is_empty() && selected.len() < diagnostic.len(),
        "{selected:?}"
    );
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(copied, selected, "the shortcut copies the selected words");
    assert!(
        cx.update(|_window, app| view.read(app).banner_shown_for_test(id, app)),
        "the notice is still up"
    );
}
