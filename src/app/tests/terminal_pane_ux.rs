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

    // Ctrl/Cmd+A selects all in the TextField, copies cleanly without shell leak, and typing replaces all.
    let select_all_stroke = format!("{}-a", Platform::current().keystroke_modifier());
    cx.simulate_keystrokes(&select_all_stroke);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_selection_for_test()),
        Some(0.."alpha beta".len()),
    );
    assert!(cx.debug_bounds("terminal.search.query").is_some());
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
    theme::set_zoom(Zoom::Regular);
    redraw(cx);
    let regular_pill = bounds_of(cx, "terminal.scroll_bottom");
    assert!(
        regular_pill.size.width > compact_pill.size.width,
        "scroll_bottom_pill scales with text zoom: compact={compact_pill:?}, regular={regular_pill:?}"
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
async fn terminal_overlays_fit_in_both_languages_and_themes_in_focus_mode(cx: &mut TestAppContext) {
    use crate::app::keymap::ToggleFocusMode;

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the remote session has a terminal");
    feed_terminal_overlay_fixture(&pane, cx);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, _app| window.viewport_size()),
        design_window(),
        "overlays use the desktop viewport"
    );
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            // Measure settled overlay geometry deterministically without mid-flight
            // `Enter::Rise` entrance travel racing fast test CPUs.
            view.workspace_mut_for_test()
                .set_motion(theme::Motion::Reduced);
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
        "the viewport is measured in focus mode"
    );
    assert_terminal_overlay_geometry(cx, true);
    cx.dispatch_action(ToggleFocusMode);
    cx.run_until_parked();
    theme::set_motion(theme::Motion::Full);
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
/// details and a close, inside the window (ADR-6, R5).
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

    cx.simulate_resize(design_window());
    focus_root(&view, cx);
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
    // Editing and running are separate. Copies stay in More.
    assert!(cx.debug_bounds("terminal.block.detail.edit").is_some());
    assert!(
        cx.debug_bounds("terminal.block.detail.rerun").is_some()
            && cx.debug_bounds("terminal.block.detail.more").is_some(),
        "run again and More are the detail actions"
    );
    for copy in [
        "terminal.block.detail.copy_command",
        "terminal.block.detail.copy_output",
        "terminal.block.detail.copy_both",
    ] {
        assert!(
            cx.debug_bounds(copy).is_none(),
            "{copy} is in the More menu, not on the details"
        );
    }
    click(cx, "terminal.block.detail.more");
    redraw(cx);
    for copy in [
        "terminal.block.detail.copy_command",
        "terminal.block.detail.copy_output",
        "terminal.block.detail.copy_both",
    ] {
        assert_inside_bounds(
            bounds_of(cx, copy),
            bounds_of(cx, "terminal.block.detail.more.menu"),
            copy,
        );
    }
    click(cx, "terminal.block.detail.more");
    assert!(
        !cx.update(|_window, app| pane.read(app).block_more_open_for_test()),
        "More closes the menu it opened"
    );

    click(cx, "terminal.block.details.1");
    assert_eq!(
        details_open_for(&pane, cx),
        None,
        "the same entry closes the details again"
    );
}

/// The bar under a terminal is 28 high and keeps files, AI/Notes, monitor and the
/// session's menu on its line, with no search button; the presentation and the font size
/// are in that menu, where they still work, and the bar remains visible (ADR-1).
#[gpui::test]
async fn the_terminal_bar_keeps_files_sidebar_monitor_and_more_and_its_tools_are_in_the_menu(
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
            "{gone} is in a menu, not on the bar"
        );
    }
    // Keep the bottom bar minimal: secondary tools like Find live inside `session.more`.
    assert!(
        cx.debug_bounds("terminal.search").is_none(),
        "terminal.search lives in session.more rather than cluttering the bottom bar"
    );
    assert_bar_controls_inside(cx, &drawn_bar_controls(true));
    for old in ["session.ai", "session.notes", "session.snippets"] {
        assert!(
            cx.debug_bounds(old).is_none(),
            "{old} should no longer be on the bar"
        );
    }
    // One rhythm: equal squares, equally far apart, on one line (R2).
    let mut icons = vec![
        "session.sidebar.ai",
        "session.sidebar.notes",
        "session.monitor",
        "workbench.drawer.toggle",
        "session.more",
    ];
    if cx.debug_bounds("session.files").is_some() {
        icons.insert(0, "session.files");
    }
    let boxes: Vec<_> = icons.iter().map(|icon| bounds_of(cx, icon)).collect();
    let step = boxes[1].left() - boxes[0].left();
    for (pair, names) in boxes.windows(2).zip(icons.windows(2)) {
        assert_eq!(pair[0].size, pair[1].size, "{names:?}");
        assert_eq!(pair[0].size.width, pair[0].size.height, "{names:?}");
        assert_eq!(pair[0].top(), pair[1].top(), "{names:?}");
        assert!(
            (pair[1].left() - pair[0].left() - step).abs() < px(0.1) && step > pair[0].size.width,
            "{names:?} are not evenly spaced: {pair:?}"
        );
    }

    // Copy stays in the right-click menu even with a selection: nothing is in both.
    cx.update(|_, app| pane.update(app, |pane, cx| pane.select_for_test((0, 0), (0, 2), cx)));
    click(cx, "session.more");
    assert!(cx.debug_bounds("terminal.more.copy").is_none());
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
    click(cx, "session.more.display");
    click(cx, "session.more.command_blocks");
    assert_ne!(
        cx.update(|_window, app| pane.read(app).presentation()),
        mode,
        "the menu's switch changes the presentation"
    );
    assert!(
        !cx.update(|_window, app| view.read(app).session_more_open()),
        "a command closes the menu"
    );

    cx.simulate_resize(design_window());
    focus_root(&view, cx);
    cx.run_until_parked();
    let bar = bounds_of(cx, "terminal.bar");
    let bar_floor = Metrics::new(Zoom::Regular).scale(crate::app::terminal::SHELL_BAR_HEIGHT);
    assert!(
        bar.size.height >= bar_floor - px(0.5),
        "the bar follows the text size: {bar:?}, floor {bar_floor:?}"
    );
    assert_bar_controls_inside(cx, &drawn_bar_controls(true));
    assert_pointer_target(cx, "session.monitor");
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
            (rows[3], rows[5]),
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
            (rows[3], rows[5]),
            (true, false),
            "at the largest size only the smaller step is offered"
        );
    }
}

/// The clipboard text of the pane's last copy.
fn last_copy_of(pane: &Entity<TerminalPane>, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_window, app| pane.read(app).last_copy_for_test().map(str::to_owned))
}

/// Each copy of the details' "More" menu puts exactly its range on the clipboard,
/// from the pointer and from the keyboard alike (R5).
#[gpui::test]
async fn copy_parts_put_exactly_their_range_on_the_clipboard(cx: &mut TestAppContext) {
    let (pane, cx) = pane_with("", cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    feed_blocks(&pane, cx, &[("echo hello", "first\nsecond", "133;D;0")]);
    click(cx, "terminal.block.details.1");
    redraw(cx);
    let retained = cx.update(|_window, app| pane.read(app).command_blocks()[0].output.clone());
    let expected = [
        (
            "terminal.block.detail.copy_command",
            "echo hello".to_owned(),
            "copy command is exactly the command",
        ),
        (
            "terminal.block.detail.copy_output",
            retained.clone(),
            "copy output is exactly the retained output, nothing added or cut",
        ),
        (
            "terminal.block.detail.copy_both",
            format!("echo hello\n{retained}"),
            "copy both is the command, a newline and the retained output",
        ),
    ];

    click(cx, "terminal.block.detail.more");
    redraw(cx);
    let command_bounds = bounds_of(cx, "terminal.block.detail.copy_command");
    let output_bounds = bounds_of(cx, "terminal.block.detail.copy_output");
    let both_bounds = bounds_of(cx, "terminal.block.detail.copy_both");
    let overlap = |a: gpui::Bounds<Pixels>, b: gpui::Bounds<Pixels>| {
        a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
    };
    assert!(
        !overlap(command_bounds, output_bounds)
            && !overlap(output_bounds, both_bounds)
            && !overlap(command_bounds, both_bounds),
        "the menu's copies must not overlap: {command_bounds:?} {output_bounds:?} {both_bounds:?}"
    );
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert_fits_inside(
        bounds_of(cx, "terminal.block.detail.more.menu"),
        viewport,
        "terminal.block.detail.more.menu",
    );
    click(cx, "terminal.block.detail.more");

    // By pointer: More, then the copy.
    for (selector, expect, why) in &expected {
        click(cx, "terminal.block.detail.more");
        redraw(cx);
        click(cx, selector);
        assert_eq!(
            last_copy_of(&pane, cx).as_deref(),
            Some(expect.as_str()),
            "{why}"
        );
        assert!(
            !cx.update(|_window, app| pane.read(app).block_more_open_for_test()),
            "choosing a copy closes the menu"
        );
    }

    // By keyboard, in the other order so each copy replaces a different text: the
    // panel's key, Tab to the rows and to the actions, the arrow to More, Enter to
    // open it and the arrows to the copy.
    let (_, _, blocks_key, _, _) = interface_keys();
    let before = sent_bytes(&pane, cx);
    cx.simulate_keystrokes(blocks_key);
    cx.simulate_keystrokes("tab tab");
    cx.run_until_parked();
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Detail(0)
    );
    // More is the last action, after run again and the hand-over to the assistant.
    cx.simulate_keystrokes("left");
    let more = blocks_part_of(&pane, cx);
    assert_ne!(
        more,
        crate::app::terminal::BlocksPart::Detail(0),
        "More comes after run again"
    );
    for (index, (_, expect, why)) in expected.iter().enumerate().rev() {
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            blocks_part_of(&pane, cx),
            crate::app::terminal::BlocksPart::DetailMenu(0),
            "Enter on More opens the menu onto its first command"
        );
        for _ in 0..index {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            last_copy_of(&pane, cx).as_deref(),
            Some(expect.as_str()),
            "{why}"
        );
        assert_eq!(
            blocks_part_of(&pane, cx),
            more,
            "the keyboard is back on More once a copy is chosen"
        );
    }
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "copying from the menu writes nothing to the shell"
    );
}

#[gpui::test]
async fn block_output_pages_without_moving_actions_and_never_outlives_its_filter(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("", cx);
    cx.simulate_resize(design_window());
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let output = (1..=80)
        .map(|index| format!("test #{index} ok\r\n"))
        .collect::<String>();
    feed_blocks(
        &pane,
        cx,
        &[
            ("run suite", &output, "133;D;0"),
            ("check config", "failed", "133;D;1"),
        ],
    );
    let before = sent_bytes(&pane, cx);
    let (_, _, blocks_key, _, _) = interface_keys();
    cx.simulate_keystrokes(blocks_key);
    cx.simulate_keystrokes("tab enter tab");
    cx.run_until_parked();
    redraw(cx);
    let panel = bounds_of(cx, "terminal.blocks");
    let row = bounds_of(cx, "terminal.block.1");
    let reader = bounds_of(cx, "terminal.block.detail.reader");
    let actions = bounds_of(cx, "terminal.block.detail.actions");
    let first = bounds_of(cx, "terminal.block.detail.output");
    assert_inside_box(actions, panel, "command actions");
    assert_inside_box(reader, panel, "retained output");
    assert!(
        row.right() <= reader.left(),
        "{row:?} should be next to {reader:?}"
    );
    assert!(reader.size.height >= px(140.0), "{reader:?}");
    assert!(actions.bottom() <= reader.top());
    assert_eq!(
        cx.update(|_, app| pane.read(app).block_panel_scroll_metrics_for_test()),
        (0.0, 0.0)
    );
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    let page = bounds_of(cx, "terminal.block.detail.output");
    assert!(page.top() < first.top());
    assert_eq!(bounds_of(cx, "terminal.block.detail.actions"), actions);
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert!(bounds_of(cx, "terminal.block.detail.output").bottom() <= reader.bottom() + px(0.5));
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(
        bounds_of(cx, "terminal.block.detail.output").origin,
        first.origin
    );
    click(cx, "terminal.blocks.filter.failed");
    assert!(details_open_for(&pane, cx).is_none());
    assert!(cx.debug_bounds("terminal.block.detail.rerun").is_none());
    click(cx, "terminal.block.2");
    assert_eq!(details_open_for(&pane, cx).unwrap().get(), 2);
    click(cx, "terminal.block.detail.close");
    assert!(details_open_for(&pane, cx).is_none());
    click(cx, "terminal.blocks.hide");
    assert!(cx.debug_bounds("terminal.blocks").is_none());
    assert!(!cx.update(|_, app| pane.read(app).blocks_focused_for_test()));
    assert_eq!(sent_bytes(&pane, cx), before);
}

#[gpui::test]
async fn the_blocks_keyboard_walk_reaches_every_layer_and_escape_steps_back(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("", cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    feed_blocks(
        &pane,
        cx,
        &[
            ("echo one", "one", "133;D;0"),
            ("echo two", "two", "133;D;0"),
            ("echo three", "three", "133;D;2"),
        ],
    );
    redraw(cx);
    let (_, _, blocks_key, _, _) = interface_keys();
    let before = sent_bytes(&pane, cx);

    cx.simulate_keystrokes(blocks_key);
    cx.run_until_parked();
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Filters
    );
    // The filters apply while the arrows walk them.
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().blocks),
        1,
        "the failed filter is applied by walking onto it"
    );
    cx.simulate_keystrokes("left");
    cx.simulate_keystrokes("left");
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).search_state().blocks),
        3,
        "and back to all"
    );

    cx.simulate_keystrokes("tab");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Rows
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).block_row_for_test()),
        1,
        "the arrows select rows"
    );
    cx.simulate_keystrokes("up");
    assert_eq!(
        cx.update(|_window, app| pane.read(app).block_row_for_test()),
        0
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(details_open_for(&pane, cx).is_some());
    // Tab reaches the editor first. Enter is not pressed there:
    // this walk must write nothing.
    cx.simulate_keystrokes("tab");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Detail(0)
    );
    // Tab inside the actions walks them, and Shift+Tab comes round from the first
    // to the last, More.
    cx.simulate_keystrokes("tab");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Detail(1),
        "Tab moves to the next action"
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Detail(0)
    );
    cx.simulate_keystrokes("shift-tab");
    let more = blocks_part_of(&pane, cx);
    assert_ne!(more, crate::app::terminal::BlocksPart::Detail(0));
    // Enter on More opens its menu, the arrows walk it.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::DetailMenu(0)
    );
    assert!(cx.update(|_window, app| pane.read(app).block_more_open_for_test()));
    cx.simulate_keystrokes("down");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::DetailMenu(1)
    );
    cx.simulate_keystrokes("up");
    // Enter on copy command copies the command exactly, and closes the menu.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| pane.read(app).last_copy_for_test().map(str::to_owned)),
        Some("echo one".to_owned()),
        "Enter on copy command copies exactly the command"
    );
    assert!(!cx.update(|_window, app| pane.read(app).block_more_open_for_test()));
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "the whole walk writes nothing to the shell"
    );

    // Escape steps back one layer at a time: menu → actions → rows → close details
    // → grid.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|_window, app| pane.read(app).block_more_open_for_test()));
    cx.simulate_keystrokes("escape");
    assert_eq!(
        blocks_part_of(&pane, cx),
        more,
        "the first Escape closes the menu and stays on More"
    );
    assert!(!cx.update(|_window, app| pane.read(app).block_more_open_for_test()));
    cx.simulate_keystrokes("escape");
    assert_eq!(
        blocks_part_of(&pane, cx),
        crate::app::terminal::BlocksPart::Rows
    );
    assert!(
        details_open_for(&pane, cx).is_some(),
        "the details are still open"
    );
    cx.simulate_keystrokes("escape");
    assert_eq!(
        details_open_for(&pane, cx),
        None,
        "the next Escape closes the details"
    );
    assert!(
        cx.update(|_window, app| pane.read(app).blocks_focused_for_test()),
        "still in the panel"
    );
    cx.simulate_keystrokes("escape");
    assert!(
        !cx.update(|_window, app| pane.read(app).blocks_focused_for_test()),
        "the last Escape hands the keyboard back to the grid"
    );
    assert_eq!(
        sent_bytes(&pane, cx),
        before,
        "and nothing ever reached the shell"
    );
}

/// A menu of the blocks panel that is no longer drawn does not keep the window's
/// Escape: "More" left open when a full-screen program takes the alternate screen is
/// closed with the panel it stood in, and the next Escape is the program's (R5).
#[gpui::test]
async fn a_more_menu_hidden_by_the_alternate_screen_leaves_escape_to_the_program(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(b"", Some(window), cx);
        });
    });
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("the session has a terminal");
    feed_blocks(&pane, cx, &[("echo hi", "hi", "133;D;0")]);
    click(cx, "terminal.block.details.1");
    redraw(cx);
    click(cx, "terminal.block.detail.more");
    redraw(cx);
    assert!(cx.update(|_window, app| pane.read(app).block_more_open_for_test()));

    // A program takes the screen: the panel and its menu are not drawn any more.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049h", cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_window, app| pane.read(app).alternate_for_test()));
    assert!(
        !cx.update(|_window, app| pane.read(app).shows_blocks_for_test()),
        "the alternate screen hides the blocks panel"
    );
    // The test window keeps a selector's last bounds, so the menu's absence is read
    // from the state it is drawn from.
    assert!(
        !cx.update(|_window, app| pane.read(app).block_more_open_for_test()),
        "a menu that is not drawn is not open"
    );

    let before = sent_bytes(&pane, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let mut expected = before;
    expected.extend_from_slice(b"\x1b");
    assert_eq!(
        sent_bytes(&pane, cx),
        expected,
        "the first Escape after the program took the screen is the program's"
    );

    // Back on the primary screen the panel returns without the menu.
    cx.update(|_window, app| {
        pane.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049l", cx));
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(cx.update(|_window, app| pane.read(app).shows_blocks_for_test()));
    assert!(
        !cx.update(|_window, app| pane.read(app).block_more_open_for_test()),
        "the menu does not come back with the panel"
    );
}

/// A session that is over draws its last screen in the dimmed ink, and that output
/// can still be selected and copied (R4).
#[gpui::test]
async fn an_ended_session_dims_its_last_screen_and_its_output_still_copies(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("old output line\r\nsecond line", cx);
    let ink_at = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| pane.read(app).cell_ink_for_test(0, 0))
            .expect("the first cell is drawn")
    };
    let live = ink_at(cx);
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.end_for_test(cx)));
    cx.run_until_parked();
    redraw(cx);
    let ended = ink_at(cx);
    assert_ne!(live, ended, "the ended pane's text is drawn quieter");

    let from = grid_point_at(cx, &pane, 0.5, 0.25);
    let to = grid_point_at(cx, &pane, 0.5, 9.75);
    assert_eq!(
        drag_in_grid(cx, &pane, from, to, Modifiers::default()),
        Some("old output".to_owned()),
        "the old output is still selected by a drag"
    );
    click(cx, "terminal.more");
    click(cx, "terminal.more.copy");
    assert_eq!(
        last_copy_of(&pane, cx).as_deref(),
        Some("old output"),
        "and copied by the tools menu"
    );
}

/// The tools menu states the grid size in the font size's tooltip rather than on a row
/// of its own (ADR-6): the keyboard starts on the commands, the font row holds its
/// smaller step, its size and its larger step on one line, and a press on the size at
/// the default changes nothing.
#[gpui::test]
async fn the_grid_size_is_stated_by_the_font_size_and_its_press_does_nothing_at_the_default(
    cx: &mut TestAppContext,
) {
    let (pane, cx) = pane_with("x", cx);
    click(cx, "terminal.more");
    redraw(cx);
    let rows = cx.update(|_window, app| pane.read(app).more_menu_selectable_for_test());
    assert_eq!(
        (rows[1], rows[2]),
        (true, false),
        "the command blocks switch is a command and the hairline under it is skipped"
    );
    assert!(cx.debug_bounds("terminal.more.size").is_none());
    let font = bounds_of(cx, "terminal.more.font");
    for part in [
        "terminal.more.font.decrease",
        "terminal.more.font.reset",
        "terminal.more.font.increase",
    ] {
        assert_inside_box(bounds_of(cx, part), font, part);
    }
    let decrease = bounds_of(cx, "terminal.more.font.decrease");
    let reset = bounds_of(cx, "terminal.more.font.reset");
    let increase = bounds_of(cx, "terminal.more.font.increase");
    assert!(
        decrease.right() <= reset.left() + px(0.5) && reset.right() <= increase.left() + px(0.5),
        "the row reads smaller, the size, larger: {decrease:?} {reset:?} {increase:?}"
    );
    hover(cx, "terminal.more.font.reset");
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    let tip = crate::app::components::take_shown_tooltip().unwrap_or_default();
    let grid = cx.update(|_window, app| pane.read(app).grid_label());
    assert!(
        tip.contains(&grid),
        "the size's tooltip states the grid size {grid}: {tip:?}"
    );
    let font = cx.update(|_window, app| pane.read(app).font_size());
    let presentation = cx.update(|_window, app| pane.read(app).presentation());
    let before = sent_bytes(&pane, cx);
    click(cx, "terminal.more.font.reset");
    assert!(
        cx.update(|_window, app| pane.read(app).more_menu_open_for_test()),
        "pressing the size leaves the menu open"
    );
    assert_eq!(cx.update(|_window, app| pane.read(app).font_size()), font);
    assert_eq!(
        cx.update(|_window, app| pane.read(app).presentation()),
        presentation
    );
    assert_eq!(sent_bytes(&pane, cx), before, "and writes nothing");
}

fn add_window_search_split(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> SessionId {
    let sources = cx.update(|_, app| view.read(app).search_sources(app).len());
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.split_active_for_test(SplitAxis::LeftRight, window, cx);
        })
    });
    cx.run_until_parked();
    let waiting = cx.update(|_, app| {
        let view = view.read(app);
        view.leaf_ids_for_test()
            .into_iter()
            .find(|id| view.leaf_snapshot_for_test(*id).unwrap().0)
            .unwrap()
    });
    assert_eq!(
        cx.update(|_, app| view.read(app).search_sources(app).len()),
        sources,
        "a waiting split is excluded from window search"
    );
    cx.update(|_, app| view.update(app, |view, cx| view.connect_leaf_for_test(waiting, cx)));
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(
                vec![
                    shellune_ssh::RemoteEvent::Connected,
                    shellune_ssh::RemoteEvent::Data(b"right process\r\n".to_vec()),
                ],
                cx,
            );
            view.pump_remote_once(cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        view.read(app)
            .leaf_snapshot_for_test(waiting)
            .unwrap()
            .2
            .unwrap()
    })
}

#[gpui::test]
async fn window_search_hidden_split_reflow_and_stale_regex_warning(cx: &mut TestAppContext) {
    jump_to_wrapped_match_in_hidden_split(cx, false, "ERR");
    close_test_windows(cx);
    jump_to_wrapped_match_in_hidden_split(cx, true, "ERR");
    close_test_windows(cx);
    jump_to_wrapped_match_in_hidden_split(cx, true, "^ERR");
}

fn jump_to_wrapped_match_in_hidden_split(cx: &mut TestAppContext, widen: bool, query: &str) {
    let dir = TempDir::new("window-search-zoom");
    let (view, cx, left, _) = connected_remote_tab(cx, &dir, X11Forwarding::Off, vec![]);
    if widen {
        cx.simulate_resize(design_window());
        cx.run_until_parked();
    }
    let right = add_window_search_split(cx, &view);
    let [origin, target] =
        cx.update(|_, app| [left, right].map(|id| view.read(app).pane_of(id).unwrap().clone()));
    cx.update(|window, app| view.update(app, |view, cx| view.activate_in(left, window, cx)));
    cx.run_until_parked();
    let cols = cx.update(|_, app| {
        target.update(app, |pane, cx| {
            let cols = pane.grid().cols;
            // Both hits start at column zero until a wider grid joins the wrapped rows.
            let line = format!("\r\nERR{}ERR\r\n", "x".repeat(cols - 3));
            pane.feed_for_test(line.as_bytes(), cx);
            cols
        })
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::app::actions::ZoomPane);
    cx.run_until_parked();
    let zoomed = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .workspace()
                .layout()
                .active_tab()
                .unwrap()
                .zoomed()
        })
    };
    assert!(zoomed(cx).is_some());
    if widen {
        cx.simulate_resize(wide_representative_window());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, app| target.read(app).grid().cols), cols);
    }
    let sent = sent_bytes(&origin, cx);
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.simulate_keystrokes("alt-w");
    let anchored = query.starts_with('^');
    if anchored {
        cx.simulate_keystrokes("alt-r");
    }
    cx.simulate_input(query);
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 2,
            total: 2
        }
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(right)
    );
    if anchored {
        assert!(
            cx.debug_bounds("terminal.window.stale").is_some(),
            "stale bounds missing: target_note={:?} target_cols={} old_cols={} target_query={:?} target_open={}",
            search_state_of(&target, cx).note,
            cx.update(|_, app| target.read(app).grid().cols),
            cols,
            search_state_of(&target, cx).query,
            search_state_of(&target, cx).open,
        );
        assert_eq!(search_state_of(&target, cx).note, SearchNote::Stale);
        cx.update(|_, app| target.update(app, |pane, cx| pane.feed_for_test(b"\r\nmore\r\n", cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("terminal.window.stale").is_some());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            search_state_of(&target, cx).note,
            SearchNote::Position {
                position: 1,
                total: 1
            }
        );
    } else {
        assert_eq!(
            search_state_of(&target, cx).note,
            SearchNote::Position {
                position: 2,
                total: 2
            }
        );
    }
    // Editing the query is a new search and may select a neighbouring match.
    cx.simulate_input("x");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&target, cx).note,
        SearchNote::Position {
            position: 1,
            total: 1
        }
    );
    let revealed_cols = cx.update(|_, app| target.read(app).grid().cols);
    if widen {
        assert!(revealed_cols >= cols + 3);
    } else {
        assert_eq!(revealed_cols, cols);
    }
    assert_eq!(zoomed(cx), None);
    assert_eq!(sent_bytes(&origin, cx), sent);
}

#[gpui::test]
async fn window_search_jumps_to_the_exact_split_and_preserves_other_queries(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("window-search-split");
    let (view, cx, first, _) = connected_remote_tab(cx, &dir, X11Forwarding::Off, vec![]);
    let left = live_remote_second(cx, &view, first);
    let right = add_window_search_split(cx, &view);
    let [origin, target, other] = cx.update(|_, app| {
        [first, left, right].map(|id| view.read(app).pane_of(id).unwrap().clone())
    });
    cx.update(|window, app| {
        for pane in [&origin, &target, &other] {
            pane.update(app, |pane, cx| pane.feed_for_test(b"\r\ntrace42\r\n", cx));
        }
        view.update(app, |view, cx| view.activate_in(right, window, cx));
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.simulate_input("right");
    cx.run_until_parked();
    let before = search_state_of(&other, cx).query;
    show_remote_terminal(cx, &view, first);
    let sent = sent_bytes(&origin, cx);
    cx.dispatch_action(crate::app::actions::TerminalSearch);
    cx.simulate_keystrokes("alt-w");
    cx.simulate_input("trace42");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 1,
            total: 3
        }
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(first)
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(left)
    );
    assert!(cx.update(|window, app| target.read(app).focus_handle().is_focused(window)));
    assert_eq!(
        search_state_of(&target, cx).note,
        SearchNote::Position {
            position: 1,
            total: 1
        }
    );
    assert_eq!(search_state_of(&other, cx).query, before);
    assert_eq!(sent_bytes(&origin, cx), sent);
}

#[gpui::test]
async fn window_search_cancels_replaced_scans_and_rejects_disappeared_sources(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("window-search-stale");
    let (view, cx, first, _) = connected_remote_tab(cx, &dir, X11Forwarding::Off, vec![]);
    let second = live_remote_second(cx, &view, first);
    let [origin, target] =
        cx.update(|_, app| [first, second].map(|id| view.read(app).pane_of(id).unwrap().clone()));
    cx.update(|_, app| {
        origin.update(app, |pane, cx| {
            pane.feed_for_test(&b"\r\nfragment ".repeat(1600), cx)
        });
        target.update(app, |pane, cx| {
            pane.feed_for_test(b"\r\nTraceXYZ\r\n\x1b[?1049hTraceXYZ", cx)
        });
    });
    show_remote_terminal(cx, &view, first);
    let sent = sent_bytes(&origin, cx);
    find_in_terminal(cx);
    click(cx, "terminal.search.window");
    cx.simulate_input("fragment");
    cx.simulate_keystrokes("ctrl-u");
    cx.simulate_input("tracexyz");
    cx.run_until_parked();
    assert_eq!(search_state_of(&origin, cx).note, SearchNote::Empty);
    cx.update(|_, app| target.update(app, |pane, cx| pane.feed_for_test(b"\x1b[?1049l", cx)));
    click(cx, "terminal.search.case");
    assert_eq!(search_state_of(&origin, cx).note, SearchNote::Empty);
    click(cx, "terminal.search.case");
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 1,
            total: 1
        }
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let tab = view.workspace().tab_of_session(second).unwrap();
            view.close_tab_for_test(tab, cx);
        })
    });
    cx.run_until_parked();
    let replacement = live_remote_second(cx, &view, first);
    assert_ne!(replacement, second);
    show_remote_terminal(cx, &view, first);
    click(cx, "terminal.window.row.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(first)
    );
    assert!(cx.debug_bounds("terminal.window.stale").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(search_state_of(&origin, cx).note, SearchNote::Empty);
    assert!(cx.debug_bounds("terminal.window.stale").is_none());
    let new_pane = cx.update(|_, app| view.read(app).pane_of(replacement).unwrap().clone());
    cx.update(|_, app| {
        new_pane.update(app, |pane, cx| {
            pane.feed_for_test(b"\r\nTraceXYZ\r\n", cx);
        })
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(first)
    );
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 1,
            total: 1
        }
    );
    click(cx, "terminal.search.clear");
    click(cx, "terminal.search.regex");
    cx.simulate_input("[");
    cx.run_until_parked();
    assert!(matches!(
        search_state_of(&origin, cx).note,
        SearchNote::Invalid(_)
    ));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!search_state_of(&origin, cx).open);
    assert_eq!(sent_bytes(&origin, cx), sent);
}

#[gpui::test]
async fn window_search_pages_refreshes_and_leaves_candidate_keys_to_the_ime(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    let dir = TempDir::new("window-search-refresh");
    let (view, cx, first, _) = connected_remote_tab(cx, &dir, X11Forwarding::Off, vec![]);
    let origin = cx.update(|_, app| view.read(app).pane_of(first).unwrap().clone());
    let field = cx.update(|_, app| {
        origin.update(app, |pane, cx| {
            pane.feed_for_test(&b"\r\nrelease-32 ".repeat(8), cx);
            pane.search_field_for_test()
        })
    });
    find_in_terminal(cx);
    let sent = sent_bytes(&origin, cx);
    click(cx, "terminal.search.window");
    cx.simulate_input("release-32");
    cx.run_until_parked();
    let previous = bounds_of(cx, "terminal.search.previous");
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 1,
            total: 8
        }
    );
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 4,
            total: 8
        }
    );
    assert_inside_box(
        bounds_of(cx, "terminal.window.row.3"),
        bounds_of(cx, "terminal.window.results"),
        "selected hit",
    );
    cx.update(|window, app| {
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "shi", None, window, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("up down pagedown shift-enter enter escape");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 4,
            total: 8
        }
    );
    cx.update(|window, app| field.update(app, |field, cx| field.unmark_text(window, cx)));
    cx.simulate_keystrokes("pagedown pagedown pagedown");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 8,
            total: 8
        }
    );
    cx.simulate_keystrokes("pageup");
    cx.run_until_parked();
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 5,
            total: 8
        }
    );
    cx.update(|_, app| {
        origin.update(app, |pane, cx| {
            pane.feed_for_test(b"\r\nrelease-32\r\n", cx)
        })
    });
    click(cx, "terminal.search.refresh");
    assert_eq!(
        search_state_of(&origin, cx).note,
        SearchNote::Position {
            position: 1,
            total: 9
        }
    );
    assert_eq!(
        bounds_of(cx, "terminal.search.previous").origin,
        previous.origin
    );
    click(cx, "terminal.search.pane");
    assert!(!cx.update(|_, app| origin.read(app).window_search_active()));
    assert!(cx.debug_bounds("terminal.search.refresh").is_none());
    assert_eq!(search_state_of(&origin, cx).query, "release-32");
    assert_eq!(sent_bytes(&origin, cx), sent);
}

#[gpui::test]
async fn window_search_layout_and_repeated_matches_follow_the_selected_result(
    cx: &mut TestAppContext,
) {
    for (locale, theme) in [
        (Locale::Chinese, theme::ThemeChoice::Light),
        (Locale::English, theme::ThemeChoice::Dark),
    ] {
        {
            let dir = TempDir::new("window-search-layout");
            seed(
                &dir.store(),
                vec![stored_host(
                    "long search target label",
                    "192.0.2.10",
                    22,
                    "deploy",
                    None,
                )],
            );
            let mut workspace = Workspace::new();
            workspace.set_locale(locale);
            workspace.select(Destination::Hosts);
            let store = dir.store();
            let (view, vcx) =
                cx.add_window_view(move |_, cx| ShelluneView::with_store(cx, workspace, store));
            vcx.simulate_resize(design_window());
            vcx.run_until_parked();
            let id = live_remote(vcx, &view);
            let pane = vcx.update(|_, app| view.read(app).pane_of(id).unwrap().clone());
            vcx.update(|_, app| {
                pane.update(app, |pane, cx| {
                    pane.feed_for_test("\r\n探针探针\r\n".as_bytes(), cx)
                });
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme, cx);
                });
            });
            vcx.run_until_parked();
            find_in_terminal(vcx);
            click(vcx, "terminal.search.window");
            vcx.simulate_input("探针");
            vcx.run_until_parked();
            for size in [design_window(), wide_representative_window()] {
                vcx.simulate_resize(size);
                vcx.run_until_parked();
                for item in [
                    "terminal.search.window",
                    "terminal.search.close",
                    "terminal.window.row.0",
                    "terminal.window.row.1",
                ] {
                    assert_fits_inside(bounds_of(vcx, item), size, item);
                }
            }
            click(vcx, "terminal.search.window");
            click(vcx, "terminal.search.window");
            click(vcx, "terminal.window.row.1");
            assert_eq!(
                search_state_of(&pane, vcx).note,
                SearchNote::Position {
                    position: 2,
                    total: 2
                }
            );
            assert!(!vcx.update(|_, app| pane.read(app).window_search_active()));
        }
        close_test_windows(cx);
    }
}

/// Lets the clock pass in steps, as the blink's timer sees it pass.
fn let_blinks_pass(cx: &mut VisualTestContext, time: std::time::Duration) {
    let step = std::time::Duration::from_millis(100);
    let mut passed = std::time::Duration::ZERO;
    while passed < time {
        cx.executor().advance_clock(step);
        cx.run_until_parked();
        passed += step;
    }
}

/// Output through the path a live session's output takes.
fn feed_live(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, bytes: &[u8]) {
    cx.update(|_window, app| pane.update(app, |pane, cx| pane.feed_live_for_test(bytes, cx)));
    cx.run_until_parked();
}

/// Whether the cursor of `pane` goes dark and lights again within two seconds.
fn cursor_blinks(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>) -> bool {
    let mut seen = [false; 2];
    for _ in 0..20 {
        let_blinks_pass(cx, std::time::Duration::from_millis(100));
        let (_, dark) = cx.update(|_window, app| pane.read(app).cursor_blink_for_test());
        seen[usize::from(dark)] = true;
    }
    seen == [true, true]
}

/// Asserts the cursor of `pane` is lit, has no timer, and asks for no frame in a minute.
fn assert_cursor_rests(cx: &mut VisualTestContext, pane: &Entity<TerminalPane>, why: &str) {
    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = frames.clone();
    let _watch = cx.update(|_window, app| {
        app.observe(pane, move |_pane, _app| counted.set(counted.get() + 1))
    });
    for _ in 0..6 {
        assert_eq!(
            cx.update(|_window, app| pane.read(app).cursor_blink_for_test()),
            (false, false),
            "{why}: the cursor is lit and no timer runs"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(10));
        cx.run_until_parked();
    }
    assert_eq!(frames.get(), 0, "{why}: a resting cursor redraws nothing");
}

/// R6: a blinking cursor redraws the window twice a second for ever. It rests, lit,
/// once nothing happens or the window is behind another one, and any use wakes it.
#[gpui::test]
async fn the_cursor_rests_when_nothing_happens_and_blinks_again_on_use(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| ShelluneView::new(cx));
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    // Terminals without a process: a real shell may print at any time.
    let tabs = cx.update(|window, app| {
        window.activate_window();
        view.update(app, |view, cx| {
            [(); 2].map(|()| view.attach_local_session_for_test(b"$ ", Some(window), cx))
        })
    });
    cx.run_until_parked();
    redraw(cx);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(tabs[1]).cloned())
        .expect("the terminal on screen");
    let idle = std::time::Duration::from_secs(17);

    feed_live(cx, &pane, b"$ ");
    assert!(cursor_blinks(cx, &pane), "a terminal in use blinks");
    let_blinks_pass(cx, idle);
    assert_cursor_rests(cx, &pane, "idle");

    // Output, a key and a composition each wake it at once.
    feed_live(cx, &pane, b"more\r\n$ ");
    assert!(cursor_blinks(cx, &pane), "output wakes the cursor");
    let_blinks_pass(cx, idle);
    assert_cursor_rests(cx, &pane, "idle after output");
    press_key(cx, "a");
    assert!(cursor_blinks(cx, &pane), "a key wakes the cursor");

    // Steady use keeps it blinking past the idle time.
    for _ in 0..4 {
        let_blinks_pass(cx, std::time::Duration::from_secs(6));
        feed_live(cx, &pane, b".");
    }
    assert!(
        cursor_blinks(cx, &pane),
        "a terminal in use goes on blinking"
    );

    // Behind another window it stops without waiting, and comes back with the window.
    cx.deactivate_window();
    redraw(cx);
    let_blinks_pass(cx, std::time::Duration::from_secs(1));
    assert_cursor_rests(cx, &pane, "behind another window");
    feed_live(cx, &pane, b"while away\r\n");
    let_blinks_pass(cx, std::time::Duration::from_secs(1));
    assert_cursor_rests(cx, &pane, "output behind another window");
    cx.update(|window, _app| window.activate_window());
    cx.run_until_parked();
    redraw(cx);
    assert!(cursor_blinks(cx, &pane), "the window coming back wakes it");

    // Leaving the tab ends its blink; coming back to a rested one starts it.
    let_blinks_pass(cx, idle);
    assert_cursor_rests(cx, &pane, "idle before changing tabs");
    click(cx, "session.tab.0");
    redraw(cx);
    let other = cx
        .update(|_window, app| view.read(app).pane_of(tabs[0]).cloned())
        .expect("the first terminal");
    assert!(cursor_blinks(cx, &other), "the tab that came up blinks");
    assert_cursor_rests(cx, &pane, "in a tab that is not shown");
    click(cx, "session.tab.1");
    redraw(cx);
    assert!(cursor_blinks(cx, &pane), "coming back to the tab wakes it");
    let_blinks_pass(cx, std::time::Duration::from_secs(1));
    assert_cursor_rests(cx, &other, "the tab that was left");

    // The user's setting still decides whether it blinks at all.
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_terminal_cursor_blink(false, cx));
    });
    cx.run_until_parked();
    let_blinks_pass(cx, std::time::Duration::from_secs(1));
    feed_live(cx, &pane, b"x");
    assert_cursor_rests(cx, &pane, "blinking switched off");
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.set_terminal_cursor_blink(true, cx));
    });
    cx.run_until_parked();
    assert!(cursor_blinks(cx, &pane), "blinking switched on again");
}

#[gpui::test]
async fn the_focused_terminal_surfaces_lost_input_before_environment_notes(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.simulate_resize(design_window());
    let id = live_remote(cx, &view);
    let pane = cx.update(|_, app| view.read(app).pane_of(id).unwrap().clone());
    cx.update(|window, app| {
        pane.update(app, |p, cx| {
            p.set_environment_notes_for_test(
                vec![ShellEnvironmentNote::LoginEnvironmentUnreadable],
                cx,
            );
            p.reject_next_writes_for_test(1);
            window.focus(p.focus_handle());
        });
    });
    cx.run_until_parked();
    let bar = bounds_of(cx, "terminal.bar");
    let env = bounds_of(cx, "terminal.environment");
    assert!(env.size.width > gpui::Pixels::ZERO);
    assert!(env.left() >= bar.left() && env.right() <= bar.right());
    let initial = snippet_sent(cx, &view, id);
    cx.simulate_input("a");
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal.input_busy").is_some());
    assert!(cx.debug_bounds("terminal.environment").is_none());
    assert_eq!(snippet_sent(cx, &view, id), initial);
    cx.simulate_input("b");
    cx.run_until_parked();
    assert_eq!(
        snippet_sent(cx, &view, id),
        [initial.as_slice(), b"b"].concat()
    );
    assert!(cx.debug_bounds("terminal.input_busy").is_none());
    assert!(cx.debug_bounds("terminal.environment").is_some());
    assert_eq!(bar, bounds_of(cx, "terminal.bar"));
}
