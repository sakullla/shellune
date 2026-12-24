//! The window's own words are never cut in the side panels, the menus, the session bar
//! and the highlight list, at the least and usual panel widths, in both languages and at
//! every text size (R1, R7, R9).
//!
//! The test text system draws every character 0.6 em wide. A line of words that is cut is
//! narrower than that sum, one that wraps is taller; where several texts share a row the
//! room is compared with [`widest_heading`], which is wider than any shipped face.

use super::monitor_ux::widest_heading;
use super::*;
use crate::app::copy::monitor_ux::monitor_ux_for;
use crate::app::theme::spacing;
use shellune_core::{CustomHighlightRule, HighlightColorSlot, HighlightScope};

/// The panel's least width and the one it opens at, in logical pixels.
const PANEL_WIDTHS: [f32; 2] = [
    crate::app::view::SIDE_PANEL_MIN_WIDTH,
    crate::app::view::SIDE_PANEL_DEFAULT_WIDTH,
];

/// What is cut, gathered so that one run names all of it.
#[derive(Default)]
struct Cut(Vec<String>);

impl Cut {
    /// `selector` draws all of `text` at `size`: on one line, or on as many as it needs.
    fn whole(
        &mut self,
        cx: &mut VisualTestContext,
        selector: &'static str,
        text: &str,
        size: Pixels,
        what: &str,
    ) {
        let bounds = bounds_of(cx, selector);
        let lines = (bounds.size.height / (size * 1.618)).round().max(1.0);
        let drawn = size * 0.6 * text.chars().count() as f32;
        if bounds.size.width * lines + px(1.0) < drawn {
            self.0.push(format!(
                "{what}: {selector} {text:?} takes {drawn}, has {lines} x {}",
                bounds.size.width
            ));
        }
        // A word is not broken, so the longest has to fit a line in any face.
        let word = text
            .split(' ')
            .filter(|word| word.is_ascii())
            .map(|word| widest_heading(word, size))
            .fold(px(0.0), |widest, word| widest.max(word));
        self.room(
            word.min(drawn),
            bounds.size.width,
            &format!("{what}: {selector}"),
        );
    }

    fn room(&mut self, needed: Pixels, room: Pixels, what: &str) {
        if needed > room + px(1.0) {
            self.0.push(format!("{what}: needs {needed}, has {room}"));
        }
    }

    fn none(self) {
        assert!(
            self.0.is_empty(),
            "{} texts cut:\n{}",
            self.0.len(),
            self.0.join("\n")
        );
    }
}

/// Puts the window in `locale` at `zoom` and `window`'s size with the side panel `panel`
/// wide.
fn arrange(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    (window, locale, zoom): (Size<Pixels>, Locale, Zoom),
    panel: f32,
) -> theme::Metrics {
    cx.simulate_resize(window);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_locale(locale);
            view.set_side_panel_width_for_test(panel, cx);
            view.set_zoom_for_test(zoom, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    redraw(cx);
    cx.update(|_window, app| view.read(app).metrics_for_test())
}

fn matrix() -> Vec<(Size<Pixels>, Locale, Zoom)> {
    vec![
        (narrow_window(), Locale::English, Zoom::Comfortable),
        (narrow_window(), Locale::Chinese, Zoom::Comfortable),
        (narrow_window(), Locale::English, Zoom::Regular),
        (design_window(), Locale::English, Zoom::Regular),
        (design_window(), Locale::Chinese, Zoom::Comfortable),
        (design_window(), Locale::Chinese, Zoom::Compact),
    ]
}

/// The monitor's tabs, the controls beside or under them, its status and its memory line
/// are whole, beside the terminal and in full screen.
#[gpui::test]
async fn the_monitor_tabs_and_status_are_whole_at_every_width(cx: &mut TestAppContext) {
    use shellune_core::monitor::{MemoryUsage, ResourceSnapshot};
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    click(cx, "session.monitor");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.monitor_state_mut_for_test(id)
                .apply_resource_snapshot(ResourceSnapshot {
                    captured_at_ms: 1_000,
                    host: shellune_core::monitor::HostSystemInfo {
                        hostname: None,
                        os_name: None,
                        kernel: None,
                        arch: None,
                        uptime_secs: None,
                        load_avg: None,
                        cpu_cores: None,
                    },
                    cpu_percent: Some(5.0),
                    cpu_breakdown: None,
                    memory: Some(MemoryUsage {
                        total_bytes: 16 << 30,
                        used_bytes: 6 << 30,
                        available_bytes: 10 << 30,
                        cached_bytes: Some(2 << 30),
                        usage_percent: 37.5,
                    }),
                    swap: None,
                    disks: Vec::new(),
                    net: Vec::new(),
                });
            cx.notify();
        });
    });
    let mut cut = Cut::default();
    let mut second_rows = 0;
    for size in matrix() {
        let ux = monitor_ux_for(size.1);
        for panel in [300, 340, 380, 420, 480, 720] {
            let what = format!("{size:?} panel {panel}");
            let metrics = arrange(cx, &view, size, panel as f32);
            let caption = metrics.caption_size();
            let row = bounds_of(cx, "monitor.tab_row");
            let room = row.size.width - metrics.scale(spacing::SNUG) * 2.0;
            let pad = metrics.scale(spacing::TIGHT) * 2.0;
            let gap = metrics.scale(spacing::HAIRLINE);
            let mut tabs = gap * 2.0;
            for (selector, label) in [
                ("monitor.tab.resources", ux.tab_resources),
                ("monitor.tab.processes", ux.tab_processes),
                ("monitor.tab.containers", ux.tab_containers),
            ] {
                let tab = bounds_of(cx, selector);
                assert_inside_horizontally(tab, row, &format!("{what}: {selector}"));
                let drawn = caption * 0.6 * label.chars().count() as f32;
                cut.room(drawn + pad, tab.size.width, &format!("{what}: {selector}"));
                tabs += widest_heading(label, caption) + pad;
            }
            cut.room(tabs, room, &format!("{what}: the tabs"));

            // The interval is the one control with words: its longest choice fits too.
            let controls = bounds_of(cx, "monitor.tab_controls");
            assert_inside_horizontally(controls, row, &format!("{what}: the controls"));
            let longest = copy::fill(ux.settings_interval_unit, &[("secs", "60")]);
            cut.room(
                controls.size.width + widest_heading(&longest, caption),
                room,
                &format!("{what}: the controls"),
            );
            assert!(
                (controls.right() - (row.right() - metrics.scale(spacing::SNUG))).abs() < px(1.0),
                "{what}: the controls end with the row"
            );
            let bar = bounds_of(cx, "monitor.tabs");
            if controls.top() >= bar.bottom() - px(0.5) {
                second_rows += 1;
            } else {
                assert!(
                    controls.left() >= bar.right(),
                    "{what}: the controls overlap"
                );
            }

            let status = bounds_of(cx, "monitor.header.status");
            let updated = bounds_of(cx, "monitor.header.updated");
            let header = bounds_of(cx, "monitor.header");
            for (part, name) in [(status, "status"), (updated, "updated")] {
                assert_inside_horizontally(part, header, &format!("{what}: {name}"));
            }
            cut.whole(cx, "monitor.header.status", ux.status_live, caption, &what);
            for reason in [
                ux.reason_disconnected,
                ux.reason_errors,
                ux.reason_unsupported,
                ux.reason_engine_missing,
                ux.reason_daemon,
                ux.reason_permission,
            ] {
                let stopped = copy::fill(ux.status_stopped, &[("reason", reason)]);
                let dot = metrics.scale(spacing::TIGHT * 2.0);
                cut.room(
                    widest_heading(&stopped, caption) + dot,
                    room,
                    &format!("{what}: {stopped}"),
                );
            }
            let age = widest_heading(
                &copy::fill(ux.updated_ago, &[("age", "59 min ago")]),
                caption,
            );
            cut.room(age, room, &format!("{what}: the last update"));

            if cx.debug_bounds("monitor.memory.detail").is_some() {
                let words = format!(
                    "6.0 GiB / 16.0 GiB · {} · {}",
                    copy::fill(ux.memory_available, &[("avail", "10.0 GiB")]),
                    copy::fill(ux.memory_cached, &[("cache", "2.0 GiB")]),
                );
                cut.whole(cx, "monitor.memory.detail", &words, caption, &what);
            }
        }
    }
    assert!(second_rows > 0, "the narrowest panels use a second row");
    cut.none();
}

/// The cards of an empty conversation, the composer's two menus, the conversation's own
/// menu and the attach menu say all they have to say.
#[gpui::test]
fn the_ai_cards_and_menus_are_whole_in_the_least_panel(cx: &mut TestAppContext) {
    let dir = TempDir::new("text-fit-ai");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::LocalShells);
    cx.update(|window, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            view.attach_capture_session(LocalShell::new("sh", "sh"), b"", Some(window), cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("the terminal is on screen");
    feed_blocks(&pane, cx, &[("cargo clippy", "error", "133;D;101")]);
    cx.update(|_window, app| view.update(app, |view, cx| view.open_ai_panel(cx)));
    cx.run_until_parked();

    let prompt = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.focus_ai_prompt_for_test(window, cx);
                view.set_ai_prompt_for_test(text, cx);
            });
        });
        cx.run_until_parked();
        redraw(cx);
    };
    let mut cut = Cut::default();
    for size in matrix() {
        for panel in PANEL_WIDTHS {
            let what = format!("{size:?} panel {panel}");
            let metrics = arrange(cx, &view, size, panel);
            let (caption, label) = (metrics.caption_size(), metrics.label_size());
            let strings = copy::ai_for(size.1);
            let ux = copy::ai_ux::ai_ux_for(size.1);
            let failed = copy::fill(strings.diagnose_failed_title, &[("code", "101")]);
            cut.whole(
                cx,
                "ai.empty.diagnose_failed.title",
                &failed,
                caption,
                &what,
            );
            cut.whole(
                cx,
                "ai.empty.recent_output.title",
                ux.empty_recent_output,
                caption,
                &what,
            );

            prompt(cx, "@");
            let hint = copy::ai_mention_diff_ux::ai_mention_diff_for(size.1).mention_menu_hint;
            cut.whole(cx, "ai.mention_menu.hint", hint, caption, &what);
            prompt(cx, "/");
            let explain = strings.slash_explain_desc;
            cut.whole(cx, "ai.slash.0.desc", explain, caption, &what);
            prompt(cx, "");

            click(cx, "ai.more");
            redraw(cx);
            cut.whole(
                cx,
                "ai.more.send_on_enter.label",
                strings.send_on_enter_toggle,
                label,
                &what,
            );
            press_key(cx, "escape");
            redraw(cx);
        }
    }

    // Away from a terminal the attach menu says once, whole, what it is missing.
    cx.dispatch_action(crate::app::keymap::GoToAi);
    cx.run_until_parked();
    for size in matrix() {
        let what = format!("{size:?} full screen");
        let label = arrange(cx, &view, size, 300.0).label_size();
        click(cx, "ai.attach.trigger");
        redraw(cx);
        let missing = copy::ai_for(size.1).attach_requires_terminal;
        cut.whole(
            cx,
            "ai.block_picker.no_terminal.label",
            missing,
            label,
            &what,
        );
        assert!(cx.debug_bounds("ai.attach.selection.detail").is_none());
        press_key(cx, "escape");
        redraw(cx);
    }
    cut.none();
}

/// Beside a terminal without a saved host, the attach menu's host row says in the row why
/// it cannot be taken, whole at every size.
#[gpui::test]
fn the_attach_menu_says_why_the_host_row_is_off(cx: &mut TestAppContext) {
    let dir = TempDir::new("text-fit-attach-host");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::LocalShells);
    cx.update(|window, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            view.attach_capture_session(LocalShell::new("sh", "sh"), b"", Some(window), cx);
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();

    let mut cut = Cut::default();
    for size in matrix() {
        for panel in PANEL_WIDTHS {
            let what = format!("{size:?} panel {panel}");
            let label = arrange(cx, &view, size, panel).label_size();
            let strings = copy::ai_for(size.1);
            click(cx, "ai.attach.trigger");
            redraw(cx);
            let reason = format!("{} · {}", strings.attach_menu_host, strings.no_host_toast);
            cut.whole(cx, "ai.attach.host.label", &reason, label, &what);
            // The rows a terminal is enough for are still offered.
            assert!(cx.debug_bounds("ai.attach.selection.detail").is_some());
            assert!(cx.debug_bounds("ai.attach.host.detail").is_none());
            click(cx, "ai.attach.host");
            assert_eq!(
                cx.update(|_window, app| view.read(app).ai_context_len_for_test()),
                0,
                "{what}: the row cannot be taken"
            );
            press_key(cx, "escape");
            redraw(cx);
        }
    }
    cut.none();
}

/// In a pane of a split in the smallest window the bar still names the session's kind:
/// its other controls give way first, to the session's menu.
#[gpui::test]
async fn a_split_panes_bar_names_the_whole_kind_of_its_session(cx: &mut TestAppContext) {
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
    let mut cut = Cut::default();
    for size in matrix() {
        let what = format!("{size:?}");
        let metrics = arrange(cx, &view, size, 300.0);
        let kind = size.1.strings().session_kind_remote;
        let context = bounds_of(cx, "session.context");
        let status = bounds_of(cx, "session.status");
        // What the mark, the arrow and the gaps take, and the name as wide as it gets.
        let chrome = status.size.width - bounds_of(cx, "session.kind.ssh").size.width;
        let drawn = metrics.caption_size() * 0.6 * kind.chars().count() as f32;
        cut.room(
            chrome + drawn.max(metrics.caption_size() * 4.4),
            context.size.width,
            &what,
        );
        assert!(
            context.right() <= bounds_of(cx, "session.more").left() + px(0.5),
            "{what}"
        );
    }
    cut.none();
}

/// A rule's marks and a note's scope are the window's own words: a long pattern or many
/// tags beside them give way, they do not.
#[gpui::test]
fn the_marks_of_rules_and_notes_are_whole(cx: &mut TestAppContext) {
    let dir = TempDir::new("text-fit-marks");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::LocalShells);
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_capture_session(LocalShell::new("sh", "sh"), b"", Some(window), cx);
            for scope in [
                shellune_core::NoteScope::Global,
                shellune_core::NoteScope::Host {
                    host_id: shellune_core::HostId::new(),
                },
            ] {
                view.notes_create_for_test(
                    "A note with a long title",
                    vec!["infrastructure".to_owned(), "postmortem".to_owned()],
                    scope,
                    "- [ ] one\n- [ ] two\n",
                    cx,
                )
                .expect("note created");
            }
            view.open_custom_highlights_for_test(HighlightScope::Global, cx);
        });
    });
    cx.run_until_parked();
    let rule = CustomHighlightRule::new(
        "A named rule".to_owned(),
        format!("(a|b){{1,2}} {}", "long ".repeat(30)),
        true,
        HighlightColorSlot::ALL[0],
        HighlightScope::Global,
    )
    .expect("valid");
    let json = shellune_core::export_custom_highlight_rules_json(&[rule]).expect("exports");
    click(cx, "highlights.menu");
    click(cx, "highlights.import.open");
    cx.write_to_clipboard(ClipboardItem::new_string(json));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    press_key(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        },
    );
    click(cx, "highlights.import.apply");
    let mut cut = Cut::default();
    let marked = |cut: &mut Cut,
                  cx: &mut VisualTestContext,
                  selector: &'static str,
                  text: &str,
                  metrics: theme::Metrics,
                  what: &str| {
        let caption = metrics.caption_size();
        let needed =
            caption * 0.6 * text.chars().count() as f32 + metrics.scale(spacing::TIGHT) * 2.0;
        cut.room(
            needed,
            bounds_of(cx, selector).size.width,
            &format!("{what}: {selector}"),
        );
    };
    for size in matrix() {
        let what = format!("{size:?}");
        let metrics = arrange(cx, &view, size, 300.0);
        let text = copy::terminal_ops_ux::terminal_ops_ux_for(size.1).highlights_regex;
        marked(
            &mut cut,
            cx,
            "highlights.regex_mark.0",
            text,
            metrics,
            &what,
        );
        let row = bounds_of(cx, "highlights.row.0");
        assert_inside_horizontally(bounds_of(cx, "highlights.regex_mark.0"), row, &what);
    }
    press_key(cx, "escape");
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.toggle_notes_side_panel(cx));
    });
    cx.run_until_parked();
    click(cx, "notes.side.filter");
    click(cx, "notes.filter.all");
    click(cx, "notes.side.filter");
    for size in matrix() {
        for panel in PANEL_WIDTHS {
            let what = format!("{size:?} panel {panel}");
            let metrics = arrange(cx, &view, size, panel);
            let notes = copy::notes_for(size.1);
            let ids = cx.update(|_window, app| view.read(app).notes_visible_ids_for_test());
            assert_eq!(ids.len(), 2, "{what}");
            for (row, id) in ids.into_iter().enumerate() {
                let global = cx.update(|_window, app| {
                    let view = view.read(app);
                    let book = view.notes_book_for_test();
                    book.notes()
                        .iter()
                        .any(|note| note.id() == id && note.scope().host_id().is_none())
                });
                let text = if global {
                    notes.scope_global
                } else {
                    notes.dangling_host
                };
                let selector = ["notes.row.0.scope", "notes.row.1.scope"][row];
                marked(&mut cut, cx, selector, text, metrics, &what);
            }
        }
    }

    // What the filter's drop-down chose is whole beside the button that clears it.
    click(cx, "notes.side.filter");
    click(cx, "notes.filter.combined.trigger");
    click(cx, "notes.filter.dangling");
    for size in matrix() {
        for panel in PANEL_WIDTHS {
            let what = format!("{size:?} panel {panel}: the chosen filter");
            let metrics = arrange(cx, &view, size, panel);
            let text = copy::notes_for(size.1).scope_dangling;
            let slot = bounds_of(cx, "notes.filter.combined");
            let clear = bounds_of(cx, "notes.filter.combined.clear");
            let trigger = bounds_of(cx, "notes.filter.combined.trigger");
            let label = bounds_of(cx, "notes.filter.combined.trigger.label");
            let taken = trigger.size.width - label.size.width
                + clear.size.width
                + metrics.scale(spacing::HALF);
            let needed = widest_heading(text, metrics.label_size());
            cut.room(needed, slot.size.width - taken, &what);
            assert_inside_horizontally(
                bounds_of(cx, "notes.filter.sort.trigger"),
                bounds_of(cx, "notes.side_panel"),
                &what,
            );
        }
    }
    cut.none();
}

/// T8 multi-density text-fit guard: across `1920x1080`, `1536x864`, `2560x1440`, and
/// `720x480` in both EN/ZH and Dark/Light, the unified terminal bottom bar and Monitor
/// tab controls remain inside the viewport without clipping or overlapping.
#[gpui::test]
async fn t8_multi_density_viewports_keep_terminal_and_monitor_text_whole(cx: &mut TestAppContext) {
    use crate::app::theme::{ThemeChoice, UiDensity};

    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    click(cx, "session.monitor");
    redraw(cx);

    let viewports = [
        (size(px(1920.0), px(1080.0)), Zoom::Regular),
        (size(px(1536.0), px(864.0)), Zoom::Regular),
        (size(px(2560.0), px(1440.0)), Zoom::Regular),
        (size(px(720.0), px(480.0)), Zoom::Comfortable),
    ];
    let mut cut = Cut::default();
    for (viewport, zoom) in viewports {
        for (theme_choice, locale) in [
            (ThemeChoice::Dark, Locale::English),
            (ThemeChoice::Light, Locale::Chinese),
        ] {
            let what = format!("{viewport:?} {theme_choice:?} {locale:?}");
            cx.simulate_resize(viewport);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme_choice, cx);
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_ui_density_for_test(UiDensity::Auto, cx);
                    view.set_zoom_for_test(zoom, cx);
                });
            });
            cx.run_until_parked();
            redraw(cx);
            redraw(cx);

            let metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
            let bar = bounds_of(cx, "terminal.bar");
            assert_within_width(bar, viewport, &format!("{what}: terminal.bar"));
            let left = bounds_of(cx, "terminal.bar.left");
            let tools = bounds_of(cx, "terminal.bar.tools");
            assert_inside_horizontally(left, bar, &format!("{what}: terminal.bar.left"));
            assert_inside_horizontally(tools, bar, &format!("{what}: terminal.bar.tools"));
            assert!(
                left.right() <= tools.left() + px(1.0),
                "{what}: bottom bar left status and right tools do not overlap ({left:?}, {tools:?})"
            );

            let ux = monitor_ux_for(locale);
            let caption = metrics.caption_size();
            let row = bounds_of(cx, "monitor.tab_row");
            assert_within_width(row, viewport, &format!("{what}: monitor.tab_row"));
            let pad = metrics.scale(spacing::TIGHT) * 2.0;
            for (selector, label) in [
                ("monitor.tab.resources", ux.tab_resources),
                ("monitor.tab.processes", ux.tab_processes),
                ("monitor.tab.containers", ux.tab_containers),
            ] {
                let tab = bounds_of(cx, selector);
                assert_inside_horizontally(tab, row, &format!("{what}: {selector}"));
                let drawn = caption * 0.6 * label.chars().count() as f32;
                cut.room(drawn + pad, tab.size.width, &format!("{what}: {selector}"));
            }
        }
    }
    cut.none();
}
