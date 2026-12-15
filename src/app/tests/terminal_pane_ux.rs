//! Terminal pane tests: floating controls, command blocks, the tools menu and the
//! session banner.

use super::*;

#[gpui::test]
async fn terminal_search_refocus_editing_clear_and_scroll_bottom_pill_ux(cx: &mut TestAppContext) {
    let mut initial = String::new();
    for i in 0..120 {
        initial.push_str(&format!("history line {i}\r\n"));
    }
    initial.push_str("alpha beta bottom needle\r\n");
    let (pane, cx) = pane_with(&initial, cx);
    cx.simulate_resize(design_window());
    cx.run_until_parked();

    // Open search and type query.
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    cx.simulate_input("alpha beta");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).query, "alpha beta");

    // Click viewport to blur search (search_open && !search_focused), then press TerminalSearch:
    // must re-focus search and keep the query intact rather than closing!
    click(cx, "terminal.viewport");
    let unfocused = search_state_of(&pane, cx);
    assert!(unfocused.open && !unfocused.focused);
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    let refocused = search_state_of(&pane, cx);
    assert!(
        refocused.open && refocused.focused && refocused.query == "alpha beta",
        "pressing search shortcut while search is open but unfocused re-focuses it and preserves query: {refocused:?}"
    );

    // Click near the left edge of terminal.search.query to place caret near start instead of end.
    let query_bounds = bounds_of(cx, "terminal.search.query");
    cx.simulate_click(
        point(query_bounds.origin.x + px(2.0), query_bounds.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    let clicked_cursor = cx.update(|_window, app| pane.read(app).search_cursor_for_test());
    assert!(
        clicked_cursor <= 1,
        "clicking near the start of the search query places the caret there rather than at the end: {clicked_cursor}"
    );

    // Ctrl+Right jumps to end of first word ("alpha" -> offset 5).
    cx.simulate_keystrokes("home ctrl-right");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_cursor_for_test()),
        5,
        "Ctrl+Right jumps across a word in the search field"
    );

    // Ctrl/Cmd+A selects all, copies cleanly without shell leak, and typing replaces all.
    let select_all_stroke = format!("{}-a", Platform::current().keystroke_modifier());
    cx.simulate_keystrokes(&select_all_stroke);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_selection_for_test()),
        Some(0.."alpha beta".len()),
    );
    assert!(cx.debug_bounds("terminal.search.selection").is_some());
    cx.dispatch_action(crate::app::actions::TerminalCopy);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).last_copy().map(str::to_owned)),
        Some("alpha beta".to_owned())
    );
    cx.simulate_input("bottom needle");
    cx.run_until_parked();
    assert_eq!(search_state_of(&pane, cx).query, "bottom needle");

    // Clear button (>= 24x24) clears query while keeping search open and focused.
    let clear_bounds = bounds_of(cx, "terminal.search.clear");
    assert!(
        clear_bounds.size.width >= px(24.0) && clear_bounds.size.height >= px(24.0),
        "terminal.search.clear meets the 24x24 hit target: {clear_bounds:?}"
    );
    click(cx, "terminal.search.clear");
    let cleared = search_state_of(&pane, cx);
    assert!(
        cleared.open && cleared.focused && cleared.query.is_empty(),
        "clear button empties query and keeps search focused: {cleared:?}"
    );

    // Dodge-bottom + scroll_bottom_pill non-overlap: scroll back far enough that
    // the visible hits are history rows, with more scrollback still above them.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-pageup");
    cx.run_until_parked();
    let offset_before = cx.update(|_window, app| pane.read(app).display_offset());
    assert!(offset_before > 0);
    // Feed new output while parked in scrollback -> unseen_output indicator appears!
    assert!(!cx.update(|_window, app| pane.read(app).unseen_output_for_test()));
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(b"fresh background line\r\n", cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane.read(app).unseen_output_for_test()));
    assert!(
        cx.debug_bounds("terminal.scroll_bottom.new_output")
            .is_some(),
        "scroll_bottom_pill displays explicit new-output indicator when output arrives while scrolled up"
    );

    // Open search on the first visible history row. Revealing it keeps it at the
    // top; scrolling farther back then moves that same current match under the
    // bottom panel, so the panel must change sides while the pill remains visible.
    let history_row_text = cx.update(|_window, app| {
        pane.read(app)
            .visible_text()
            .into_iter()
            .find(|line| line.contains("history line"))
            .expect("visible history row near the top")
            .trim()
            .to_owned()
    });
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    cx.simulate_input(&history_row_text);
    cx.run_until_parked();
    let rows = cx.update(|_window, app| pane.read(app).grid().rows);
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.scroll_for_test(rows.saturating_sub(6) as i32, cx);
        });
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.update(|_window, app| pane.read(app).display_offset()) > 0,
        "the scroll-bottom pill is part of the frame being measured"
    );
    let blocks = bounds_of(cx, "terminal.blocks");
    let pill = bounds_of(cx, "terminal.scroll_bottom");
    let collision = overlap(blocks, pill);
    assert!(
        collision.size.width <= px(0.5) || collision.size.height <= px(0.5),
        "dodge_bottom search bar and scroll_bottom_pill must not overlap: {blocks:?} vs {pill:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Verify scroll_bottom_pill scales with theme::metrics() across Zoom levels, then click to reset.
    theme::set_zoom(Zoom::Compact);
    redraw(cx);
    let compact_pill = bounds_of(cx, "terminal.scroll_bottom");
    theme::set_zoom(Zoom::Comfortable);
    redraw(cx);
    let comfortable_pill = bounds_of(cx, "terminal.scroll_bottom");
    theme::set_zoom(Zoom::Regular);
    redraw(cx);
    assert!(
        comfortable_pill.size.width > compact_pill.size.width,
        "scroll_bottom_pill scales with text zoom: compact={compact_pill:?}, comfortable={comfortable_pill:?}"
    );

    click(cx, "terminal.scroll_bottom");
    assert_eq!(cx.update(|_window, app| pane.read(app).display_offset()), 0);
    assert!(
        !cx.update(|_window, app| pane.read(app).unseen_output_for_test()),
        "returning to bottom resets unseen_output"
    );
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        Vec::<u8>::new(),
        "none of the search/scroll interactions leaked bytes to the shell"
    );
}

#[gpui::test]
async fn the_scroll_bottom_pill_never_covers_the_current_search_match(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("", cx);
    // A long line whose only needle sits in the right portion of the row, pushed far
    // enough into the scrollback that the search reveals it at viewport row 0 while
    // the view is scrolled back - exactly where the resting top-right pill floats.
    let cols = cx.update(|_window, app| pane.read(app).grid().cols);
    let mut content = "q".repeat(cols - 12);
    content.push_str("needle x\r\n");
    for i in 0..160 {
        content.push_str(&format!("filler line {i} without the word\r\n"));
    }
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(content.as_bytes(), cx));
    });
    cx.run_until_parked();

    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.run_until_parked();
    cx.simulate_input("needle");
    cx.run_until_parked();
    redraw(cx);

    let (row, first, last) = cx
        .update(|_window, app| pane.read(app).current_match_geometry_for_test())
        .expect("the revealed history hit is the current match");
    assert_eq!(row, 0.0, "a history hit is revealed at viewport row 0");
    assert!(
        cx.update(|_window, app| pane.read(app).display_offset()) > 0,
        "the reveal scrolled back, so the return-to-bottom pill is part of the frame"
    );
    let cell = cx.update(|_window, app| pane.read(app).cell_size());
    let viewport = bounds_of(cx, "terminal.viewport");
    let pill = bounds_of(cx, "terminal.scroll_bottom");
    let match_width = (last + 1 - first) as f32 * cell.width;
    let match_rect = gpui::Bounds::new(
        point(
            viewport.origin.x + px(first as f32 * cell.width),
            viewport.origin.y + px(row * cell.height),
        ),
        size(px(match_width), px(cell.height)),
    );
    let cover = overlap(pill, match_rect);
    assert!(
        cover.size.width <= px(0.5) || cover.size.height <= px(0.5),
        "the scroll-to-bottom pill must never cover the current match: {pill:?} vs {match_rect:?}"
    );
    assert!(
        pill.origin.x + pill.size.width <= match_rect.origin.x + px(0.5)
            || pill.origin.y >= match_rect.origin.y + match_rect.size.height - px(0.5),
        "the pill clears the match horizontally or vertically: {pill:?} vs {match_rect:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).sent().to_vec()),
        Vec::<u8>::new(),
        "none of the search interactions leaked bytes to the shell"
    );
}

#[gpui::test]
async fn terminal_overlays_fit_the_minimum_window_in_both_languages_and_themes_in_focus_mode(
    cx: &mut TestAppContext,
) {
    use crate::app::keymap::ToggleFocusMode;

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote session has a terminal");
    feed_terminal_overlay_fixture(&pane, cx);
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, _app| window.viewport_size()),
        narrow_window(),
        "the overlay boundary is measured at 720x480"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.workspace_mut_for_test().set_zoom(Zoom::Comfortable);
            cx.notify();
        });
    });

    for (locale, appearance) in [
        (Locale::English, theme::Appearance::Dark),
        (Locale::English, theme::Appearance::Light),
        (Locale::Chinese, theme::Appearance::Dark),
        (Locale::Chinese, theme::Appearance::Light),
    ] {
        theme::set_appearance(appearance);
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                cx.notify();
            });
        });
        redraw(cx);
        cx.run_until_parked();
        assert_terminal_overlay_geometry(cx, false);
    }
    assert_zero_result_and_invalid_regex_fit(&pane, cx);
    assert_tools_menu_fits_inside_window(&pane, cx);
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.set_blocks_focused_for_test(true, cx));
    });
    cx.run_until_parked();
    redraw(cx);

    focus_root(&view, cx);
    cx.dispatch_action(ToggleFocusMode);
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.update(|_window, app| view.read(app).focus_mode()),
        "the minimum-window boundary is measured in focus mode"
    );
    assert_terminal_overlay_geometry(cx, true);
    cx.dispatch_action(ToggleFocusMode);
    cx.run_until_parked();
    theme::set_appearance(theme::Appearance::Dark);
}

#[gpui::test]
async fn osc8_links_show_their_target_on_hover_and_open_only_when_allowed(cx: &mut TestAppContext) {
    let content = "\x1b]8;;https://example.com/docs\x1b\\docs here\x1b]8;;\x1b\\  \
                   \x1b]8;;javascript:alert(1)\x1b\\evil\x1b]8;;\x1b\\";
    let (pane, cx) = pane_with(content, cx);
    let refused = std::rc::Rc::new(std::cell::RefCell::new(
        Vec::<shellune_terminal::LinkRefusal>::new(),
    ));
    let seen = refused.clone();
    let _subscription = cx.update(|_window, app| {
        app.subscribe(
            &pane,
            move |_pane, request: &crate::app::terminal::PaneRequest, _app| {
                if let crate::app::terminal::PaneRequest::LinkRefused(scheme) = request {
                    seen.borrow_mut().push(scheme.clone());
                }
            },
        )
    });
    let cell = cx.update(|_window, app| pane.read(app).cell_size());
    let vp = bounds_of(cx, "terminal.viewport");
    let at = |column: f32| {
        point(
            vp.origin.x + px(cell.width * (column + 0.5)),
            vp.origin.y + px(cell.height * 0.5),
        )
    };
    let secondary = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Modifiers::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Modifiers::default()
        }
    };
    let hovered = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| pane.read(app).hovered_link_for_test().map(str::to_owned))
    };
    let opened = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| pane.read(app).opened_urls_for_test().to_vec())
    };

    // A plain hover over an OSC 8 link shows where it goes, without opening it.
    cx.simulate_mouse_move(at(2.0), None, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(hovered(cx), Some("https://example.com/docs".to_owned()));
    assert!(
        cx.debug_bounds("terminal.link_target").is_some(),
        "the target is shown while the link is hovered"
    );

    // A plain click is still a click on text: nothing opens.
    cx.simulate_click(at(2.0), Modifiers::default());
    cx.run_until_parked();
    assert!(opened(cx).is_empty());

    // A plain drag across the link still selects.
    let from = grid_point_at(cx, &pane, 0.5, 0.1);
    assert_eq!(
        drag_in_grid(cx, &pane, from, at(6.0), Modifiers::default()),
        Some("docs he".to_owned()),
        "dragging over a link selects its text"
    );
    assert!(opened(cx).is_empty());

    // Ctrl/Cmd+click opens the stated target.
    cx.simulate_mouse_move(at(2.0), None, secondary);
    cx.simulate_click(at(2.0), secondary);
    cx.run_until_parked();
    assert_eq!(opened(cx), vec!["https://example.com/docs".to_owned()]);

    // Moving off the link hides the target. (GPUI keeps a selector's last debug
    // bounds across frames, so the hover state is what is checked here.)
    cx.simulate_mouse_move(at(30.0), None, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(hovered(cx), None);

    // A javascript: target is refused and named, never opened.
    cx.simulate_mouse_move(at(12.0), None, secondary);
    cx.simulate_click(at(12.0), secondary);
    cx.run_until_parked();
    assert_eq!(opened(cx).len(), 1, "javascript: must not open");
    assert_eq!(
        refused.borrow().as_slice(),
        &[shellune_terminal::LinkRefusal::Scheme(
            "javascript".to_owned()
        )]
    );
    assert!(
        cx.update(|_window, app| pane.read(app).sent().is_empty()),
        "no link interaction reached the shell"
    );
}

/// A remote session that drops states it in a banner above its last screen: the grid
/// moves down and nothing covers it, and the banner holds the sentence, Reconnect, the
/// details and a close, inside the window at 720x480 and 115% (ADR-6, R5).
#[gpui::test]
async fn a_dropped_session_states_itself_in_a_banner_above_its_last_screen(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let grid_before = bounds_of(cx, "terminal.viewport");
    assert!(!banner_shown(cx, &view, id), "a live session has no banner");
    lose_remote_session(&view, cx, id);

    assert!(banner_shown(cx, &view, id));
    let banner = bounds_of(cx, "terminal.failure");
    let grid = bounds_of(cx, "terminal.viewport");
    assert!(
        banner.bottom() <= grid.top() + px(0.5),
        "the banner stands above the grid and covers none of it: {banner:?} over {grid:?}"
    );
    assert!(
        grid.top() > grid_before.top() + px(20.0),
        "the grid moved down under the banner: {grid_before:?} then {grid:?}"
    );
    assert!(
        (banner.size.height - px(36.0)).abs() <= px(1.5),
        "the banner is one line, 36 high: {banner:?}"
    );
    for selector in [
        "terminal.failure.headline",
        "terminal.failure.next",
        "terminal.failure.details",
        "terminal.failure.dismiss",
    ] {
        assert_inside_box(bounds_of(cx, selector), banner, selector);
    }
    assert_pointer_target(cx, "terminal.failure.next");
    assert_pointer_target(cx, "terminal.failure.dismiss");
    // The last screen is still there under it.
    let row = bounds_of(cx, "terminal.row.0");
    assert!(
        row.top() >= banner.bottom() - px(0.5),
        "{row:?} under {banner:?}"
    );

    cx.simulate_resize(narrow_window());
    largest_text_size(&view, cx);
    cx.run_until_parked();
    let viewport = cx.update(|window, _app| window.viewport_size());
    for selector in [
        "terminal.failure",
        "terminal.failure.headline",
        "terminal.failure.next",
        "terminal.failure.details",
        "terminal.failure.dismiss",
        "terminal.bar",
    ] {
        assert_fits_inside(bounds_of(cx, selector), viewport, selector);
    }
    assert_bar_controls_inside(cx, &drawn_bar_controls(true));

    // The step on the banner is the real one: the reconnect starts.
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    click(cx, "terminal.failure.next");
    assert!(
        cx.update(|_window, app| view.read(app).pane_of(id).is_none()),
        "the ended terminal is gone once the reconnect starts"
    );
    assert!(
        cx.debug_bounds("remote.dialog").is_some(),
        "an attempt that asks for the password states itself in its own card"
    );
}

/// The details unfold under the banner: the whole diagnostic in the monospace face, no
/// taller than 160 and scrolling past that, with a command that copies all of it; a
/// long diagnostic stays inside the window and leaves the bar on screen at 720x480 and
/// 115% (ADR-6, R5).
#[gpui::test]
async fn a_long_diagnostic_unfolds_under_the_banner_scrolls_and_copies(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    while cx.update(|_window, app| view.read(app).workspace().motion()) != Motion::Reduced {
        cx.update(|_window, app| view.update(app, |view, cx| view.cycle_motion(cx)));
        cx.run_until_parked();
    }
    let id = live_remote(cx, &view);
    let long = (0..14)
        .map(|line| format!("{line}: {LONG_LOSS}"))
        .collect::<Vec<_>>()
        .join("\n");
    lose_pane_with(&view, cx, id, &long);
    assert!(cx.debug_bounds("terminal.failure.detail").is_none());
    click(cx, "terminal.failure.details");
    // The window asks for the second frame a long diagnostic is laid out over; the
    // test platform does not run that request, so the test draws it.
    redraw(cx);
    let banner = bounds_of(cx, "terminal.failure");
    let detail = bounds_of(cx, "terminal.failure.detail");
    let text = bounds_of(cx, "terminal.failure.diagnostic");
    let grid = bounds_of(cx, "terminal.viewport");
    assert!(
        detail.top() >= banner.bottom() - px(0.5) && detail.bottom() <= grid.top() + px(0.5),
        "the details unfold between the banner and the grid: {banner:?} {detail:?} {grid:?}"
    );
    assert!(
        detail.size.height <= px(crate::app::view::banner::DIAGNOSTIC_MAX_HEIGHT) + px(0.5),
        "the details are at most 160 high: {detail:?}"
    );
    assert!(
        text.size.height > detail.size.height,
        "a long diagnostic is taller than its box, so it scrolls: {text:?} in {detail:?}"
    );
    assert!(
        text.size.width <= detail.size.width + px(0.5),
        "the diagnostic wraps at the box's width: {text:?} in {detail:?}"
    );
    click(cx, "terminal.failure.copy");
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    // The diagnostic is the failure as the session states it - which session stopped,
    // then its reason - and the copy takes every line of it.
    assert!(
        copied.ends_with(crate::app::workspace::sanitize_diagnostic(&long).as_str()),
        "the copy takes the whole diagnostic: {copied:?}"
    );

    cx.simulate_resize(narrow_window());
    largest_text_size(&view, cx);
    cx.run_until_parked();
    let viewport = cx.update(|window, _app| window.viewport_size());
    let detail = bounds_of(cx, "terminal.failure.detail");
    assert!(
        detail.size.height <= px(crate::app::view::banner::DIAGNOSTIC_MAX_HEIGHT * 2.0) + px(0.5),
        "{detail:?}"
    );
    for selector in [
        "terminal.failure",
        "terminal.failure.detail",
        "terminal.failure.copy",
        "terminal.bar",
    ] {
        assert_fits_inside(bounds_of(cx, selector), viewport, selector);
    }
    click(cx, "terminal.failure.details");
    assert!(!cx.update(|_window, app| view.read(app).diagnostics_open(id)));
}

#[gpui::test]
async fn block_rows_show_status_summary_duration_and_open_the_details(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("", cx);
    feed_blocks(&pane, cx, &[("echo hello", "hello", "133;D;0")]);
    assert!(
        cx.debug_bounds("terminal.block.1").is_some(),
        "the finished command is a row"
    );
    assert!(
        cx.debug_bounds("terminal.block.details.1").is_some(),
        "the row carries a details entry"
    );
    assert_eq!(details_open_for(&pane, cx), None);

    click(cx, "terminal.block.details.1");
    redraw(cx);
    assert!(
        details_open_for(&pane, cx).is_some(),
        "the details entry opens the block"
    );
    assert!(
        cx.debug_bounds("terminal.block.detail.command").is_some(),
        "the full command is drawn"
    );
    assert!(
        cx.debug_bounds("terminal.block.detail.output").is_some(),
        "the retained output is drawn"
    );
    assert!(
        cx.debug_bounds("terminal.block.detail.status").is_some(),
        "the status, exit and duration line is drawn"
    );
    assert!(
        cx.debug_bounds("terminal.block.detail.copy_command")
            .is_some()
            && cx
                .debug_bounds("terminal.block.detail.copy_output")
                .is_some()
            && cx.debug_bounds("terminal.block.detail.copy_both").is_some()
            && cx.debug_bounds("terminal.block.detail.rerun").is_some(),
        "the three copy ranges and the rerun are the detail actions"
    );

    click(cx, "terminal.block.details.1");
    assert_eq!(
        details_open_for(&pane, cx),
        None,
        "the same entry closes the details again"
    );
}

#[gpui::test]
async fn every_filter_combines_with_the_search_query(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("", cx);
    feed_blocks(
        &pane,
        cx,
        &[
            ("echo alpha", "alpha out", "133;D;0"),
            ("echo beta", "beta out", "133;D;2"),
            ("echo gamma", "gamma out", "133;D"),
        ],
    );
    // A running command on top of the three finished ones.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| {
            pane.feed_for_test(&block_bytes("echo delta", "partial", ""), cx)
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("state.loading.motion").is_some()
            || cx.debug_bounds("state.loading.still").is_some(),
        "a running row carries a shaped in-flight mark, not text alone"
    );
    let count =
        |cx: &mut VisualTestContext| cx.update(|_window, app| pane.read(app).search_state().blocks);
    assert_eq!(count(cx), 4, "all blocks are listed unfiltered");

    for (selector, expect) in [
        ("terminal.blocks.filter.running", 1),
        ("terminal.blocks.filter.unknown", 1),
        ("terminal.blocks.filter.failed", 1),
        ("terminal.blocks.filter.zero", 1),
        ("terminal.blocks.filter.all", 4),
    ] {
        click(cx, selector);
        assert_eq!(count(cx), expect, "{selector}");
    }

    // The query narrows whichever filter is active, with the same switches.
    click(cx, "terminal.search");
    cx.simulate_input("beta");
    cx.run_until_parked();
    assert_eq!(count(cx), 1, "the query narrows the unfiltered list");
    click(cx, "terminal.blocks.filter.failed");
    assert_eq!(count(cx), 1, "the failed block matches the query");
    click(cx, "terminal.blocks.filter.zero");
    assert_eq!(
        count(cx),
        0,
        "the zero-exit filter keeps nothing under the query"
    );
    assert!(
        cx.debug_bounds("terminal.blocks.empty").is_some(),
        "the empty state is drawn under the combined conditions"
    );
}

/// The bar under a terminal is 28 high and keeps files, split, search and the session's
/// menu on its line; the grid size, the presentation, copy and the font size are in that
/// menu, where they still work, and the bar fits 720x480 at 115% (ADR-7).
#[gpui::test]
async fn the_terminal_bar_keeps_files_split_search_and_more_and_its_tools_are_in_the_menu(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote terminal exists");

    let bar = bounds_of(cx, "terminal.bar");
    assert!(
        bar.size.height >= px(crate::app::terminal::SHELL_BAR_HEIGHT) - px(0.5)
            && bar.size.height <= px(crate::app::terminal::SHELL_BAR_HEIGHT) + px(1.5),
        "the bar is 28 high: {bar:?}"
    );
    for gone in [
        "terminal.grid.size",
        "terminal.mode",
        "terminal.copy",
        "terminal.font.decrease",
        "terminal.font.reset",
        "terminal.font.increase",
        "terminal.more",
    ] {
        assert!(
            cx.debug_bounds(gone).is_none(),
            "{gone} is in the menu, not on the bar"
        );
    }
    assert_bar_controls_inside(cx, &drawn_bar_controls(true));
    let side_panel_btn = bounds_of(cx, "session.ai");
    let notes_btn = bounds_of(cx, "session.notes");
    let search = bounds_of(cx, "terminal.search");
    let more = bounds_of(cx, "session.more");
    assert!(
        side_panel_btn.right() <= notes_btn.left() + px(0.5)
            && notes_btn.right() <= search.left() + px(0.5)
            && search.right() <= more.left() + px(0.5),
        "the bar reads AI, Notes, search, more: {side_panel_btn:?} {notes_btn:?} {search:?} {more:?}"
    );
    if let Some(files) = cx.debug_bounds("session.files") {
        assert!(
            files.right() <= side_panel_btn.left() + px(0.5),
            "files come before side-panel: {files:?} {side_panel_btn:?}"
        );
    }

    // The tools are in the session's menu, and they work from there.
    click(cx, "session.more");
    for entry in TOOL_ENTRIES {
        assert!(
            cx.debug_bounds(entry).is_some(),
            "{entry} is in the session's menu"
        );
    }
    let before = cx.update(|_window, app| pane.read(app).font_size());
    click(cx, "terminal.more.font.increase");
    assert!(
        cx.update(|_window, app| pane.read(app).font_size()) > before,
        "the menu's step makes the font larger"
    );
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "a font step leaves the menu open for the next one"
    );
    click(cx, "terminal.more.font.reset");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).font_size()),
        before,
        "the reset puts the default size back"
    );
    let mode = cx.update(|_window, app| pane.read(app).presentation());
    click(cx, "terminal.more.mode");
    assert_ne!(
        cx.update(|_window, app| pane.read(app).presentation()),
        mode,
        "the menu's switch changes the presentation"
    );
    assert!(
        !cx.update(|_window, app| view.read(app).session_more_open()),
        "a command closes the menu"
    );

    // 720x480 at 115%: the bar follows the text size and still holds its line.
    cx.simulate_resize(narrow_window());
    largest_text_size(&view, cx);
    cx.run_until_parked();
    let bar = bounds_of(cx, "terminal.bar");
    let bar_floor = Metrics::new(Zoom::Comfortable).scale(crate::app::terminal::SHELL_BAR_HEIGHT);
    assert!(
        bar.size.height >= bar_floor - px(0.5),
        "the bar follows the text size: {bar:?}, floor {bar_floor:?}"
    );
    assert_bar_controls_inside(cx, &drawn_bar_controls(true));
    assert_pointer_target(cx, "terminal.search");
    assert_pointer_target(cx, "session.more");
    click(cx, "session.more");
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert_fits_inside(
        bounds_of(cx, "session.more.menu"),
        viewport,
        "session.more.menu",
    );
}

/// Consolidated scenario covering: the_terminal_font_keys_step_and_reset_to_the_size_in_the_settings, the_font_steps_stop_at_the_smallest_and_the_largest_size.
#[gpui::test]
async fn terminal_font_keys_step_clamp_and_reset_to_settings(cx: &mut TestAppContext) {
    // --- the_terminal_font_keys_step_and_reset_to_the_size_in_the_settings ---
    {
        let (pane, cx) = pane_with("some output\r\n", cx);
        cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        let modifier = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        let before = sent_bytes(&pane, cx);
        let size =
            |cx: &mut VisualTestContext| cx.update(|_window, app| pane.read(app).font_size());

        // The settings chose 16px: that is what this pane starts at and goes back to.
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| pane.set_base_font_size_for_test(16.0, cx));
        });
        cx.simulate_keystrokes(&format!("{modifier}-="));
        cx.simulate_keystrokes(&format!("{modifier}-="));
        assert_eq!(size(cx), 18.0, "Ctrl+= steps the terminal font up");
        cx.simulate_keystrokes(&format!("{modifier}--"));
        assert_eq!(size(cx), 17.0, "Ctrl+- steps it down");
        cx.simulate_keystrokes(&format!("{modifier}-0"));
        assert_eq!(
            size(cx),
            16.0,
            "Ctrl+0 goes back to the size in the settings"
        );
        assert_eq!(
            sent_bytes(&pane, cx),
            before,
            "the font keys change the drawing and write nothing to the program"
        );

        // The menu names the keys and says what reset goes back to.
        click(cx, "terminal.more");
        let reset = cx.update(|_window, app| pane.read(app).font_reset_label_for_test());
        assert!(
            reset.contains("16"),
            "reset names the settings' size: {reset}"
        );
    }
    close_test_windows(cx);
    // --- the_font_steps_stop_at_the_smallest_and_the_largest_size ---
    {
        let (pane, cx) = pane_with("x", cx);
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.set_base_font_size_for_test(shellune_terminal::MIN_FONT_SIZE, cx);
            });
        });
        cx.update(|_window, app| pane.update(app, |pane, cx| pane.open_tools_menu_for_test(cx)));
        cx.run_until_parked();
        let rows = cx.update(|_window, app| pane.read(app).more_menu_selectable_for_test());
        assert_eq!(
            (rows[4], rows[5]),
            (false, true),
            "at the smallest size only the larger step is offered"
        );
        cx.update(|_window, app| {
            pane.update(app, |pane, cx| {
                pane.set_base_font_size_for_test(shellune_terminal::MAX_FONT_SIZE, cx);
            });
        });
        let rows = cx.update(|_window, app| pane.read(app).more_menu_selectable_for_test());
        assert_eq!(
            (rows[4], rows[5]),
            (true, false),
            "at the largest size only the smaller step is offered"
        );
    }
}

/// Every command of the pane's own tools menu starts its words at one edge: a command
/// without an icon keeps the icon's room empty, and reset carries the circular arrow,
/// so the words line up whichever of them carry an icon (R6). The grid size row is a
/// statement, not a command, and is not measured.
#[gpui::test]
async fn every_command_of_the_tools_menu_starts_its_words_at_one_edge(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("x", cx);
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.open_tools_menu_for_test(cx)));
    cx.run_until_parked();
    let first = bounds_of(cx, "terminal.more.mode.label");
    for (label, entry) in [
        ("terminal.more.copy.label", "terminal.more.copy"),
        (
            "terminal.more.font.decrease.label",
            "terminal.more.font.decrease",
        ),
        (
            "terminal.more.font.increase.label",
            "terminal.more.font.increase",
        ),
        ("terminal.more.font.reset.label", "terminal.more.font.reset"),
    ] {
        let words = bounds_of(cx, label);
        assert!(
            (words.left() - first.left()).abs() < px(0.5),
            "{label} starts where the first command's words start: {words:?} vs {first:?}"
        );
        assert!(
            words.left() > bounds_of(cx, entry).left() + px(0.5),
            "{label} sits after the icon's room, not at the entry's edge"
        );
    }
}
