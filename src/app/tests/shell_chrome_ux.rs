//! Shell chrome tests of the redesign: the title bar, the sidebar, the hosts page and the status bar (ADR-9).
//!
//! The task that owns this surface adds its tests here.

use super::*;

/// Whether two boxes share any area, beyond half a pixel of rounding.
fn boxes_overlap(a: gpui::Bounds<Pixels>, b: gpui::Bounds<Pixels>) -> bool {
    let slack = px(0.5);
    a.left() + slack < b.right()
        && b.left() + slack < a.right()
        && a.top() + slack < b.bottom()
        && b.top() + slack < a.bottom()
}

/// Every pair of `selectors` that was drawn is drawn apart.
fn assert_apart(cx: &mut VisualTestContext, selectors: &[&'static str], what: &str) {
    let drawn: Vec<(&str, gpui::Bounds<Pixels>)> = selectors
        .iter()
        .filter_map(|selector| cx.debug_bounds(selector).map(|bounds| (*selector, bounds)))
        .collect();
    for (index, (a, first)) in drawn.iter().enumerate() {
        for (b, second) in drawn.iter().skip(index + 1) {
            assert!(
                !boxes_overlap(*first, *second),
                "{what}: {a} {first:?} overlaps {b} {second:?}"
            );
        }
    }
}

/// Every one of `selectors` that was drawn sits inside the window.
fn assert_all_inside(
    cx: &mut VisualTestContext,
    selectors: &[&'static str],
    viewport: Size<Pixels>,
    what: &str,
) {
    for selector in selectors {
        if let Some(bounds) = cx.debug_bounds(selector) {
            assert_fits_inside(bounds, viewport, &format!("{what}: {selector}"));
        }
    }
}

/// A window at `window`'s size drawing `locale` at `zoom` from its first frame, with
/// one saved host, on the hosts page.
///
/// The test window keeps the bounds of every element it ever drew, so a check of what a
/// page draws starts from a window that drew nothing else at another size.
fn chrome_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
    zoom: Zoom,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("shell-chrome");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
    workspace.set_zoom(zoom);
    workspace.select(Destination::Hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, vcx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    vcx.simulate_resize(window);
    vcx.run_until_parked();
    redraw(vcx);
    // The directory is kept for the window's life.
    std::mem::forget(dir);
    (view, vcx)
}

/// The window sizes, languages and text sizes the shell chrome is checked at.
fn chrome_matrix() -> Vec<(Size<Pixels>, Locale, Zoom)> {
    let mut matrix = Vec::new();
    for window in [narrow_window(), size(px(1120.0), px(720.0))] {
        for locale in [Locale::English, Locale::Chinese] {
            for zoom in Zoom::ALL {
                matrix.push((window, locale, zoom));
            }
        }
    }
    matrix
}

/// The parts of the top row, left to right, that a page may draw.
const TOP_ROW: [&str; 7] = [
    "nav.hosts",
    "header.primary",
    "palette.open",
    "nav.settings",
    "view.focus",
    "topbar.vault",
    "window.controls",
];

/// The bar under the terminal states the terminal's grid size, columns by rows, as an
/// editor's status line states its cursor; it follows the grid when the window changes
/// (ADR-6, ADR-9).
#[gpui::test]
async fn the_status_bar_states_the_terminal_grid_size(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    redraw(cx);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("the terminal");
    let grid = bounds_of(cx, "session.grid");
    assert_inside_box(grid, bounds_of(cx, "terminal.bar"), "session.grid");
    assert_inside_box(grid, bounds_of(cx, "terminal.bar.left"), "session.grid");
    let label = cx.update(|_window, app| pane.read(app).grid_label());
    assert!(
        label.contains('\u{00D7}'),
        "the grid reads columns×rows: {label}"
    );
    assert!(
        cx.debug_bounds(grid_value(&label)).is_some(),
        "the bar draws the pane's grid {label}"
    );
    assert!(
        grid.size.height <= bounds_of(cx, "terminal.bar").size.height,
        "the size is one line: {grid:?}"
    );

    // A narrower window has fewer columns, and the bar says so.
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    redraw(cx);
    redraw(cx);
    let narrower = cx.update(|_window, app| pane.read(app).grid_label());
    assert_ne!(narrower, label, "the grid follows the window");
    assert!(
        cx.debug_bounds(grid_value(&narrower)).is_some(),
        "the bar draws the new grid {narrower}"
    );
}

/// The selector of the words of the grid size the bar draws.
fn grid_value(label: &str) -> &'static str {
    Box::leak(format!("session.grid.{label}").into_boxed_str())
}

/// The top row, the activity rail, the hosts page's toolbar and sidebar and the bar
/// under a terminal stay inside the window and apart from each other at 720×480 and
/// 1120×720, in English and Chinese and at every text size (ADR-9).
#[gpui::test]
async fn the_shell_chrome_fits_every_window_language_and_text_size(cx: &mut TestAppContext) {
    for (window, locale, zoom) in chrome_matrix() {
        let what = format!("{window:?} {locale:?} {zoom:?}");
        {
            let (view, vcx) = chrome_window(cx, window, locale, zoom);
            assert_hosts_page_fits(&view, vcx, &what);
        }
        {
            // The session is opened at the default size, where the hosts page's
            // connect button is known to be drawn, and the window then takes its size.
            let (view, vcx) = chrome_window(cx, design_window(), locale, zoom);
            let id = live_remote(vcx, &view);
            show_remote_terminal(vcx, &view, id);
            vcx.simulate_resize(window);
            vcx.run_until_parked();
            redraw(vcx);
            redraw(vcx);
            assert_terminal_chrome_fits(&view, vcx, &what);
        }
        close_test_windows(cx);
    }
}

/// The top row, the activity rail and the hosts page's sidebar, heading and toolbar.
fn assert_hosts_page_fits(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, what: &str) {
    assert!(
        cx.update(|_window, app| view.read(app).workspace().destination()) == Destination::Hosts,
        "{what}: the window opens on the hosts page"
    );
    let viewport = cx.update(|window, _app| window.viewport_size());
    assert_all_inside(cx, &TOP_ROW, viewport, what);
    assert_apart(cx, &TOP_ROW, &format!("{what}: top row"));
    let topbar = bounds_of(cx, "topbar");
    assert_fits_inside(topbar, viewport, &format!("{what}: topbar"));
    let rail = bounds_of(cx, "nav.rail");
    assert_fits_inside(rail, viewport, &format!("{what}: nav.rail"));
    let rail_items = [
        "nav.hosts",
        "nav.ai",
        "nav.notes",
        "topbar.batch",
        "topbar.vault",
        "nav.settings",
    ];
    for item in rail_items {
        if let Some(bounds) = cx.debug_bounds(item) {
            assert_inside_horizontally(bounds, rail, &format!("{what}: {item}"));
            assert!(
                bounds.bottom() <= viewport.height + px(0.5),
                "{what}: {item} is below the window: {bounds:?}"
            );
        }
    }
    assert_apart(cx, &rail_items, &format!("{what}: rail"));
    let toolbar_items = [
        "home.sidebar.toggle",
        "hosts.search",
        "hosts.layout",
        "hosts.filter",
        "hosts.more",
        "hosts.new",
    ];
    let card = bounds_of(cx, "home.card");
    for item in toolbar_items {
        assert_inside_horizontally(bounds_of(cx, item), card, &format!("{what}: {item}"));
    }
    assert_apart(cx, &toolbar_items, &format!("{what}: toolbar"));
    let folded = cx.update(|_window, app| view.read(app).home_sidebar_folded());
    let sidebar = bounds_of(
        cx,
        if folded {
            "home.sidebar.folded"
        } else {
            "home.sidebar"
        },
    );
    assert!(
        !boxes_overlap(sidebar, card) && !boxes_overlap(sidebar, rail),
        "{what}: the sidebar sits between the rail and the card: {rail:?} {sidebar:?} {card:?}"
    );
    for place in ["hosts.view.vault", "home.local"] {
        if let Some(bounds) = cx.debug_bounds(place) {
            assert_inside_horizontally(bounds, sidebar, &format!("{what}: {place}"));
        }
    }
    let title = bounds_of(cx, "header.title");
    assert_inside_horizontally(title, card, &format!("{what}: header.title"));
    assert_apart(
        cx,
        &["header.title", "header.count", "header.live"],
        &format!("{what}: heading"),
    );
}

/// The top row over a terminal and the bar under it.
fn assert_terminal_chrome_fits(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    what: &str,
) {
    let viewport = cx.update(|window, _app| window.viewport_size());
    // The terminal's top row: the way back, the tabs, the palette and the page tools.
    let top = [
        "header.primary",
        "palette.open",
        "view.focus",
        "window.controls",
    ];
    assert_all_inside(cx, &top, viewport, what);
    assert_apart(cx, &top, &format!("{what}: terminal top row"));
    let bar = bounds_of(cx, "terminal.bar");
    assert_fits_inside(bar, viewport, &format!("{what}: terminal.bar"));
    let bar_parts = [
        "terminal.bar.left",
        "terminal.bar.middle",
        "terminal.bar.tools",
    ];
    // A part with nothing in it (the tools, while the session's half holds them) is
    // an empty box and takes no room.
    for part in bar_parts {
        if let Some(bounds) = cx.debug_bounds(part).filter(|b| b.size.width > px(0.0)) {
            assert_inside_box(bounds, bar, &format!("{what}: {part}"));
        }
    }
    assert_apart(cx, &bar_parts, &format!("{what}: bar"));
    let left = bounds_of(cx, "terminal.bar.left");
    let grid = bounds_of(cx, "session.grid");
    // The size is the last word of the left half: it is whole, and the target gives
    // way before it.
    assert_inside_box(grid, left, &format!("{what}: session.grid"));
    assert!(
        grid.size.height < metrics_row(view, cx) * 2.0,
        "{what}: the size is one line: {grid:?}"
    );
    let more = bounds_of(cx, "session.more");
    assert_inside_box(more, bar, &format!("{what}: session.more"));
    assert!(
        !boxes_overlap(grid, more),
        "{what}: the size and the menu are apart: {grid:?} {more:?}"
    );
}

/// The height of one compact control row at the current text size.
fn metrics_row(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Pixels {
    cx.update(|_window, app| view.read(app).metrics_for_test().compact_control_height())
}

/// The head's "more" menu and its submenus are drawn over the toasts: a toast up in the
/// corner neither hides a row of the menu nor takes its press (ADR-6).
#[gpui::test]
async fn the_session_menu_is_drawn_over_the_toasts(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            for index in 0..2 {
                view.toast_with_action(
                    Tone::Positive,
                    format!("Saved {index}"),
                    Some(
                        "A detail long enough to give the toast a second line of words".to_owned(),
                    ),
                    None,
                    cx,
                );
            }
        });
    });
    cx.run_until_parked();
    click(cx, "session.more");
    let toasts = bounds_of(cx, "toasts");
    let rows = [
        "session.more.tab",
        "session.more.tools",
        "session.more.close",
        "session.more.close_more",
    ];
    assert!(
        rows.iter().any(|row| cx
            .debug_bounds(row)
            .is_some_and(|bounds| boxes_overlap(bounds, toasts))),
        "the fixture puts the toasts where the menu is: {toasts:?}"
    );
    // Each press reaches its row, not the toast over the same place.
    for row in rows {
        if !cx
            .debug_bounds(row)
            .is_some_and(|bounds| boxes_overlap(bounds, toasts))
        {
            continue;
        }
        let wanted = match row {
            "session.more.tab" => "tab",
            "session.more.tools" => "tools",
            "session.more.close_more" => "close_more",
            _ => continue,
        };
        click(cx, row);
        let open = cx.update(|_window, app| view.read(app).session_more_keys_for_test().1);
        let expected =
            cx.update(|_window, app| view.read(app).session_more_row_of_for_test(app, wanted));
        assert_eq!(open, expected, "the press on {row} opened its submenu");
    }
    click(cx, "session.more.tools");
    click(cx, "session.more.transfers");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).tool_for_test()),
        Some(crate::app::view::Tool::Transfers),
        "the press on a submenu row over the toasts ran it"
    );
    assert!(
        cx.update(|_window, app| view.read(app).toasts_for_test().len()) > 0,
        "the toasts were up all along"
    );
}

/// Escape on the head's "more" menu while the Telnet clear-text question waits closes
/// its open submenu alone, then the menu, and only then the question (ADR-6, R6).
#[gpui::test]
async fn escape_closes_the_session_submenu_before_the_telnet_question(cx: &mut TestAppContext) {
    let dir = TempDir::new("chrome-telnet-escape");
    let mut book = HostBook::new();
    book.apply(&HostEdit::create(stored_host(
        "web", "10.0.0.5", 22, "deploy", None,
    )))
    .expect("the host is inserted");
    let telnet = shellune_core::TelnetConfig::new("zz-switch", "192.0.2.7").expect("telnet");
    let telnet_id = telnet.id();
    book.insert_connection(shellune_core::ConnectionRecord::Telnet(telnet))
        .expect("the connection is inserted");
    dir.store().save(&book).expect("the book saves");
    let workspace = Workspace::new();
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);

    click(cx, "session.more");
    click(cx, "session.more.tools");
    assert!(cx.debug_bounds("session.more.tools.menu").is_some());
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.connect_saved_connection(telnet_id, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        Some(telnet_id),
        "the clear-text question is up"
    );
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "and the menu is still open over it"
    );
    let open = cx.update(|_window, app| view.read(app).session_more_keys_for_test().1);
    assert!(open.is_some(), "with its Tools submenu");

    press_key(cx, "escape");
    assert_eq!(
        cx.update(|_window, app| view.read(app).session_more_keys_for_test().1),
        None,
        "the first Escape closes the submenu"
    );
    assert!(
        cx.update(|_window, app| view.read(app).session_more_open()),
        "and leaves the menu"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        Some(telnet_id)
    );

    press_key(cx, "escape");
    assert!(
        !cx.update(|_window, app| view.read(app).session_more_open()),
        "the second closes the menu"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        Some(telnet_id),
        "and leaves the question"
    );

    press_key(cx, "escape");
    assert_eq!(
        cx.update(|_window, app| view.read(app).telnet_question_for_test()),
        None,
        "the third cancels the question"
    );
}
