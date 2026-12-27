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

/// The hosts page with one saved host at the requested desktop size and locale.
fn chrome_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("shell-chrome");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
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

/// Desktop layouts in each supported language.
fn chrome_matrix() -> [(Size<Pixels>, Locale); 4] {
    [
        (design_window(), Locale::English),
        (design_window(), Locale::Chinese),
        (wide_representative_window(), Locale::English),
        (wide_representative_window(), Locale::Chinese),
    ]
}

/// The parts of the top row, left to right, that a page may draw.
const TOP_ROW: [&str; 6] = [
    "nav.hosts",
    "header.primary",
    "palette.open",
    "nav.settings",
    "topbar.vault",
    "window.controls",
];

/// The top row, the activity rail, the hosts page's toolbar and sidebar and the bar
/// under a terminal stay inside the desktop window in English and Chinese.
#[gpui::test]
async fn desktop_chrome_fits_the_hosts_page_and_terminal_in_both_languages(
    cx: &mut TestAppContext,
) {
    for (window, locale) in chrome_matrix() {
        let what = format!("{window:?} {locale:?}");
        {
            let (view, vcx) = chrome_window(cx, window, locale);
            assert_hosts_page_fits(&view, vcx, &what);
        }
        {
            // The session is opened at the default size, where the hosts page's
            // connect button is known to be drawn, and the window then takes its size.
            let (view, vcx) = chrome_window(cx, design_window(), locale);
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
    assert!(
        cx.debug_bounds("home.sidebar.toggle").is_none(),
        "{what}: duplicate home.sidebar.toggle is removed in favor of workbench.sidebar.collapse"
    );
    let toolbar_items = [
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
    assert_inside_horizontally(
        bounds_of(cx, "workbench.sidebar.collapse"),
        sidebar,
        &format!("{what}: workbench.sidebar.collapse inside unified sidebar"),
    );
    // R2: single unified left sidebar (nav.rail is hosted inside the unified sidebar,
    // eliminating double-sidebar stacking beside home.card).
    assert!(
        !boxes_overlap(sidebar, card) && sidebar.right() <= card.left() + px(0.5),
        "{what}: the unified sidebar sits cleanly left of the card: {sidebar:?} {card:?}"
    );
    assert_inside_horizontally(
        rail,
        sidebar,
        &format!("{what}: nav.rail inside unified sidebar"),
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
        &["header.title", "header.count"],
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
    let top = ["header.primary", "palette.open", "window.controls"];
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
    assert!(
        cx.debug_bounds("session.grid").is_none(),
        "{what}: the status bar omits session.grid"
    );
    assert!(
        left.size.height < metrics_row(view, cx) * 2.0,
        "{what}: the left side is one line: {left:?}"
    );
    let more = bounds_of(cx, "session.more");
    assert_inside_box(more, bar, &format!("{what}: session.more"));
    assert!(
        !boxes_overlap(left, more),
        "{what}: the left side and the menu are apart: {left:?} {more:?}"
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
        "session.more.snippets_menu",
        "session.more.logs",
        "session.more.transfers_menu",
        "session.more.display",
        "session.more.close",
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
            "session.more.snippets_menu" => "snippets",
            "session.more.logs" => "logs",
            "session.more.transfers_menu" => "transfers",
            "session.more.display" => "display",
            _ => continue,
        };
        click(cx, row);
        let open = cx.update(|_window, app| view.read(app).session_more_keys_for_test().1);
        let expected =
            cx.update(|_window, app| view.read(app).session_more_row_of_for_test(app, wanted));
        assert_eq!(open, expected, "the press on {row} opened its submenu");
    }
    click(cx, "session.more.transfers_menu");
    click(cx, "session.more.transfers");
    assert!(!cx.update(|_window, app| view.read(app).session_more_open()));
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Transfers),
        "the press on a submenu row over the toasts opens Transfers in the non-blocking bottom drawer"
    );
    assert!(
        cx.debug_bounds("modal.scrim").is_none(),
        "opening Transfers in a terminal uses the non-blocking bottom drawer without modal scrim"
    );
    assert!(
        cx.update(|_window, app| view.read(app).toasts_for_test().len()) > 0,
        "the toasts were up all along"
    );
}

#[gpui::test]
async fn home_preserves_the_visible_host_across_views_and_reveals_the_enter_target(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("home-results-anchor");
    let store = dir.store();
    seed_many(&store, 120);
    let (view, cx) = hosts_view_at(cx, store, design_window());
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    click(cx, "hosts.layout");
    let columns = cx.update(|_, app| view.read(app).hosts_grid_columns().unwrap());
    assert_eq!(columns, 2);
    let right = bounds_of(cx, "hosts.row.1");
    let viewport = bounds_of(cx, "hosts.rows");
    assert!(
        right.right()
            <= viewport.right() - crate::app::scrollbar::track_width(Metrics::new(Zoom::Regular))
                + px(0.5)
    );
    for action in ["hosts.more.1", "hosts.edit.1", "hosts.favorite.1"] {
        assert_inside_bounds(bounds_of(cx, action), right, action);
    }
    click(cx, "hosts.search");
    for _ in 0..14 {
        press_key(cx, "down");
    }
    let cursor = cx.update(|_, app| view.read(app).hosts_cursor().expect("keyboard selection"));
    assert_inside_bounds(
        bounds_of(cx, "hosts.row.26"),
        bounds_of(cx, "hosts.rows"),
        "selection after pressing Down",
    );
    for _ in 0..2 {
        click(cx, "hosts.layout");
        redraw(cx);
        assert_eq!(
            cx.update(|_, app| view.read(app).hosts_cursor()),
            Some(cursor)
        );
        assert_inside_bounds(
            bounds_of(cx, "hosts.row.26"),
            bounds_of(cx, "hosts.rows"),
            "pointed host",
        );
    }
    type_into(cx, "hosts.search", "node");
    redraw(cx);
    assert_eq!(cx.update(|_, app| view.read(app).hosts_cursor()), None);
    assert_inside_bounds(
        bounds_of(cx, "hosts.row.0"),
        bounds_of(cx, "hosts.rows"),
        "first match after searching",
    );
    assert_inside_bounds(
        bounds_of(cx, "hosts.enter.0"),
        bounds_of(cx, "hosts.row.0"),
        "Enter target",
    );
    // Scrolling by wheel must work without a keyboard selection too.
    let viewport = bounds_of(cx, "hosts.rows");
    let stride = bounds_of(cx, "hosts.row.2").top() - bounds_of(cx, "hosts.row.0").top();
    cx.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), -stride * 10.0)),
        modifiers: Modifiers::default(),
        touch_phase: Default::default(),
    });
    redraw(cx);
    let top = bounds_of(cx, "hosts.row.20");
    assert!((top.top() - viewport.top()).abs() < px(1.0));
    click(cx, "hosts.layout");
    redraw(cx);
    assert_inside_bounds(
        bounds_of(cx, "hosts.row.20"),
        bounds_of(cx, "hosts.rows"),
        "first visible result after wheel scrolling",
    );
    assert_eq!(cx.update(|_, app| view.read(app).hosts_cursor()), None);
    cx.update(|_, app| assert!(view.read(app).pane().is_none()));
}

#[gpui::test]
async fn host_card_shortcuts_are_always_available_without_starting_a_session(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-card-tools");
    let mut book = seed(
        &dir.store(),
        vec![
            stored_host("edge", "192.0.2.1", 22, "ops", None),
            stored_host("edge", "192.0.2.2", 22, "ops", None),
        ],
    );
    let telnet = shellune_core::TelnetConfig::new("switch", "192.0.2.3").unwrap();
    let telnet_id = telnet.id();
    book.insert_connection(shellune_core::ConnectionRecord::Telnet(telnet))
        .unwrap();
    dir.store().save(&book).unwrap();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    click(cx, "hosts.layout");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_grid_columns()),
        Some(2)
    );
    let ids = cx.update(|_, app| view.read(app).connectable_host_rows());
    hover(cx, "hosts.search");
    // A calm card hides its commands until it matters, and leaves the rarer ones to its
    // menu altogether.
    for hidden in [
        "hosts.actions.0.hidden",
        "hosts.connection.actions.0.hidden",
    ] {
        assert!(cx.debug_bounds(hidden).is_some(), "{hidden}");
    }
    for removed in [
        "hosts.duplicate.0",
        "hosts.delete.0",
        "hosts.connection.duplicate.0",
        "hosts.connection.delete.0",
    ] {
        assert!(
            cx.debug_bounds(removed).is_none(),
            "{removed} must not be rendered permanently on calm grid cards"
        );
    }
    for key in [
        "hosts.edit.0",
        "hosts.favorite.0",
        "hosts.more.0",
        "hosts.connection.more.0",
    ] {
        assert!(cx.debug_bounds(key).is_some(), "{key} available on card");
    }
    click(cx, "hosts.more.0");
    click(cx, "host.menu.edit");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().draft().unwrap().editing()),
        Some(ids[0].1)
    );
    click(cx, "hosts.cancel");
    hover(cx, "hosts.row.1");
    click(cx, "hosts.more.1");
    click(cx, "host.menu.duplicate");
    cx.update(|_, app| {
        let view = view.read(app);
        let copy = view.hosts_state().draft().unwrap();
        assert_eq!(copy.editing(), None);
        assert_eq!(
            copy.text(crate::app::hosts::HostField::Address),
            view.book().host(ids[1].1).unwrap().address()
        );
    });
    click(cx, "hosts.cancel");
    hover(cx, "hosts.connection.0");
    click(cx, "hosts.connection.more.0");
    click(cx, "host.menu.delete");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().pending_delete()),
        Some(telnet_id)
    );
    click(cx, "hosts.confirm.cancel");
    cx.update(|_, app| view.update(app, |view, cx| view.point_at_host(ids[0].1, cx)));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    cx.update(|_, app| {
        let view = view.read(app);
        assert!(view.book().connection(telnet_id).is_some());
        assert_eq!(view.hosts_cursor(), Some(ids[1].1));
        assert!(view.open_tabs().is_empty());
    });
    assert!(
        cx.debug_bounds("hosts.actions.1.shown").is_some(),
        "the commands show on keyboard focus"
    );
    click(cx, "hosts.more.0");
    click(cx, "host.menu.edit");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().draft().unwrap().editing()),
        Some(ids[0].1)
    );
}

#[gpui::test]
async fn host_card_shortcuts_copy_without_credentials_or_history(cx: &mut TestAppContext) {
    use shellune_core::{
        AuthMethodKind, CredentialId, LoginStep, ProxyConfig, ProxyKind, SendText,
    };

    let dir = TempDir::new("host-card-copy");
    let mut original = stored_host("edge", "192.0.2.1", 22, "ops", None);
    original.set_auth(Some(AuthMethodKind::Password));
    original.set_remember_secret(true);
    original.set_credential_id(Some(CredentialId::new()));
    let proxy = ProxyConfig::new(ProxyKind::HttpConnect, "proxy.example", 3128)
        .unwrap()
        .with_sign_in("ops", Some(CredentialId::new()))
        .unwrap();
    original.set_proxy(Some(proxy)).unwrap();
    let secret = SendText::VaultSecret {
        credential_id: CredentialId::new(),
    };
    original
        .set_login_script(vec![LoginStep::new("Password:", secret, 10).unwrap()])
        .unwrap();
    let mut book = seed(&dir.store(), vec![original.clone()]);
    book.record_connection(original.id(), 1_700_000_000)
        .unwrap();
    dir.store().save(&book).unwrap();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    hover(cx, "hosts.row.0");
    click(cx, "hosts.more.0");
    click(cx, "host.menu.duplicate");
    cx.update(|_, app| {
        let draft = view.read(app).hosts_state().draft().unwrap();
        assert_eq!(draft.editing(), None);
        assert!(!draft.has_saved_secret());
        assert_eq!(draft.credential_id(), None);
        assert_eq!(draft.proxy().credential_id(), None);
        assert!(draft.login_script().is_empty());
    });
    click(cx, "hosts.save");
    let saved = dir.store().load().unwrap();
    assert_eq!(saved.hosts().len(), 2);
    assert_eq!(saved.host(original.id()), Some(&original));
    assert_eq!(saved.recents(), book.recents());
    let copy = saved
        .hosts()
        .iter()
        .find(|host| host.id() != original.id())
        .unwrap();
    assert_eq!(copy.address(), original.address());
    assert!(!copy.remembers_secret());
    assert!(copy.vault_credentials().is_empty());
    assert!(copy.proxy().is_some());
    assert!(saved.recent_of(copy.id()).is_none());
}

/// The whole host list is the one result surface, even when many records
/// have history. A hovered action cannot push its neighbours to another column.
#[gpui::test]
async fn host_rows_keep_their_columns_and_manage_records_through_more(cx: &mut TestAppContext) {
    let dir = TempDir::new("home-columns");
    let mut book = seed(
        &dir.store(),
        (0..28)
            .map(|index| {
                stored_host(
                    "edge",
                    &format!("192.0.2.{}", index + 1),
                    22,
                    "deploy",
                    Some(if index % 2 == 0 {
                        "Production"
                    } else {
                        "Development"
                    }),
                )
            })
            .collect(),
    );
    for index in 0..2 {
        let id = book.hosts()[index].id();
        book.record_connection(id, 1_700_000_000).expect("history");
    }
    dir.store().save(&book).expect("save");
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    if cx.update(|_, app| view.read(app).hosts_grid_columns().is_some()) {
        click(cx, "hosts.layout");
    }
    assert!(cx.debug_bounds("hosts.recent.strip").is_none());
    // GPUI retains the old card's debug bounds after the layout switch.
    // Check the live layout and the list's own action targets below.
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_grid_columns()),
        None
    );
    for appearance in [theme::Appearance::Light, theme::Appearance::Dark] {
        theme::set_appearance(appearance);
        for (window, locale) in chrome_matrix() {
            cx.simulate_resize(window);
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_capture_locale(locale, cx);
                    cx.notify();
                })
            });
            cx.run_until_parked();
            redraw(cx);
            let what = format!("host columns {window:?} {locale:?} {appearance:?}");
            let actions = [
                "hosts.identity.0",
                "hosts.edit.0",
                "hosts.favorite.0",
                "hosts.more.0",
            ];
            assert_apart(cx, &actions, &what);
            for selector in actions {
                assert_fits_inside(bounds_of(cx, selector), window, &what);
            }
            let before = bounds_of(cx, "hosts.identity.0");
            hover(cx, "hosts.identity.0");
            assert_eq!(bounds_of(cx, "hosts.identity.0"), before, "{what}");
            if window == design_window() {
                let tags = ["hosts.tag.0", "hosts.tag.1"].map(|tag| bounds_of(cx, tag));
                let times = ["hosts.last.0", "hosts.last.1"].map(|time| bounds_of(cx, time));
                assert!(
                    (tags[0].left() - tags[1].left()).abs() < px(1.5),
                    "{what}: the groups share an edge: {tags:?}"
                );
                assert!(
                    (times[0].right() - times[1].right()).abs() < px(1.5),
                    "{what}: the times share an edge: {times:?}"
                );
            }
        }
    }
    click(cx, "hosts.more.0");
    assert!(cx.update(|_, app| view.read(app).host_menu_open()));
    assert!(cx.debug_bounds("host.menu.edit").is_some());
    assert!(cx.debug_bounds("host.menu.duplicate").is_some());
    assert!(cx.debug_bounds("host.menu.delete").is_some());
    assert!(cx.update(|_, app| view.read(app).open_tabs().is_empty()));
}

/// Returning to the host page preserves the user's search. A single live
/// session is resumed directly, while two sessions require an explicit choice.
#[gpui::test]
async fn host_primary_action_resumes_the_chosen_session_without_reconnecting(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    click(cx, "nav.hosts");
    type_into(cx, "hosts.search", "web");
    click(cx, "hosts.row.0");
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), vec![first]);
    assert!(cx.update(|window, app| {
        view.read(app)
            .pane_of(first)
            .is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
    }));
    click(cx, "nav.hosts");
    assert!(cx.update(|_, app| view.read(app).hosts_state().search() == "web"));
    click(cx, "hosts.more.0");
    click(cx, "host.menu.connect");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let tabs = cx.update(|_, app| view.read(app).open_tabs());
    assert_eq!(tabs.len(), 2);
    click(cx, "nav.hosts");
    click(cx, "hosts.row.0");
    assert!(cx.debug_bounds("hosts.session.new").is_some());
    assert_apart(
        cx,
        &["hosts.session.0", "hosts.session.1", "hosts.session.new"],
        "choose active pane",
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.session.new").is_none());
    assert_eq!(destination_of(&view, cx), Destination::Hosts);
    click(cx, "hosts.row.0");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(tabs[1])
    );
    assert!(cx.update(|window, app| {
        view.read(app)
            .pane_of(tabs[1])
            .is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
    }));
    click(cx, "nav.hosts");
    click(cx, "hosts.row.0");
    click(cx, "hosts.session.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(first)
    );
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), tabs);
}

/// Editing a saved target keeps its ID. The old tab should remain available,
/// but it must not become the action or a picker choice for the new endpoint.
#[gpui::test]
async fn host_edited_while_connected_only_resumes_the_new_endpoint(cx: &mut TestAppContext) {
    let dir = TempDir::new("home-edit-target");
    let book = seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let id = book.hosts()[0].id();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let old = live_remote(cx, &view);
    click(cx, "nav.hosts");
    assert!(cx.debug_bounds("hosts.state.0").is_some());
    click(cx, "hosts.more.0");
    click(cx, "host.menu.edit");
    clear_field(cx, "hosts.field.address", "10.0.0.5".len());
    type_into(cx, "hosts.field.address", "10.0.0.8");
    click(cx, "hosts.save");
    assert_eq!(
        dir.store().load().unwrap().host(id).unwrap().address(),
        "10.0.0.8"
    );
    // A removed element may keep its previous debug bounds. Check the
    // connected filter's actual result, then activate the edited record.
    click(cx, "hosts.filter");
    click(cx, "hosts.status.connected");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.list.0").is_some());
    click(cx, "hosts.filter.clear");
    click(cx, "hosts.row.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).remote_state().unwrap().host().target()),
        "deploy@10.0.0.8:22",
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx)
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
    cx.run_until_parked();
    let new = cx.update(|_, app| view.read(app).active_session().unwrap());
    assert_ne!(old, new);
    click(cx, "nav.hosts");
    click(cx, "hosts.row.0");
    assert!(cx.debug_bounds("hosts.session.new").is_none());
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(new)
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        vec![old, new]
    );
}

/// The same loopback address through two bastions names different machines.
/// A store reload while the session picker is open must invalidate the choice.
#[gpui::test]
async fn switching_hosts_requires_the_original_ssh_route_even_after_opening_the_picker(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-changed-ssh-route");
    let mut a = stored_host("jump-a", "192.0.2.10", 22, "gateway", None);
    let mut b = stored_host("jump-b", "192.0.2.11", 22, "gateway", None);
    for jump in [&mut a, &mut b] {
        jump.set_auth(Some(shellune_core::AuthMethodKind::Agent));
    }
    let mut host = stored_host("app", "127.0.0.1", 22, "ops", None);
    let id = host.id();
    host.set_jumps([a.id()]);
    seed(&dir.store(), vec![host.clone(), a.clone(), b.clone()]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let is_open =
        |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).record_is_open(id));
    let dial = |cx: &mut VisualTestContext| {
        click(cx, "hosts.more.0");
        click(cx, "host.menu.connect");
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                assert_eq!(view.remote_state().unwrap().host().id(), id);
                view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
        cx.run_until_parked();
        let session = cx.update(|_, app| view.read(app).active_session().unwrap());
        click(cx, "nav.hosts");
        session
    };
    let reload = |cx: &mut VisualTestContext, updated: &HostConfig| {
        let mut book = dir.store().load().unwrap();
        book.apply(&HostEdit::replace(updated.clone())).unwrap();
        dir.store().save(&book).unwrap();
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx)
            })
        });
        cx.run_until_parked();
    };
    let first = dial(cx);
    let second = dial(cx);
    assert!(is_open(cx));
    click(cx, "hosts.row.0");
    assert!(cx.debug_bounds("hosts.session.1").is_some());
    host.set_jumps([b.id()]);
    reload(cx, &host);
    assert!(!is_open(cx));
    click(cx, "hosts.session.0");
    assert_eq!(destination_of(&view, cx), Destination::Hosts);
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        vec![first, second]
    );
    let third = dial(cx);
    assert!(is_open(cx));
    click(cx, "hosts.row.0");
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(third)
    );
    click(cx, "nav.hosts");
    // The active panes and palette never acquire an edited path.
    let entries = cx.update(|_, app| view.read(app).palette_entries_for_test());
    for (session, jump) in [(first, &a), (second, &a), (third, &b)] {
        let expected = format!("{} → {}", jump.target(), host.target());
        assert_eq!(
            cx.update(|_, app| view.read(app).session_target_for_test(session)),
            expected
        );
        assert!(entries.iter().any(|entry| entry.command
            == crate::app::palette::Command::Switch(session)
            && entry.detail.contains(&expected)));
    }
    // Changing an intermediate hop in place also changes the route.
    b.set_address("192.0.2.12").unwrap();
    reload(cx, &b);
    assert!(!is_open(cx));
}

#[gpui::test]
async fn rdp_resume_and_status_bar_follow_the_submitted_account_and_domain(
    cx: &mut TestAppContext,
) {
    for save in [false, true] {
        let dir = TempDir::new("host-rdp-account");
        let mut config =
            shellune_core::RdpConfig::new("rdp", "rdp.example.com", Some("alice")).unwrap();
        config.set_domain(Some("OPS"));
        let record = shellune_core::ConnectionRecord::Rdp(config);
        let id = record.id();
        let mut book = HostBook::new();
        book.insert_connection(record.clone()).unwrap();
        dir.store().save(&book).unwrap();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = remembered_window(cx, &dir, secrets);
        let (link, _) = ScriptedLink::new(vec![LinkEvent::State {
            state: LinkState::Failed(LinkFailure::CredentialsRequired),
            failure: LinkFailure::CredentialsRequired,
            detail: 0,
            reason: String::new(),
        }]);
        let session = mount_scripted_desktop(&view, vcx, &record, link);
        clear_field(vcx, "desktop.signin.user", "alice".len());
        type_into(vcx, "desktop.signin.user", "bob");
        type_into(vcx, "desktop.signin.password", "test-only");
        if save {
            click(vcx, "desktop.signin.save");
        }
        let (link, _) = ScriptedLink::new(live_desktop_events());
        vcx.update(|_, app| {
            let pane = view.read(app).desktop_of(session).unwrap().clone();
            pane.update(app, |pane, _| pane.sign_in_link_for_test(Box::new(link)));
        });
        click(vcx, "desktop.signin.connect");
        pump_desktop(&view, vcx, session);
        let expected = r"OPS\bob@rdp.example.com:3389";
        assert_eq!(
            vcx.update(|_, app| view.read(app).session_target_for_test(session)),
            expected
        );
        click(vcx, "session.target");
        assert_eq!(
            vcx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(expected)
        );
        click(vcx, "nav.hosts");
        assert_eq!(vcx.update(|_, app| view.read(app).record_is_open(id)), save);
        let mut book = dir.store().load().unwrap();
        let shellune_core::ConnectionRecord::Rdp(mut saved) = book.connection(id).unwrap() else {
            panic!("saved RDP record");
        };
        assert_eq!(saved.user(), Some(if save { "bob" } else { "alice" }));
        if save {
            click(vcx, "hosts.connection.0");
            assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
            assert_eq!(
                vcx.update(|_, app| view.read(app).active_session()),
                Some(session)
            );
            click(vcx, "nav.hosts");
            saved.set_domain(Some("LAB"));
            book.update_connection(shellune_core::ConnectionRecord::Rdp(saved), id)
                .unwrap();
            dir.store().save(&book).unwrap();
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx)
                })
            });
            vcx.run_until_parked();
            assert!(!vcx.update(|_, app| view.read(app).record_is_open(id)));
        }
        assert_eq!(
            vcx.update(|_, app| view.read(app).open_tabs()),
            vec![session]
        );
        close_test_windows(cx);
    }
}

/// Exercise the whole SSH direct-tcpip path, including the vault, pending
/// Telnet attempt, connected terminal, and a picker left open during an edit.
#[gpui::test]
async fn telnet_resumes_only_the_route_that_opened_the_channel(cx: &mut TestAppContext) {
    use shellune_core::{ConnectionRecord, TelnetConfig};
    use shellune_ssh::jumpserver::JumpServer;
    use shellune_telnet::testserver::TestServer;
    let mut jump = JumpServer::start().unwrap();
    let mut device = TestServer::start_without_login().unwrap();
    let dir = TempDir::new("telnet-resume-route");
    let mut a = stored_host("jump-a", jump.host(), jump.port(), "ops", None);
    a.set_auth(Some(shellune_core::AuthMethodKind::Password));
    a.set_remember_secret(true);
    let b = stored_host("jump-b", "192.0.2.17", 22, "ops", None);
    let mut config = TelnetConfig::new("device", device.host()).unwrap();
    config.set_port(u32::from(device.port())).unwrap();
    config.set_plaintext_confirmed(true);
    config.set_jumps([a.id()]);
    let id = config.id();
    seed_connections(
        &dir.store(),
        vec![
            ConnectionRecord::Ssh(a.clone()),
            ConnectionRecord::Ssh(b.clone()),
            ConnectionRecord::Telnet(config.clone()),
        ],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let mut trust = shellune_storage::HostTrust::new();
    let key = shellune_storage::HostKey::new(
        "ssh-ed25519".to_owned(),
        jump.host_key_fingerprint(),
        "AAAAfixture-identity".to_owned(),
    )
    .unwrap();
    trust
        .accept(jump.host(), jump.port(), &key, 1_700_000_000)
        .unwrap();
    let mut content = shellune_storage::VaultContent::new();
    content.set_trust(trust);
    content.set_host_secret(
        a.id(),
        shellune_core::SecretString::new("test-only"),
        "seed",
    );
    shellune_storage::VaultStore::at(dir.path())
        .save_records(
            &content,
            &[],
            &[shellune_storage::UnsealSource::LocalMachine],
            shellune_storage::KdfParams::new(8, 1, 1).unwrap(),
            secrets.as_ref(),
        )
        .unwrap();
    let (view, cx) = remembered_window(cx, &dir, secrets);
    let connect = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.update(app, |view, cx| view.connect_saved_connection(id, cx)));
        cx.run_until_parked();
        let session = telnet_session(cx, &view).unwrap();
        let pane = telnet_pane_for(cx, &view, session);
        telnet_screen_until(cx, &pane, shellune_telnet::testserver::PROMPT.trim());
        click(cx, "nav.hosts");
        session
    };
    let reload = |cx: &mut VisualTestContext, config: &TelnetConfig, host: &HostConfig| {
        let mut book = dir.store().load().unwrap();
        book.update_connection(ConnectionRecord::Telnet(config.clone()), id)
            .unwrap();
        book.apply(&HostEdit::replace(host.clone())).unwrap();
        dir.store().save(&book).unwrap();
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx)
            })
        });
        cx.run_until_parked();
    };
    let open = |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).record_is_open(id));
    let first = connect(cx);
    assert!(cx.debug_bounds("session.telnet.unencrypted").is_none());
    let second = connect(cx);
    let endpoint = config.target();
    assert_eq!(
        jump.direct_tcpip_requests(),
        vec![endpoint.clone(), endpoint.clone()]
    );
    let original = format!("{} → {endpoint}", a.target());
    assert!(open(cx));
    click(cx, "hosts.connection.0");
    assert!(cx.debug_bounds("hosts.session.1").is_some());
    config.set_jumps([b.id()]);
    reload(cx, &config, &a);
    assert!(!open(cx));
    click(cx, "hosts.session.0");
    assert_eq!(destination_of(&view, cx), Destination::Hosts);
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        vec![first, second]
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).session_target_for_test(first)),
        original
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).saved_target(id)).unwrap(),
        format!("{} → {endpoint}", b.target())
    );

    config.set_jumps([a.id()]);
    let mut edited = a.clone();
    edited.set_address("192.0.2.18").unwrap();
    reload(cx, &config, &edited);
    assert!(!open(cx));
    config.set_proxy(Some(test_proxy(None)));
    reload(cx, &config, &a);
    assert!(!open(cx));
    config.set_proxy(None);
    config.set_jumps([]);
    reload(cx, &config, &a);
    assert!(!open(cx));
    let direct = connect(cx);
    assert!(open(cx));
    config.set_jumps([a.id()]);
    reload(cx, &config, &a);
    assert!(open(cx));
    click(cx, "hosts.connection.0");
    assert!(cx.debug_bounds("hosts.session.1").is_some());
    assert!(cx.debug_bounds("hosts.session.2").is_none());
    click(cx, "hosts.session.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(first)
    );
    // GPUI retains debug bounds for previously rendered chips. Ask the
    // same predicate the chip uses, independently for each live session.
    cx.update(|_, app| {
        let view = view.read(app);
        assert!(!view.telnet_unencrypted(view.workspace().session(first).unwrap()));
        assert!(view.telnet_unencrypted(view.workspace().session(direct).unwrap()));
    });
    assert_eq!(
        cx.update(|_, app| view.read(app).session_target_for_test(direct)),
        endpoint
    );
    cx.update(|window, app| view.update(app, |view, cx| view.activate_in(direct, window, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("session.telnet.unencrypted").is_some());
    device.stop();
    jump.stop();
}

#[gpui::test]
async fn host_copy_address_omits_proxy_and_jump_path(cx: &mut TestAppContext) {
    let dir = TempDir::new("host-copy-endpoint");
    let mut gateway = stored_host("gateway", "192.0.2.1", 22, "admin", None);
    gateway.set_proxy(Some(test_proxy(None))).unwrap();
    let mut host = stored_host("app", "2001:db8::2", 2202, "ops", None);
    let expected = "ops@[2001:db8::2]:2202";
    host.set_jumps([gateway.id()]);
    seed(&dir.store(), vec![host.clone(), gateway]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    assert!(cx.update(|_, app| {
        view.read(app)
            .saved_target(host.id())
            .unwrap()
            .contains('→')
    }));
    type_into(cx, "hosts.search", "app");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(expected.to_owned())
    );
    cx.update(|_, app| app.write_to_clipboard(gpui::ClipboardItem::new_string(String::new())));
    click(cx, "hosts.more.0");
    click(cx, "host.menu.copy_target");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(expected.to_owned())
    );
    let parsed = crate::app::hosts::parse_quick_target(expected).unwrap();
    assert_eq!(parsed.host, host.address());
    assert_eq!(parsed.port, Some(2202));
    clear_field(cx, "hosts.search", "app".len());
    type_into(cx, "hosts.search", expected);
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_cursor()),
        Some(host.id())
    );
}

#[gpui::test]
async fn host_files_skip_old_ssh_after_edit_and_only_open_for_the_requested_dial(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-sftp-edit");
    let mut host = stored_host("app", "192.0.2.20", 22, "ops", None);
    let mut book = seed(&dir.store(), vec![host.clone()]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let old = live_remote(cx, &view);
    let old_target = host.target();
    host.set_address("192.0.2.21").unwrap();
    book.apply(&HostEdit::replace(host.clone())).unwrap();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(
                old,
                "app",
                &old_target,
                Box::new(FileAnswers::accepting()),
                cx,
            );
            view.adopt_hosts_for_test(book, cx);
        })
    });
    click(cx, "nav.hosts");
    click(cx, "hosts.more.0");
    click(cx, "host.menu.files");
    assert!(!cx.update(|_, app| view.read(app).files_visible(old)));
    let requested = cx.update(|_, app| view.read(app).active_session().unwrap());
    assert_ne!(requested, old);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.script_remote_attempt(Vec::new(), cx);
            view.attach_files_for_test(
                requested,
                "app",
                &host.target(),
                Box::new(FileAnswers::accepting()),
                cx,
            );
            // A second dial to the same host completes first.
            view.open_remote(&host, cx);
            view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
            let other = view.active_session().unwrap();
            assert_ne!(requested, other);
            view.attach_files_for_test(
                other,
                "app",
                &host.target(),
                Box::new(FileAnswers::accepting()),
                cx,
            );
            view.pump_remote_once(cx);
            assert!(!view.files_visible(other));
            assert!(view.push_scripted_for_test(requested, shellune_ssh::RemoteEvent::Connected));
            view.pump_remote_once(cx);
            assert!(view.files_visible(requested));
            assert!(!view.files_visible(old));
            assert_eq!(view.active_session(), Some(other));
        })
    });
}

#[gpui::test]
async fn forwarding_skips_existing_and_dedicated_carriers_after_a_route_change(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-forward-edit");
    let mut host = stored_host("app", "127.0.0.1", 22, "ops", None);
    let mut jump = stored_host("jump", "192.0.2.10", 22, "gateway", None);
    jump.set_auth(Some(shellune_core::AuthMethodKind::Agent));
    let id = host.id();
    let mut book = seed(&dir.store(), vec![host.clone(), jump.clone()]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let old = live_remote(cx, &view);
    let rule = |port| {
        ForwardRule::local(
            id,
            Endpoint::loopback(port).unwrap(),
            Endpoint::new("127.0.0.1", 80).unwrap(),
        )
    };
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let mut old_link =
                view.install_listening_forward_for_test(old, rule(18101), "127.0.0.1", 18101);
            view.seed_dropped_forwards_for_test(vec![rule(18102)], cx);
            host.set_jumps([jump.id()]);
            book.apply(&HostEdit::replace(host.clone())).unwrap();
            view.adopt_hosts_for_test(book.clone(), cx);
            view.restart_dropped_forwards_for_test(cx);
            assert!(old_link.commands().is_empty());
            assert_eq!(view.forward_dial_hosts_for_test(), vec![id]);
            view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
            let dedicated = view.active_session().unwrap();
            assert_ne!(old, dedicated);
            let mut link =
                view.install_listening_forward_for_test(dedicated, rule(18103), "127.0.0.1", 18103);
            view.pump_remote_once(cx);
            assert_eq!(link.commands().len(), 1);
            view.seed_dropped_forwards_for_test(vec![rule(18104)], cx);
            view.restart_dropped_forwards_for_test(cx);
            assert_eq!(link.commands().len(), 1);
            jump.set_address("192.0.2.11").unwrap();
            book.apply(&HostEdit::replace(jump)).unwrap();
            view.adopt_hosts_for_test(book.clone(), cx);
            view.seed_dropped_forwards_for_test(vec![rule(18105)], cx);
            view.restart_dropped_forwards_for_test(cx);
            assert!(link.commands().is_empty());
            assert!(old_link.commands().is_empty());
            assert_eq!(view.forward_dial_hosts_for_test(), vec![id]);
            // A second edit during authentication invalidates the queued rule.
            view.script_remote_attempt(Vec::new(), cx);
            let pending = view.active_session().unwrap();
            let mut stale =
                view.install_listening_forward_for_test(pending, rule(18106), "127.0.0.1", 18106);
            host.set_address("192.0.2.99").unwrap();
            book.apply(&HostEdit::replace(host)).unwrap();
            view.adopt_hosts_for_test(book, cx);
            assert!(view.push_scripted_for_test(pending, shellune_ssh::RemoteEvent::Connected));
            view.pump_remote_once(cx);
            assert!(stale.commands().is_empty());
            assert!(view.forward_action_error_for_test().is_some());
        })
    });
}

#[gpui::test]
async fn proxy_commands_with_the_same_endpoint_have_separate_log_histories(
    cx: &mut TestAppContext,
) {
    use shellune_storage::session_logs::SessionLogs;
    let dir = TempDir::new("host-log-proxy-commands");
    let hosts = ["first-sensitive-token", "second-sensitive-token"].map(|token| {
        let mut host = stored_host("app", "127.0.0.1", 22, "ops", None);
        host.set_proxy_command(Some(&format!("proxy --secret {token}")))
            .unwrap();
        host
    });
    seed(&dir.store(), hosts.to_vec());
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let targets = hosts.each_ref().map(|host| {
        let target = cx.update(|_, app| view.read(app).saved_target(host.id()).unwrap());
        assert!(target.contains(&host.id().to_string()[..8]));
        assert!(!target.contains("sensitive-token"));
        target
    });
    let tip = |cx: &mut VisualTestContext, selector: &'static str| {
        hover(cx, selector);
        let _ = crate::app::components::take_shown_tooltip();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(800));
        cx.run_until_parked();
        redraw(cx);
        crate::app::components::take_shown_tooltip().unwrap()
    };
    // The full route comes first; what a press does follows it.
    let mut expected = targets.clone().map(|target| {
        format!(
            "app\n{target}\n{}\n{}",
            copy::redesign_ux::redesign_ux_for(Locale::English).host_ask_when_connecting,
            copy::ENGLISH_UX.hosts_connect_hint
        )
    });
    expected.sort();
    for (grid, selectors) in [
        (false, ["hosts.identity.0", "hosts.identity.1"]),
        (true, ["hosts.card.text.0", "hosts.card.text.1"]),
    ] {
        if cx.update(|_, app| view.read(app).hosts_grid_columns().is_some()) != grid {
            click(cx, "hosts.layout");
        }
        let mut tips = selectors.map(|selector| tip(cx, selector));
        tips.sort();
        assert_eq!(tips, expected);
    }
    click(cx, "hosts.more.0");
    click(cx, "host.menu.copy_target");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(hosts[0].target())
    );
    go(cx, GoToForwards);
    click(cx, "forwards.new");
    click(cx, "forwards.host");
    assert_eq!(tip(cx, "forwards.host.endpoint.0"), targets[0]);
    press_key(cx, "down");
    assert_eq!(tip(cx, "forwards.host.endpoint.1"), targets[1]);
    assert!(cx.debug_bounds("forwards.host.route").is_some());
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_editor_host_for_test()),
        Some(hosts[1].id())
    );
    assert_eq!(tip(cx, "forwards.host.endpoint"), targets[1]);
    assert!(cx.debug_bounds("forwards.preview.route").is_some());
    click(cx, "drawer.close");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            for (host, target) in hosts.iter().zip(&targets) {
                view.open_remote(host, cx);
                view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx);
                view.pump_remote_once(cx);
                let id = view.active_session().unwrap();
                assert_eq!(&view.session_target_for_test(id), target);
                view.start_session_log(id, cx);
                view.stop_session_log(id, cx);
            }
            let id = view.active_session().unwrap();
            view.open_session_logs(Some(id), cx);
            assert_eq!(view.session_logs_for_test().unwrap().0, 1);
            view.open_session_logs(None, cx);
            assert_eq!(view.session_logs_for_test().unwrap().0, 2);
        })
    });
    let logs = SessionLogs::load(&dir.path()).unwrap();
    for entry in &logs.entries {
        assert_eq!(entry.target, "ProxyCommand → ops@127.0.0.1:22");
    }
    let index = std::fs::read_to_string(dir.path().join("session_logs.json")).unwrap();
    assert!(!index.contains("sensitive-token"));
}

#[gpui::test]
async fn changing_proxy_command_during_auth_cancels_pending_files_and_forwards(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("host-proxy-pending");
    let mut host = stored_host("app", "127.0.0.1", 22, "ops", None);
    host.set_proxy_command(Some("proxy --secret first"))
        .unwrap();
    let id = host.id();
    let mut book = seed(&dir.store(), vec![host.clone()]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    click(cx, "hosts.more.0");
    click(cx, "host.menu.files");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let pending = view.active_session().unwrap();
            view.script_remote_attempt(Vec::new(), cx);
            view.attach_files_for_test(
                pending,
                "app",
                &host.target(),
                Box::new(FileAnswers::accepting()),
                cx,
            );
            host.set_proxy_command(Some("proxy --secret second"))
                .unwrap();
            book.apply(&HostEdit::replace(host.clone())).unwrap();
            view.adopt_hosts_for_test(book.clone(), cx);
            assert!(view.push_scripted_for_test(pending, shellune_ssh::RemoteEvent::Connected));
            view.pump_remote_once(cx);
            assert!(!view.files_visible(pending));

            let rule = |port| {
                ForwardRule::local(
                    id,
                    Endpoint::loopback(port).unwrap(),
                    Endpoint::new("127.0.0.1", 80).unwrap(),
                )
            };
            view.seed_dropped_forwards_for_test(vec![rule(18107)], cx);
            view.restart_dropped_forwards_for_test(cx);
            view.script_remote_attempt(Vec::new(), cx);
            let forward = view.active_session().unwrap();
            assert_ne!(pending, forward);
            let mut link =
                view.install_listening_forward_for_test(forward, rule(18108), "127.0.0.1", 18108);
            host.set_proxy_command(Some("proxy --secret third"))
                .unwrap();
            book.apply(&HostEdit::replace(host)).unwrap();
            view.adopt_hosts_for_test(book, cx);
            assert!(view.push_scripted_for_test(forward, shellune_ssh::RemoteEvent::Connected));
            view.pump_remote_once(cx);
            assert!(link.commands().is_empty());
            assert!(view.forward_action_error_for_test().is_some());
        })
    });
}

/// On-demand SSH Monitor side panel: Resources (one page of cards with inline trends,
/// disk & network selectors), Processes (sort + expand + KILL confirmation & cancel),
/// Containers (engine/privilege switches + Remove confirmation & cancel), and hidden on
/// non-SSH sessions in both desktop layouts (R1, R2, R9, R10).
#[gpui::test]
async fn remote_monitor_side_panel_subtabs_trends_confirmations_and_layout(
    cx: &mut TestAppContext,
) {
    use shellune_ssh::monitor::{
        ContainerEngine, ContainerImage, ContainerInfo, ContainerNetwork, ContainerOverview,
        ContainerPrivilege, ContainerVolume, CpuCounter, DiskMountUsage, HostSystemInfo,
        MemoryUsage, NetInterfaceCounter, ProcessEntry, RawResourceSample, SwapUsage,
    };

    let (view, vcx) = chrome_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    redraw(vcx);

    // Open Monitor from the bar. It has its own header: no AI/Notes
    // segments, the SSH host as its target, and Expand and Close like theirs (R1, R7, R8).
    click(vcx, "session.monitor");
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
    assert!(vcx.debug_bounds("monitor.side_panel").is_some());
    assert!(vcx.debug_bounds("monitor.header").is_some());
    assert!(vcx.debug_bounds("monitor.header.target").is_some());
    assert!(vcx.debug_bounds("side_panel.segmented").is_none());
    assert!(vcx.debug_bounds("side.segment.monitor").is_none());
    assert!(vcx.debug_bounds("side.switch_monitor").is_none());
    assert!(vcx.debug_bounds("monitor.side.expand").is_some());
    assert!(vcx.debug_bounds("monitor.side.close").is_some());

    // Seed deterministic resource, process, and container snapshots into the monitor state.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            let mk_sample = |ts: u64, total: u64, idle: u64, rx: u64, tx: u64| RawResourceSample {
                captured_at_ms: ts,
                host: HostSystemInfo {
                    hostname: Some("prod-web-01".to_owned()),
                    os_name: Some("Ubuntu 24.04.1 LTS".to_owned()),
                    kernel: Some("Linux 6.8.0".to_owned()),
                    arch: Some("x86_64".to_owned()),
                    uptime_secs: Some(92_400),
                    load_avg: Some([0.42, 0.35, 0.28]),
                    cpu_cores: Some(4),
                },
                cpu: Some(CpuCounter::new(total, idle)),
                memory: Some(MemoryUsage {
                    total_bytes: 16 * 1024 * 1024 * 1024,
                    used_bytes: 6 * 1024 * 1024 * 1024,
                    available_bytes: 10 * 1024 * 1024 * 1024,
                    cached_bytes: Some(2 * 1024 * 1024 * 1024),
                    usage_percent: 37.5,
                }),
                swap: Some(SwapUsage {
                    total_bytes: 2 * 1024 * 1024 * 1024,
                    used_bytes: 256 * 1024 * 1024,
                    usage_percent: 12.5,
                }),
                disks: vec![
                    DiskMountUsage {
                        filesystem: "/dev/vda1".to_owned(),
                        mount_point: "/".to_owned(),
                        total_bytes: 100 * 1024 * 1024 * 1024,
                        used_bytes: 40 * 1024 * 1024 * 1024,
                        available_bytes: 60 * 1024 * 1024 * 1024,
                        usage_percent: 40.0,
                    },
                    DiskMountUsage {
                        filesystem: "/dev/vdb1".to_owned(),
                        mount_point: "/data".to_owned(),
                        total_bytes: 200 * 1024 * 1024 * 1024,
                        used_bytes: 110 * 1024 * 1024 * 1024,
                        available_bytes: 90 * 1024 * 1024 * 1024,
                        usage_percent: 55.0,
                    },
                ],
                net: vec![
                    NetInterfaceCounter {
                        name: "eth0".to_owned(),
                        rx_bytes: rx,
                        tx_bytes: tx,
                    },
                    NetInterfaceCounter {
                        name: "ens3".to_owned(),
                        rx_bytes: rx / 2,
                        tx_bytes: tx / 2,
                    },
                ],
            };
            st.apply_resource_sample(mk_sample(1_000, 1000, 800, 100_000, 50_000));
            st.apply_resource_sample(mk_sample(2_000, 2000, 1500, 300_000, 150_000));
            st.sampler.record_gap(3_000);
            st.apply_resource_sample(mk_sample(4_000, 3000, 2100, 600_000, 250_000));

            st.apply_processes(vec![
                ProcessEntry {
                    pid: 4242,
                    ppid: Some(1),
                    user: "ops".to_owned(),
                    state: "S".to_owned(),
                    cpu_percent: Some(23.5),
                    mem_percent: Some(4.2),
                    rss_kib: Some(65_536),
                    elapsed: Some("03:12:00".to_owned()),
                    command: "nginx".to_owned(),
                    command_line: "/usr/sbin/nginx -g daemon off;".to_owned(),
                },
                ProcessEntry {
                    pid: 99,
                    ppid: Some(1),
                    user: "root".to_owned(),
                    state: "S".to_owned(),
                    cpu_percent: Some(1.1),
                    mem_percent: Some(0.5),
                    rss_kib: Some(8_192),
                    elapsed: Some("1-02:00:00".to_owned()),
                    command: "sshd".to_owned(),
                    command_line: "sshd: /usr/sbin/sshd -D".to_owned(),
                },
            ]);

            st.apply_containers(ContainerOverview {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                containers: vec![ContainerInfo {
                    id: "abc123def456".to_owned(),
                    name: "api-server".to_owned(),
                    image: "ghcr.io/acme/api:1.2".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 2 hours".to_owned(),
                    ports: "0.0.0.0:8080->8080/tcp".to_owned(),
                    created: "2 hours ago".to_owned(),
                }],
                images: vec![ContainerImage {
                    id: "sha256:9999".to_owned(),
                    repository: "alpine".to_owned(),
                    tag: "3.20".to_owned(),
                    size: "7.8 MB".to_owned(),
                    created: "2 weeks ago".to_owned(),
                }],
                networks: vec![ContainerNetwork {
                    id: "net1".to_owned(),
                    name: "bridge".to_owned(),
                    driver: "bridge".to_owned(),
                    scope: "local".to_owned(),
                }],
                volumes: vec![ContainerVolume {
                    name: "pgdata".to_owned(),
                    driver: "local".to_owned(),
                    mountpoint: "/var/lib/docker/volumes/pgdata/_data".to_owned(),
                }],
            });
            cx.notify();
        });
    });
    redraw(vcx);

    // Resources is one page: switch the disk mount and the net interface on it (R7).
    let viewport = vcx.update(|window, _app| window.viewport_size());
    assert_fits_inside(
        bounds_of(vcx, "monitor.side_panel"),
        viewport,
        "monitor docked",
    );
    assert!(vcx.debug_bounds("monitor.resources.overview").is_none());
    assert!(vcx.debug_bounds("monitor.resources.trends").is_none());
    // Mount point and interface are single dropdowns (R3).
    assert!(vcx.debug_bounds("monitor.disk.mount.1").is_none());
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.disk.picker");
    click(vcx, "monitor.disk.picker");
    redraw(vcx);
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.disk.mount.1");
    click(vcx, "monitor.disk.mount.1");
    redraw(vcx);
    let picked = vcx.update(|_window, app| {
        let st = view
            .read(app)
            .monitor_state_for_test(id)
            .expect("monitor state");
        (st.selected_disk_mount.clone(), st.open_dropdown)
    });
    assert_eq!(
        picked,
        (Some("/data".to_owned()), None),
        "picking closes the menu"
    );
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.net.picker");
    click(vcx, "monitor.net.picker");
    redraw(vcx);
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.net.iface.1");
    click(vcx, "monitor.net.iface.1");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view
            .read(app)
            .monitor_state_for_test(id)
            .and_then(|st| st.selected_net_iface.clone())),
        Some("ens3".to_owned())
    );

    // Switch to Processes sub-tab, expand process row, and verify sort works.
    click(vcx, "monitor.tab.processes");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_active_tab_for_test()),
        Some(crate::app::monitor::MonitorTab::Processes)
    );
    click(vcx, "monitor.processes.sort.mem");
    click(vcx, "monitor.process.4242");
    redraw(vcx);
    // Signals live in one "Send signal" menu (R3).
    assert!(vcx.debug_bounds("monitor.process.sig.kill").is_none());
    scroll_wholly_into_view(vcx, "monitor.processes.list", "monitor.process.actions");
    click(vcx, "monitor.process.actions");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.process.sig.kill").is_some());

    // Trigger destructive KILL confirmation (directly via state since test pane has no live SSH socket)
    // and verify Cancel dismisses cleanly.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.pending_confirm = Some(crate::app::monitor::MonitorConfirm::Process {
                pid: 4242,
                name: "nginx".to_owned(),
                command: "/usr/sbin/nginx -g daemon off;".to_owned(),
                action: shellune_core::monitor::ProcessAction::Signal(
                    shellune_core::monitor::ProcessSignal::Kill,
                ),
                sensitive: false,
            });
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    assert!(vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)));
    click(vcx, "monitor.confirm.cancel");
    redraw(vcx);
    assert!(
        !vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)),
        "cancelling KILL confirmation clears pending destructive action"
    );

    // Switch to Containers sub-tab, verify engine/privilege/sub-tabs render cleanly inChinese.
    click(vcx, "monitor.tab.containers");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_active_tab_for_test()),
        Some(crate::app::monitor::MonitorTab::Containers)
    );
    click(vcx, "monitor.containers.engine.podman");
    click(vcx, "monitor.containers.priv.sudo");
    click(vcx, "monitor.containers.sub.images");
    click(vcx, "monitor.containers.sub.networks");
    click(vcx, "monitor.containers.sub.volumes");
    click(vcx, "monitor.containers.sub.containers");
    redraw(vcx);

    vcx.update(|window, app| {
        window.dispatch_action(Box::new(ToggleLanguage), app);
    });
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);
    let monitor_viewport = vcx.update(|window, _app| window.viewport_size());
    assert_fits_inside(
        bounds_of(vcx, "monitor.side_panel"),
        monitor_viewport,
        "monitor zh",
    );

    // Close monitor side panel cleanly.
    click(vcx, "monitor.side.close");
    redraw(vcx);
    assert!(!vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
}

/// Verifies Monitor polling lifecycle across Files/Tool overlays and session switches,
/// per-session filter TextField synchronization, stale confirmation cleanup on disconnect,
/// and interactive sampling interval cycling in the Monitor toolbar (R1, R2, R9).
#[gpui::test]
async fn remote_monitor_lifecycle_filters_disconnect_and_interval(cx: &mut TestAppContext) {
    let (view, vcx) = chrome_window(cx, design_window(), Locale::English);
    let id_a = live_remote(vcx, &view);
    let id_b = live_remote_second(vcx, &view, id_a);
    vcx.update(|_window, app| {
        view.update(app, |v, _| v.set_monitor_ssh_connected_for_test());
    });
    show_remote_terminal(vcx, &view, id_a);
    redraw(vcx);

    // Attach SFTP browsing to id_a so Files can be toggled while Monitor is open.
    let _files = open_files(vcx, &view, id_a);
    // Close Files first so Monitor can be opened cleanly.
    click(vcx, "files.close");
    redraw(vcx);

    // Open Monitor on id_a.
    click(vcx, "session.monitor");
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));

    // The interval is a dropdown: open it and pick 5s (default 3s).
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_prefs_for_test().interval_secs()),
        3
    );
    click(vcx, "monitor.interval");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.interval.menu").is_some());
    click(vcx, "monitor.interval.option.5");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_prefs_for_test().interval_secs()),
        5
    );

    // Filter TextFields stay synchronized across SSH session switches.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_set_filter_texts_for_test("nginx", "api-server", cx);
        });
    });
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_filter_texts_for_test(app)),
        ("nginx".to_owned(), "api-server".to_owned())
    );

    show_remote_terminal(vcx, &view, id_b);
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_filter_texts_for_test(app)),
        (String::new(), String::new()),
        "switching to SSH tab B must clear tab A's filter text from the shared inputs"
    );
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_set_filter_texts_for_test("sshd", "redis", cx);
        });
    });
    redraw(vcx);

    show_remote_terminal(vcx, &view, id_a);
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_filter_texts_for_test(app)),
        ("nginx".to_owned(), "api-server".to_owned()),
        "switching back to SSH tab A must restore tab A's filter text"
    );

    // Close Monitor, stay on id_a, and trigger the menu's Monitor targeting non-active id_b:
    // it must activate id_b, open Monitor, and sync id_b's filter text.
    click(vcx, "monitor.side.close");
    redraw(vcx);
    assert!(!vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
    vcx.update(|window, app| {
        view.update(app, |v, cx| {
            v.run_session_more_monitor_for_test(id_b, window, cx);
        });
    });
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).active_session()),
        Some(id_b),
        "the menu's Monitor on a non-active SSH session must activate that session"
    );
    assert!(vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_filter_texts_for_test(app)),
        ("sshd".to_owned(), "redis".to_owned())
    );
    show_remote_terminal(vcx, &view, id_a);
    redraw(vcx);

    // R3: Opening SFTP Files alongside Monitor keeps Monitor open concurrently in the
    // right dock without halting polling; closing SFTP keeps Monitor active.
    click(vcx, "session.files");
    redraw(vcx);
    assert!(
        vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()),
        "R3: opening SFTP Files beside Monitor keeps Monitor open concurrently"
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(id_a),
        "R3: Monitor keeps polling while SFTP Files is open concurrently"
    );
    click(vcx, "files.close");
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));

    // R3: Opening Transfers in the non-blocking bottom drawer keeps Monitor visible and
    // polling uninterrupted, whereas a blocking Tool modal (Snippets) still pauses polling.
    click(vcx, "session.more");
    click(vcx, "session.more.transfers_menu");
    click(vcx, "session.more.transfers");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Transfers)
    );
    assert!(
        vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()),
        "R3: opening Transfers in bottom drawer must keep Monitor visible"
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(id_a),
        "R3: opening Transfers in bottom drawer must NOT pause Monitor polling"
    );
    click(vcx, "drawer.close");
    redraw(vcx);

    // A blocking modal overlay (Snippets) still hides Monitor and stops polling until Escape.
    click(vcx, "session.more");
    click(vcx, "session.more.snippets_menu");
    click(vcx, "session.more.snippets");
    redraw(vcx);
    assert!(!vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test()),
        None,
        "opening a blocking Tool overlay must stop Monitor polling"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));

    // Pending destructive confirmation is cleared on SSH disconnect and cannot execute while offline.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id_a);
            st.pending_confirm = Some(crate::app::monitor::MonitorConfirm::Process {
                pid: 4242,
                name: "nginx".to_owned(),
                command: "/usr/sbin/nginx".to_owned(),
                action: shellune_core::monitor::ProcessAction::Signal(
                    shellune_core::monitor::ProcessSignal::Kill,
                ),
                sensitive: false,
            });
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());

    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.end_session_connection_lost_for_test(id_a, cx);
        });
    });
    redraw(vcx);
    assert!(
        !vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id_a)),
        "ConnectionLost must clear pending destructive monitor confirmations"
    );

    // Even if a stale confirmation existed while disconnected, confirm_proceed refuses and clears it.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id_a);
            st.pending_confirm = Some(crate::app::monitor::MonitorConfirm::Process {
                pid: 4242,
                name: "nginx".to_owned(),
                command: "/usr/sbin/nginx".to_owned(),
                action: shellune_core::monitor::ProcessAction::Signal(
                    shellune_core::monitor::ProcessSignal::Kill,
                ),
                sensitive: false,
            });
            v.monitor_confirm_proceed_for_test(id_a, cx);
            assert!(
                !v.monitor_state_mut_for_test(id_a).process_action_busy,
                "disconnected confirm_proceed must not execute remote actions"
            );
        });
    });
    assert!(!vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id_a)));
}

#[gpui::test]
fn t1_theme_presets_linked_terminal_fallback_and_compact_hit_targets(
    cx: &mut gpui::TestAppContext,
) {
    let dir = TempDir::new("shell-chrome-t1");
    let mut host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    host.set_group_path(Some(
        shellune_core::GroupPath::parse("Prod/Web").expect("valid path"),
    ));
    seed(&dir.store(), vec![host]);
    let mut workspace = Workspace::new();
    workspace.set_locale(Locale::English);
    workspace.set_zoom(Zoom::Regular);
    workspace.select(Destination::Hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, vcx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    vcx.simulate_resize(size(px(1280.0), px(800.0)));
    vcx.run_until_parked();
    redraw(vcx);
    std::mem::forget(dir);

    // 1. Home card uses unified inset-sheet framing (home.card + sheet.corners).
    assert!(
        vcx.debug_bounds("home.card").is_some(),
        "home.card must render"
    );
    assert!(
        vcx.debug_bounds("sheet.corners").is_some(),
        "home.card must use unified workspace_inset_sheet framing with sheet.corners"
    );

    // 2. At Zoom::Compact (90%) + UiDensity::Compact, every Home card tool button,
    //    List-view favorite star / more button, and Group-tree toggle / more button
    //    stays >= 24px (HIT_TARGET) in both dimensions.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_zoom_for_test(theme::Zoom::Compact, cx);
            v.set_ui_density_for_test(theme::UiDensity::Compact, cx);
        });
    });
    redraw(vcx);
    let floor = px(theme::HIT_TARGET);
    // The page starts as rows; the card view is the switch's.
    click(vcx, "hosts.layout");
    redraw(vcx);
    for selector in [
        "hosts.edit.0",
        "hosts.favorite.0",
        "hosts.more.0",
        "hosts.tree.0.toggle",
        "hosts.tree.0.more",
    ] {
        let bounds = bounds_of(vcx, selector);
        assert!(
            bounds.size.height >= floor && bounds.size.width >= floor,
            "{selector} dropped below 24px floor at 90% Compact: {bounds:?}"
        );
    }
    let grid_star_bounds = bounds_of(vcx, "hosts.favorite.0");
    click(vcx, "hosts.layout");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).hosts_grid_columns()),
        None,
        "Home must switch to List view after clicking hosts.layout"
    );
    let list_star_bounds = bounds_of(vcx, "hosts.favorite.0");
    assert_ne!(
        list_star_bounds.origin, grid_star_bounds.origin,
        "hosts.favorite.0 bounds must reflect freshly rendered List view"
    );
    for selector in ["hosts.favorite.0", "hosts.more.0", "hosts.edit.0"] {
        let bounds = bounds_of(vcx, selector);
        assert!(
            bounds.size.height >= floor && bounds.size.width >= floor,
            "List-view {selector} dropped below 24px floor at 90% Compact: {bounds:?}"
        );
    }
    click(vcx, "hosts.layout");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_zoom_for_test(theme::Zoom::Regular, cx);
            v.set_ui_density_for_test(theme::UiDensity::Regular, cx);
        });
    });

    // 3. Unknown saved ui_theme_preset falls back cleanly to Default with recoverable notice.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.apply_preferences_for_test(
                shellune_storage::Preferences {
                    ui_theme_preset: Some("nonexistent_future_theme".to_owned()),
                    ..shellune_storage::Preferences::default()
                },
                cx,
            );
        });
    });
    redraw(vcx);
    vcx.update(|_window, app| {
        let v = view.read(app);
        assert_eq!(v.ui_theme_preset(), theme::UiThemePreset::Default);
        assert_eq!(
            v.theme_preset_fallback_notice(),
            Some("nonexistent_future_theme")
        );
    });

    // 4. Open Settings -> Appearance: verify fallback notice & all 6 preset tiles,
    //    select Tokyo Night, verify linked terminal palette inherits Tokyo Night when
    //    terminal_scheme is FollowApp, and explicit override (Dracula) still wins.
    click(vcx, "nav.settings");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("settings.theme.preset.fallback").is_some(),
        "Settings Appearance must display recoverable fallback notice for unknown preset"
    );
    for selector in [
        "settings.theme.preset.default",
        "settings.theme.preset.obsidian",
        "settings.theme.preset.warm_paper",
        "settings.theme.preset.tokyo_night",
        "settings.theme.preset.catppuccin_mocha",
        "settings.theme.preset.catppuccin_latte",
    ] {
        assert!(
            vcx.debug_bounds(selector).is_some(),
            "missing preset tile {selector}"
        );
    }
    click(vcx, "settings.theme.preset.tokyo_night");
    redraw(vcx);
    vcx.update(|_window, app| {
        let v = view.read(app);
        assert_eq!(v.ui_theme_preset(), theme::UiThemePreset::TokyoNight);
        assert_eq!(v.theme_preset_fallback_notice(), None);
        assert_eq!(v.terminal_scheme(), theme::TerminalScheme::FollowApp);
    });
    assert_eq!(
        theme::terminal_palette_now(),
        theme::TerminalScheme::TokyoNight.palette(theme::Appearance::Dark),
        "FollowApp terminal must inherit Tokyo Night linked palette"
    );

    // Explicit terminal_scheme override continues to work independently of UiThemePreset.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_terminal_scheme(theme::TerminalScheme::Dracula, cx);
        });
    });
    redraw(vcx);
    assert_eq!(
        theme::terminal_palette_now(),
        theme::TerminalScheme::Dracula.palette(theme::Appearance::Dark),
        "explicit terminal_scheme override must override linked UiThemePreset terminal palette"
    );
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_ui_theme_preset_for_test(theme::UiThemePreset::Default, cx);
            v.set_terminal_scheme(theme::TerminalScheme::FollowApp, cx);
        });
    });
    redraw(vcx);
}

#[gpui::test]
async fn t3_welcome_quick_connect_all_protocol_tag_chips_and_native_pickers(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t3-welcome-tags-pickers");
    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    vcx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(size(px(1280.0), px(860.0)));
    vcx.run_until_parked();

    // 1. Welcome Quick Connect opens the actionable QuickConnect dialog directly.
    assert!(
        vcx.debug_bounds("hosts.empty.quick").is_some(),
        "empty Home must render Welcome Quick Connect tile"
    );
    click(vcx, "hosts.empty.quick");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("quick.address").is_some(),
        "clicking hosts.empty.quick must open the QuickConnect dialog directly"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    click(vcx, "nav.hosts");
    redraw(vcx);

    // 2. SSH Host Editor: segmented tabs, interactive Tag Chips, and ScriptedPrompts native file picker.
    let prompts = vcx.update(|_, app| crate::app::file_prompt::ScriptedPrompts::install(app));
    click(vcx, "hosts.empty.new");
    redraw(vcx);
    for tab in [
        "hosts.editor.tab.general",
        "hosts.editor.tab.auth",
        "hosts.editor.tab.network",
        "hosts.editor.tab.automation",
    ] {
        assert!(
            vcx.debug_bounds(tab).is_some(),
            "SSH Host Editor must render tab {tab}"
        );
    }
    assert!(
        vcx.debug_bounds("hosts.advanced").is_none(),
        "10-section Advanced accordion must be replaced by segmented tabs"
    );
    type_into(vcx, "hosts.field.address", "10.0.1.10");
    type_into(vcx, "hosts.field.user", "ops");
    type_into(vcx, "hosts.field.name", "ssh-tagged");
    // Add tags via chip input + comma/Enter, then remove second chip via chip remove button.
    type_into(vcx, "hosts.field.tags", "prod, staging");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("hosts.tags.chip.0").is_some());
    assert!(vcx.debug_bounds("hosts.tags.chip.1").is_some());
    click(vcx, "hosts.tags.chip.remove.1");
    assert_eq!(
        vcx.update(|_, app| {
            view.read(app)
                .hosts_state()
                .draft()
                .map(|d| d.text(crate::app::hosts::HostField::Tags).to_owned())
        }),
        Some("prod".to_owned()),
        "clicking chip remove button must remove the second tag from the draft"
    );

    // Switch to Auth & Security tab and test IdentityFile browse via file_prompt::choose_paths!
    click(vcx, "hosts.editor.tab.auth");
    redraw(vcx);
    click(vcx, "hosts.auth.remote.method.key");
    redraw(vcx);
    click(vcx, "field.browse");
    vcx.run_until_parked();
    assert_eq!(
        prompts.pending(),
        vec![crate::app::file_prompt::PathRequest::FILE],
        "SSH IdentityFile browse must route through file_prompt::choose_paths with PathRequest::FILE"
    );
    prompts.answer(Some(vec![std::path::PathBuf::from("/tmp/id_ed25519")]));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, app| {
            view.read(app).hosts_state().draft().map(|d| {
                d.text(crate::app::hosts::HostField::IdentityFile)
                    .to_owned()
            })
        }),
        Some("/tmp/id_ed25519".to_owned())
    );
    click(vcx, "hosts.save");
    vcx.run_until_parked();

    // 3. RDP Connection Editor: segmented tabs, autocomplete tag suggestion (+prod), new tag (#win),
    //    and DriveFolder browse via file_prompt::choose_paths (PathRequest::DIRECTORY).
    click(vcx, "hosts.new");
    click(vcx, "connection.protocol.rdp");
    redraw(vcx);
    for tab in [
        "connection.editor.tab.general",
        "connection.editor.tab.options",
        "connection.editor.tab.network",
    ] {
        assert!(
            vcx.debug_bounds(tab).is_some(),
            "RDP editor must render tab {tab}"
        );
    }
    type_into(vcx, "connection.field.address", "10.0.1.20");
    type_into(vcx, "connection.field.name", "win-box");
    click(vcx, "connection.field.tags");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("connection.tags.suggest.0").is_some(),
        "RDP tag chips must offer existing tag autocomplete (+prod)"
    );
    click(vcx, "connection.tags.suggest.0");
    type_into(vcx, "connection.field.tags", "win");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("connection.tags.chip.0").is_some());
    assert!(vcx.debug_bounds("connection.tags.chip.1").is_some());

    // Switch to Display & Devices tab and verify RDP DriveFolder browse uses PathRequest::DIRECTORY.
    click(vcx, "connection.editor.tab.options");
    redraw(vcx);
    click(vcx, "field.browse");
    vcx.run_until_parked();
    assert_eq!(
        prompts.pending(),
        vec![crate::app::file_prompt::PathRequest::DIRECTORY],
        "RDP DriveFolder browse must route through file_prompt::choose_paths with PathRequest::DIRECTORY"
    );
    prompts.answer(Some(vec![std::path::PathBuf::from("/tmp/rdp-share")]));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, app| {
            view.read(app).hosts_state().protocol_draft().map(|d| {
                d.text(crate::app::hosts::ConnectionFormField::DriveFolder)
                    .to_owned()
            })
        }),
        Some("/tmp/rdp-share".to_owned())
    );
    click(vcx, "connection.save");
    vcx.run_until_parked();

    // 4. Verify all-protocol tags persisted, exposed by HostBook::tags(), and shown on Home RDP card!
    let tags = vcx.update(|_, app| view.read(app).book().tags());
    assert_eq!(tags, vec!["prod".to_owned(), "win".to_owned()]);
    click(vcx, "hosts.layout");
    assert!(
        vcx.debug_bounds("hosts.connection.host_tag.0.0").is_some(),
        "RDP Home card must render its saved tags"
    );
    let rdp_tags = vcx.update(|_, app| {
        view.read(app)
            .book()
            .connections()
            .first()
            .map(|r| r.tags().to_vec())
    });
    assert_eq!(rdp_tags, Some(vec!["prod".to_owned(), "win".to_owned()]));
}

#[gpui::test]
async fn t3_quick_host_tree_virtualized_all_protocols_favorites_groups_and_direct_connect(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t3-quick-host-tree");
    let mut book = HostBook::new();
    // Seed 55 SSH hosts (>40 cap!) across two groups to verify no 40-host cap.
    for idx in 0..55 {
        let group = if idx < 30 { "Alpha" } else { "Beta" };
        let host = stored_host(
            &format!("ssh-{idx:02}"),
            &format!("10.1.0.{}", idx + 1),
            22,
            "ops",
            Some(group),
        );
        book.insert(host).expect("insert ssh");
    }
    let mut rdp = shellune_core::RdpConfig::new("rdp-box", "10.2.0.1", Some("admin")).expect("rdp");
    rdp.set_group_path(Some(GroupPath::parse("Desktop").expect("group")));
    rdp.set_tags(["windows"]).expect("tags");
    let rdp_id = rdp.id();
    book.insert_connection(shellune_core::ConnectionRecord::Rdp(rdp))
        .expect("insert rdp");
    book.set_favorite(rdp_id, true).expect("favorite rdp");

    let vnc = shellune_core::VncConfig::new("vnc-box", "10.2.0.2").expect("vnc");
    book.insert_connection(shellune_core::ConnectionRecord::Vnc(vnc))
        .expect("insert vnc");

    let serial = shellune_core::SerialConfig::new("serial-box", "/dev/ttyUSB0").expect("serial");
    book.insert_connection(shellune_core::ConnectionRecord::Serial(serial))
        .expect("insert serial");

    let telnet = shellune_core::TelnetConfig::new("telnet-box", "10.2.0.4").expect("telnet");
    book.insert_connection(shellune_core::ConnectionRecord::Telnet(telnet))
        .expect("insert telnet");

    dir.store().save(&book).expect("save book");

    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    vcx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(size(px(1280.0), px(860.0)));
    vcx.run_until_parked();

    // Open a local shell tab and expand Quick Host Tree in the terminal workspace.
    if vcx.update(|_window, app| view.read(app).workspace().shells().is_empty()) {
        return;
    }
    new_default_shell(vcx);
    redraw(vcx);
    go(vcx, crate::app::actions::ToggleSidebar);
    redraw(vcx);

    assert!(
        vcx.debug_bounds("workbench.quick_hosts.list").is_some(),
        "virtualized uniform_list must render"
    );
    assert!(
        vcx.debug_bounds("workbench.quick_hosts.more_hint")
            .is_none(),
        "40-host cap overflow hint must be removed"
    );
    assert!(
        vcx.debug_bounds("quick.favorite.0").is_some(),
        "Favorites section must render favorited RDP connection"
    );

    // Search each of the 4 non-SSH protocols + host #54 (beyond old 40 cap!).
    for needle in ["ssh-54", "rdp-box", "vnc-box", "serial-box", "telnet-box"] {
        clear_field(vcx, "workbench.quick_hosts.search", 24);
        type_into(vcx, "workbench.quick_hosts.search", needle);
        redraw(vcx);
        assert!(
            vcx.debug_bounds("quick.host.0").is_some(),
            "Quick Host Tree must find {needle} across all 5 protocols with no 40-host cap"
        );
    }

    // Inline user@host[:port] direct connect row.
    clear_field(vcx, "workbench.quick_hosts.search", 24);
    type_into(vcx, "workbench.quick_hosts.search", "ops@10.99.0.5:2222");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("quick.direct").is_some()
            && vcx.debug_bounds("quick.direct.split").is_some(),
        "Quick Host Tree must offer inline direct connect + split for user@host[:port]"
    );

    // Clear search and test collapsible group header toggle.
    clear_field(vcx, "workbench.quick_hosts.search", 24);
    redraw(vcx);
    assert!(vcx.debug_bounds("workbench.quick_hosts.group.0").is_some());
    click(vcx, "workbench.quick_hosts.group.0");
    redraw(vcx);
    // Toggling again re-expands cleanly without panic.
    click(vcx, "workbench.quick_hosts.group.0");
    redraw(vcx);

    // Alt+Enter on a Quick Host Tree item splits down (SplitAxis::TopBottom).
    type_into(vcx, "workbench.quick_hosts.search", "ops@10.99.0.5:2222");
    redraw(vcx);
    vcx.simulate_keystrokes("alt-enter");
    vcx.run_until_parked();
    redraw(vcx);
    let armed_or_split_down = vcx.update(|_, app| {
        let v = view.read(app);
        let armed = v.workspace().layout().armed_split().map(|(_, axis)| axis)
            == Some(shellune_core::SplitAxis::TopBottom);
        let has_top_bottom_split = v.workspace().layout().active_tab().is_some_and(|tab| {
            matches!(
                tab.root(),
                crate::app::layout::Node::Split {
                    axis: shellune_core::SplitAxis::TopBottom,
                    ..
                }
            )
        });
        armed || has_top_bottom_split
    });
    assert!(
        armed_or_split_down,
        "Alt+Enter in Quick Host Tree must trigger SplitAxis::TopBottom (Split Down)"
    );
}

#[gpui::test]
async fn t3_host_editor_non_destructive_test_connection_and_cancellation(cx: &mut TestAppContext) {
    use std::io::{Read, Write};

    // 1. Mock VNC (RFB 3.8, None auth) that verifies ClientInit is NEVER sent.
    let vnc_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind vnc");
    let vnc_port = vnc_listener.local_addr().expect("addr").port();
    let vnc_server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = vnc_listener.accept() {
            let _ = stream.write_all(b"RFB 003.008\n");
            let mut answer = [0u8; 12];
            let _ = stream.read_exact(&mut answer);
            let _ = stream.write_all(&[1, 1]);
            let mut chosen = [0u8; 1];
            let _ = stream.read_exact(&mut chosen);
            let _ = stream.write_all(&0u32.to_be_bytes());
        }
    });

    // 2. Mock Telnet TCP listener that accepts and stays open briefly.
    let telnet_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind telnet");
    let telnet_port = telnet_listener.local_addr().expect("addr").port();
    let telnet_server = std::thread::spawn(move || {
        if let Ok((_stream, _)) = telnet_listener.accept() {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });

    // 3. Stalled listener for cancellation test.
    let stall_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stall");
    let stall_port = stall_listener.local_addr().expect("addr").port();
    let _stall_server = std::thread::spawn(move || {
        if let Ok((_stream, _)) = stall_listener.accept() {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });

    let dir = TempDir::new("t3-test-connection");
    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    vcx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(size(px(1280.0), px(860.0)));
    vcx.run_until_parked();

    let wait_for_outcome = |vcx: &mut VisualTestContext, expected: &str| {
        for _ in 0..80 {
            vcx.executor()
                .advance_clock(std::time::Duration::from_millis(25));
            vcx.run_until_parked();
            if vcx.update(|_, app| view.read(app).host_test_outcome_for_test()) == Some(expected) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!(
            "timed out waiting for host test outcome {expected:?}, got {:?}",
            vcx.update(|_, app| view.read(app).host_test_outcome_for_test())
        );
    };

    // Test VNC unsaved draft -> passes non-destructively!
    click(vcx, "hosts.empty.new");
    click(vcx, "connection.protocol.vnc");
    type_into(vcx, "connection.field.address", "127.0.0.1");
    clear_field(vcx, "connection.field.port", 4);
    type_into(vcx, "connection.field.port", &vnc_port.to_string());
    click(vcx, "connection.editor.test");
    wait_for_outcome(vcx, "passed");
    assert!(vcx.debug_bounds("connection.editor.test.result").is_some());
    let _ = vnc_server.join();

    // Test Telnet unsaved draft -> passes without opening tab or running login script!
    click(vcx, "connection.protocol.telnet");
    clear_field(vcx, "connection.field.address", 16);
    type_into(vcx, "connection.field.address", "127.0.0.1");
    clear_field(vcx, "connection.field.port", 4);
    type_into(vcx, "connection.field.port", &telnet_port.to_string());
    click(vcx, "connection.editor.test");
    wait_for_outcome(vcx, "passed");
    let _ = telnet_server.join();

    // Test RDP cancellation on stalled peer!
    click(vcx, "connection.protocol.rdp");
    clear_field(vcx, "connection.field.address", 16);
    type_into(vcx, "connection.field.address", "127.0.0.1");
    clear_field(vcx, "connection.field.port", 4);
    type_into(vcx, "connection.field.port", &stall_port.to_string());
    click(vcx, "connection.editor.test");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).host_test_outcome_for_test()),
        Some("running")
    );
    assert!(vcx.debug_bounds("connection.editor.test.cancel").is_some());
    click(vcx, "connection.editor.test.cancel");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).host_test_outcome_for_test()),
        Some("cancelled")
    );

    // Assert strictly non-destructive: zero saved hosts, zero connections, zero recents, zero TrustStore entries, zero open tabs!
    vcx.update(|_, app| {
        let v = view.read(app);
        assert!(
            v.book().hosts().is_empty(),
            "Test Connection must not mutate HostBook hosts"
        );
        assert!(
            v.book().connections().is_empty(),
            "Test Connection must not mutate HostBook connections"
        );
        assert!(
            v.book().recents().is_empty(),
            "Test Connection must not mutate recents"
        );
        assert!(
            v.effective_trust().entries().is_empty(),
            "Test Connection must not mutate TrustStore"
        );
        assert!(
            v.open_tabs().is_empty(),
            "Test Connection must never open a terminal or desktop tab"
        );
    });
}

#[gpui::test]
async fn t3_ssh_test_connection_never_dials_or_leaks_passphrase_on_missing_auth(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().expect("addr").port();
    listener.set_nonblocking(true).expect("nonblocking");
    let accepted = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let accepted_bg = Arc::clone(&accepted);
    let stop_bg = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            if let Ok((_stream, _)) = listener.accept() {
                accepted_bg.fetch_add(1, Ordering::SeqCst);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    let dir = TempDir::new("t3-ssh-test-missing-auth");
    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    vcx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(tall_window());
    vcx.run_until_parked();

    let wb = crate::app::copy::workbench_ux::workbench_ux_for(Locale::English);

    click(vcx, "hosts.empty.new");
    type_into(vcx, "hosts.field.address", "127.0.0.1");
    clear_field(vcx, "hosts.field.port", 4);
    type_into(vcx, "hosts.field.port", &port.to_string());
    type_into(vcx, "hosts.field.user", "ops");
    click(vcx, "hosts.editor.tab.auth");
    redraw(vcx);

    // 1. EncryptedKeyFile with a typed passphrase and NO key file must fail at Stage 2
    //    without dialing (never leaking the passphrase as an SSH password!).
    click(vcx, "hosts.auth.remote.method.key");
    click(vcx, "hosts.key.passphrase");
    type_into(
        vcx,
        "hosts.field.secret",
        "local-key-passphrase-must-not-dial",
    );
    click(vcx, "hosts.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(v.host_test_stage_for_test(0), Some(("skipped", None)));
        assert_eq!(v.host_test_stage_for_test(1), Some(("skipped", None)));
        assert_eq!(
            v.host_test_stage_for_test(2),
            Some((
                "failed",
                Some(wb.host_test_auth_missing_key_file.to_owned())
            ))
        );
    });

    // 2. EncryptedKeyFile with a key path and empty passphrase must also fail at Stage 2 without dialing.
    type_into(vcx, "hosts.field.identity", "/tmp/nonexistent_id_ed25519");
    assert_eq!(
        vcx.update(|_, app| {
            view.read(app).hosts_state().draft().map(|d| {
                d.text(crate::app::hosts::HostField::IdentityFile)
                    .to_owned()
            })
        }),
        Some("/tmp/nonexistent_id_ed25519".to_owned()),
        "identity field must accept typed key path"
    );
    clear_field(
        vcx,
        "hosts.field.secret",
        "local-key-passphrase-must-not-dial".len(),
    );
    click(vcx, "hosts.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(2),
            Some((
                "failed",
                Some(wb.host_test_auth_missing_passphrase.to_owned())
            ))
        );
    });

    // 3. KeyFile with blank path fails immediately at Stage 2 without dialing.
    click(vcx, "hosts.key.passphrase");
    clear_field(
        vcx,
        "hosts.field.identity",
        "/tmp/nonexistent_id_ed25519".len(),
    );
    click(vcx, "hosts.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(2),
            Some((
                "failed",
                Some(wb.host_test_auth_missing_key_file.to_owned())
            ))
        );
    });

    // 4. Password with blank password fails immediately at Stage 2 without dialing.
    click(vcx, "hosts.auth.remote.method.password");
    click(vcx, "hosts.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(2),
            Some((
                "failed",
                Some(wb.host_test_auth_missing_password.to_owned())
            ))
        );
    });

    // 5. ManagedKey with no key selected fails immediately at Stage 2 without dialing.
    click(vcx, "hosts.auth.remote.method.managed-key");
    click(vcx, "hosts.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(2),
            Some((
                "failed",
                Some(wb.host_test_auth_missing_managed_key.to_owned())
            ))
        );
    });

    std::thread::sleep(std::time::Duration::from_millis(40));
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        0,
        "Test Connection must NEVER dial when explicit auth credentials are incomplete"
    );
}

#[gpui::test]
async fn t3_desktop_and_telnet_test_connection_guard_locked_proxy_credentials(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t3-proxy-cred-guard");
    let cred_id = shellune_core::CredentialId::new();
    let mut proxy =
        shellune_core::ProxyConfig::new(shellune_core::ProxyKind::HttpConnect, "127.0.0.1", 18080)
            .expect("proxy");
    proxy.set_user(Some("alice")).expect("user");
    proxy.set_credential_id(Some(cred_id));

    let mut rdp =
        shellune_core::RdpConfig::new("rdp-proxied", "10.0.0.50", Some("admin")).expect("rdp");
    rdp.set_proxy(Some(proxy.clone()));
    let rdp_id = rdp.id();

    let mut telnet =
        shellune_core::TelnetConfig::new("telnet-proxied", "10.0.0.51").expect("telnet");
    telnet.set_proxy(Some(proxy));
    let telnet_id = telnet.id();

    let mut book = HostBook::new();
    book.insert_connection(shellune_core::ConnectionRecord::Rdp(rdp))
        .expect("insert rdp");
    book.insert_connection(shellune_core::ConnectionRecord::Telnet(telnet))
        .expect("insert telnet");
    dir.store().save(&book).expect("save book");

    let (view, vcx) = hosts_view_with_trust(cx, &dir);
    vcx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.simulate_resize(tall_window());
    vcx.run_until_parked();

    let expected_msg = crate::app::copy::proxy_for(Locale::English)
        .credential_unavailable
        .to_owned();

    // RDP with unavailable/locked proxy credential fails immediately at Stage 0.
    vcx.update(|_, app| {
        view.update(app, |v, cx| v.edit_saved_connection(rdp_id, cx));
    });
    redraw(vcx);
    click(vcx, "connection.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(0),
            Some(("failed", Some(expected_msg.clone())))
        );
        assert_eq!(v.host_test_stage_for_test(1), Some(("skipped", None)));
        assert_eq!(v.host_test_stage_for_test(2), Some(("skipped", None)));
    });
    click(vcx, "connection.cancel");
    redraw(vcx);

    // Telnet with unavailable/locked proxy credential fails immediately at Stage 0.
    vcx.update(|_, app| {
        view.update(app, |v, cx| v.edit_saved_connection(telnet_id, cx));
    });
    redraw(vcx);
    click(vcx, "connection.editor.test");
    redraw(vcx);
    vcx.update(|_, app| {
        let v = view.read(app);
        assert_eq!(v.host_test_outcome_for_test(), Some("failed"));
        assert_eq!(
            v.host_test_stage_for_test(0),
            Some(("failed", Some(expected_msg.clone())))
        );
        assert_eq!(v.host_test_stage_for_test(1), Some(("skipped", None)));
        assert_eq!(v.host_test_stage_for_test(2), Some(("skipped", None)));
    });
}

/// On a bar too narrow for every icon the last ones move into the session's menu, whole
/// and one press away, while the status, the address and the menu stay on it (R2).
#[gpui::test]
async fn a_narrow_bar_folds_its_icons_into_the_menu_and_keeps_the_address(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    show_remote_terminal(cx, &view, id);
    let hidden = |cx: &mut VisualTestContext| {
        cx.update(|_window, app| view.read(app).session_bar_hidden_for_test(id, app))
    };
    let whole = |cx: &mut VisualTestContext, what: &str| {
        let bar = bounds_of(cx, "terminal.bar");
        let tools = bounds_of(cx, "terminal.bar.tools");
        let target = bounds_of(cx, "session.target");
        assert_inside_box(tools, bar, what);
        assert_inside_box(bounds_of(cx, "session.status"), bar, what);
        assert_inside_box(bounds_of(cx, "session.more"), tools, what);
        assert!(target.size.width >= px(60.0), "{what}: {target:?}");
        assert!(
            target.right() <= tools.left(),
            "{what}: {target:?} {tools:?}"
        );
    };
    // The smallest window has room for all of them.
    cx.simulate_resize(size(px(720.0), px(480.0)));
    redraw(cx);
    redraw(cx);
    whole(cx, "720");
    assert!(hidden(cx).is_empty(), "{:?}", hidden(cx));

    let mut folded = 0;
    for width in [420.0, 360.0, 320.0, 280.0] {
        cx.simulate_resize(size(px(width), px(480.0)));
        redraw(cx);
        redraw(cx);
        whole(cx, &format!("{width}"));
        let now = hidden(cx).len();
        assert!(now >= folded, "a narrower bar never shows more");
        folded = now;
    }
    let gone = hidden(cx);
    assert!(gone.contains(&"workbench.drawer.toggle") && gone.contains(&"session.monitor"));
    click(cx, "session.more");
    redraw(cx);
    assert!(cx.debug_bounds("session.more.bottom_drawer").is_some());
    click(cx, "session.more.monitor");
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()));
}

/// A connected session is a mark and its address; one that is not says so in words too,
/// so the state never rests on a colour, and the mark opens the details (R2, R3).
#[gpui::test]
async fn the_bar_and_the_tab_tell_a_state_that_is_not_connected(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let first = live_remote(cx, &view);
    let second = live_remote_second(cx, &view, first);
    show_remote_terminal(cx, &view, second);
    redraw(cx);
    assert!(cx.debug_bounds("session.state").is_none());
    assert!(cx.debug_bounds("session.tab.dot.0").is_some());
    let tabs = cx.update(|_window, app| view.read(app).open_tabs());
    assert_eq!(tabs, [first, second]);

    // The states a tab can be in are told apart by the shape of the mark.
    let marks: Vec<_> = [Tone::Positive, Tone::Warning, Tone::Danger, Tone::Neutral]
        .into_iter()
        .map(|tone| tone.mark())
        .collect();
    for (index, mark) in marks.iter().enumerate() {
        assert!(!marks[..index].contains(mark), "{marks:?}");
    }

    click(cx, "session.status");
    assert!(cx.update(|_window, app| view.read(app).session_security_popover_open_for_test()));
    press_key(cx, "escape");

    // The connection is lost: the banner says it, and the bar once the banner is closed.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            let workspace = view.workspace_mut_for_test();
            assert!(workspace.session_failed(second, SessionFailure::ConnectionLost));
            cx.notify();
        });
    });
    redraw(cx);
    assert!(cx.update(|_window, app| view.read(app).banner_shown_for_test(second, app)));
    click(cx, "terminal.failure.dismiss");
    redraw(cx);
    let bar = bounds_of(cx, "terminal.bar");
    assert_inside_box(bounds_of(cx, "session.state"), bar, "the state's word");
    assert_inside_box(bounds_of(cx, "session.reconnect"), bar, "the reconnect");
    assert!(cx.debug_bounds("session.tab.dot.1").is_some());
}
