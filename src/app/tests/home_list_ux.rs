//! The hosts page as a borderless list that one press connects from (R4).

use super::*;

use gpui::{MouseDownEvent, MouseUpEvent};

const NONE: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};

fn shift() -> Modifiers {
    Modifiers::shift()
}

/// A press and its release at the centre of `selector`, as the `count`-th of a run.
fn press_as(cx: &mut VisualTestContext, selector: &str, count: usize, keys: Modifiers) {
    let at = bounds_of(cx, selector).center();
    press_at(cx, at, at, count, (keys, keys));
}

fn press_at(
    cx: &mut VisualTestContext,
    from: gpui::Point<Pixels>,
    to: gpui::Point<Pixels>,
    count: usize,
    (down, up): (Modifiers, Modifiers),
) {
    cx.simulate_mouse_move(from, None, down);
    cx.simulate_event(MouseDownEvent {
        position: from,
        modifiers: down,
        button: MouseButton::Left,
        click_count: count,
        first_mouse: false,
    });
    cx.run_until_parked();
    if from != to {
        cx.simulate_mouse_move(to, Some(MouseButton::Left), down);
    }
    cx.simulate_event(MouseUpEvent {
        position: to,
        modifiers: up,
        button: MouseButton::Left,
        click_count: count,
    });
    cx.run_until_parked();
}

fn double_press(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds_of(cx, selector).center();
    for count in 1..=2 {
        press_at(cx, at, at, count, (NONE, NONE));
    }
}

fn picked(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, app| view.read(app).hosts_state().selected_count())
}

/// Whether a connection was asked for: its form is up or a session exists.
fn dialled(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_, app| {
        let view = view.read(app);
        view.remote_state().is_some()
            || !view.open_tabs().is_empty()
            || view.workspace().destination() != Destination::Hosts
    })
}

fn listed<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    count: usize,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let dir = TempDir::new(name);
    seed_many(&dir.store(), count);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    std::mem::forget(dir);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    (view, cx)
}

#[gpui::test]
async fn one_press_connects_and_the_rest_of_a_double_press_is_spent(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    click(cx, "nav.hosts");
    double_press(cx, "hosts.row.0");
    assert!(
        cx.debug_bounds("remote.panel").is_some() && dialled(&view, cx),
        "the first press opened the form and the second did not close it"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // One live session: a press returns to it, and a double press returns once.
    let first = live_remote(cx, &view);
    click(cx, "nav.hosts");
    double_press(cx, "hosts.row.0");
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), vec![first]);
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);

    // Two: the person chooses. The picker opens under the pointer, over a backdrop that
    // closes it, and the second half of the double press must reach neither.
    let second = live_remote_second(cx, &view, first);
    click(cx, "nav.hosts");
    double_press(cx, "hosts.row.0");
    assert_eq!(destination_of(&view, cx), Destination::Hosts);
    assert!(
        cx.update(|_, app| view.read(app).hosts_state().session_choice.is_some()),
        "the choice is still asked"
    );
    // The next press is a new one and is not swallowed.
    click(cx, "hosts.session.1");
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(second)
    );
}

#[gpui::test]
async fn a_press_only_picks_while_picking_or_with_a_modifier(cx: &mut TestAppContext) {
    let (view, cx) = listed(cx, "home-press-picks", 24);

    let fourth = cx.update(|_, app| view.read(app).connectable_host_rows()[3].1);

    // Ctrl, Cmd and Shift each pick without connecting, also when the key is let go
    // before the button or pressed after it.
    let command = Modifiers {
        platform: true,
        ..NONE
    };
    for keys in [Modifiers::control(), command, shift()] {
        for held in [(keys, keys), (keys, NONE), (NONE, keys)] {
            let at = bounds_of(cx, "hosts.row.3").center();
            cx.update(|_, app| view.update(app, |view, cx| view.point_at_host(fourth, cx)));
            press_at(cx, at, at, 1, held);
            assert_eq!(picked(&view, cx), 1, "{held:?}");
            assert!(!dialled(&view, cx), "{held:?}");
            click(cx, "hosts.select.none");
        }
    }

    // The box, and the edge of the tile it is drawn in, start a selection.
    click(cx, "hosts.select.0");
    let tile = bounds_of(cx, "hosts.leading.1");
    let edge = tile.origin + point(px(1.0), px(1.0));
    press_at(cx, edge, edge, 1, (NONE, NONE));
    assert_eq!(picked(&view, cx), 2);

    // Now a plain press picks and drops, and never connects.
    click(cx, "hosts.row.4");
    assert_eq!(picked(&view, cx), 3);
    click(cx, "hosts.row.4");
    click(cx, "hosts.row.1");
    assert_eq!(picked(&view, cx), 1);
    // Dropping the last pick with a double press leaves nothing picked; its second half
    // must not count as the first plain press after it.
    double_press(cx, "hosts.row.0");
    assert_eq!(picked(&view, cx), 0);
    assert!(!dialled(&view, cx));

    // Shift takes everything from the row the cursor is on.
    press_as(cx, "hosts.row.2", 1, Modifiers::control());
    press_as(cx, "hosts.row.6", 1, shift());
    assert_eq!(picked(&view, cx), 5);
    assert!(!dialled(&view, cx));

    click(cx, "hosts.select.none");
    click(cx, "hosts.row.2");
    assert!(dialled(&view, cx), "with nothing picked a press connects");
}

#[gpui::test]
async fn a_rows_commands_a_right_press_and_a_drag_never_connect(cx: &mut TestAppContext) {
    let (view, cx) = listed(cx, "home-press-commands", 24);
    let first = cx.update(|_, app| view.read(app).book().hosts()[0].id());

    for favorite in [true, false] {
        click(cx, "hosts.favorite.0");
        assert_eq!(
            cx.update(|_, app| view.read(app).book().is_favorite(first)),
            favorite
        );
        assert!(!dialled(&view, cx));
    }
    // The gap between two commands belongs to them, not to the row.
    let (edit, more) = (bounds_of(cx, "hosts.edit.0"), bounds_of(cx, "hosts.more.0"));
    let gap = point((edit.right() + more.left()) / 2.0, edit.center().y);
    press_at(cx, gap, gap, 1, (NONE, NONE));
    assert!(!dialled(&view, cx));

    click(cx, "hosts.edit.0");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().draft().unwrap().editing()),
        Some(first)
    );
    click(cx, "hosts.cancel");
    assert!(!dialled(&view, cx));

    click(cx, "hosts.more.0");
    assert!(cx.update(|_, app| view.read(app).host_menu_open()));
    // Whatever a row hides is in its menu.
    for entry in ["host.menu.favorite", "host.menu.edit", "host.menu.connect"] {
        assert!(cx.debug_bounds(entry).is_some(), "{entry}");
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    right_click(cx, "hosts.row.0");
    assert!(cx.update(|_, app| view.read(app).host_menu_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!dialled(&view, cx));

    // A drag that ends on the row it began on, and one that ends on another.
    let row = bounds_of(cx, "hosts.row.0");
    let from = row.center();
    let below = bounds_of(cx, "hosts.row.3").center();
    for to in [from + point(px(60.0), px(0.0)), below] {
        press_at(cx, from, to, 1, (NONE, NONE));
        assert!(!dialled(&view, cx), "dragged to {to:?}");
    }
    // A hand that shakes by a pixel still means the press.
    press_at(cx, from, from + point(px(1.0), px(1.0)), 1, (NONE, NONE));
    assert!(dialled(&view, cx));
}

#[gpui::test]
async fn enter_opens_the_cursors_row_once_and_tab_reaches_its_commands(cx: &mut TestAppContext) {
    let (view, cx) = listed(cx, "home-keys", 24);
    let ids: Vec<HostId> = cx.update(|_, app| {
        view.read(app)
            .connectable_host_rows()
            .into_iter()
            .map(|(_, id)| id)
            .collect()
    });
    hover(cx, "hosts.search");
    assert!(cx.debug_bounds("hosts.actions.1.hidden").is_some());

    click(cx, "hosts.search");
    cx.simulate_keystrokes("down down");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.actions.1.shown").is_some(),
        "the commands of the cursor's row show"
    );
    assert!(cx.debug_bounds("hosts.actions.2.hidden").is_some());

    // The list, then the star, the pencil and the menu; the funnel after them.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let focus_row = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                let page = view.destination_focus(Destination::Hosts).clone();
                window.focus(&page);
                view.point_at_host(ids[1], cx);
            })
        });
        cx.run_until_parked();
    };
    focus_row(cx);
    press_key(cx, "tab");
    tap(cx, "enter");
    assert!(
        cx.update(|_, app| view.read(app).book().is_favorite(ids[1])),
        "Enter on the star marks the host"
    );
    assert!(!dialled(&view, cx), "and does not open its row");
    press_key(cx, "tab");
    tap(cx, "space");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().draft().unwrap().editing()),
        Some(ids[1])
    );
    assert_eq!(picked(&view, cx), 0, "Space on a command picks nothing");
    click(cx, "hosts.cancel");
    focus_row(cx);
    cx.simulate_keystrokes("tab tab tab");
    tap(cx, "enter");
    assert!(cx.update(|_, app| view.read(app).host_menu_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // An arrow leaves the commands for the next row.
    press_key(cx, "down");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_cursor()),
        Some(ids[2])
    );
    assert!(!dialled(&view, cx));

    // A key held down opens nothing by itself, and a pressed one opens the row.
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
    });
    cx.run_until_parked();
    assert!(!dialled(&view, cx));
    press_key(cx, "enter");
    assert!(dialled(&view, cx));
}

#[gpui::test]
async fn the_list_is_the_default_and_a_chosen_card_view_survives_a_restart(
    cx: &mut TestAppContext,
) {
    use shellune_storage::Preferences;
    let saved_as = |layout: Option<&str>| Preferences {
        host_layout: layout.map(str::to_owned),
        ..Preferences::default()
    };
    let (view, cx) = listed(cx, "home-layout", 24);
    let grid = |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).hosts_grid_columns());
    let restart = |cx: &mut VisualTestContext, saved: Preferences| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.use_saved_preferences_for_test(&saved, cx)
            })
        });
        cx.run_until_parked();
    };
    let now = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).current_preferences_for_test())
    };
    assert_eq!(grid(cx), None, "a first start shows rows");
    for layout in [None, Some("list"), Some("mosaic")] {
        restart(cx, saved_as(layout));
        assert_eq!(grid(cx), None, "{layout:?}");
        assert_eq!(now(cx).host_layout.as_deref(), Some("list"));
    }

    click(cx, "hosts.layout");
    assert!(grid(cx).is_some());
    let written = now(cx);
    assert_eq!(written.host_layout.as_deref(), Some("grid"));
    // The words on disk, read back by a new start, over a window that shows rows.
    let dir = TempDir::new("home-layout-file");
    let file = shellune_storage::PreferencesStore::at(dir.path());
    file.save(&written).expect("the preferences are written");
    restart(cx, saved_as(None));
    assert_eq!(grid(cx), None);
    restart(cx, file.load());
    assert!(grid(cx).is_some(), "the cards are remembered");
    redraw(cx);
    assert_eq!(
        now(cx).host_layout.as_deref(),
        Some("grid"),
        "and drawing a frame does not take the choice back"
    );
}

#[gpui::test]
async fn a_row_says_only_who_the_host_is_and_when_it_was_used(cx: &mut TestAppContext) {
    let dir = TempDir::new("home-row-facts");
    let mut book = seed(
        &dir.store(),
        vec![
            stored_host("web", "192.0.2.1", 22, "ops", Some("Prod")),
            stored_host("db", "192.0.2.2", 22, "ops", Some("Prod")),
        ],
    );
    let ids: Vec<HostId> = book.hosts().iter().map(|host| host.id()).collect();
    book.record_connection(ids[0], 1_700_000_000).unwrap();
    book.toggle_favorite(ids[1]).unwrap();
    dir.store().save(&book).unwrap();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    hover(cx, "hosts.search");
    assert!(cx.debug_bounds("hosts.last.0").is_some());
    for absent in [
        "hosts.protocol.0",
        "hosts.tag.0",
        "hosts.connect.0",
        "header.count",
        "home.more",
    ] {
        assert!(cx.debug_bounds(absent).is_none(), "{absent}");
    }
    // The favourite's star stands outside the part that hides.
    let star = bounds_of(cx, "hosts.favorite.1");
    let hidden = bounds_of(cx, "hosts.actions.1.hidden");
    assert!(star.right() <= hidden.left());
    let plain = bounds_of(cx, "hosts.favorite.0");
    assert!(
        (plain.left() - star.left()).abs() < px(0.5),
        "every star has one column"
    );

    // Another protocol is named, and so are the groups once there are two.
    let mut switch = shellune_core::TelnetConfig::new("switch", "192.0.2.3").unwrap();
    switch.set_group_path(Some(GroupPath::parse("Lab").unwrap()));
    book.insert_connection(shellune_core::ConnectionRecord::Telnet(switch))
        .unwrap();
    dir.store().save(&book).unwrap();
    drop(view);
    let app = &mut cx.cx.clone();
    let (_view, cx) = hosts_view_with_trust(app, &dir);
    for shown in [
        "hosts.connection.protocol.0",
        "hosts.tag.0",
        "hosts.connection.tag.0",
    ] {
        assert!(cx.debug_bounds(shown).is_some(), "{shown}");
    }
    assert!(cx.debug_bounds("hosts.protocol.0").is_none());
}

/// How many rows are wholly inside the list's own viewport.
fn whole_rows(cx: &mut VisualTestContext) -> usize {
    let list = bounds_of(cx, "hosts.rows");
    (0..60)
        .filter(|row| {
            cx.debug_bounds(Box::leak(format!("hosts.row.{row}").into_boxed_str()))
                .is_some_and(|row| {
                    row.top() >= list.top() - px(0.5) && row.bottom() <= list.bottom() + px(0.5)
                })
        })
        .count()
}

#[gpui::test]
async fn the_design_window_shows_more_than_ten_hosts(app: &mut TestAppContext) {
    for count in [24, 5_000] {
        let dir = TempDir::new("home-density");
        seed_many(&dir.store(), count);
        for locale in [Locale::English, Locale::Chinese] {
            let (view, cx) = hosts_view_at(app, dir.store(), design_window());
            cx.update(|_, app| {
                view.update(app, |view, cx| view.set_capture_locale(locale, cx));
            });
            cx.run_until_parked();
            redraw(cx);
            let shown = whole_rows(cx);
            assert_eq!(shown, 12, "{count} hosts, {locale:?}");
            // The narrow window keeps the rows whole and their commands apart.
            let small = size(px(720.0), px(480.0));
            cx.simulate_resize(small);
            cx.run_until_parked();
            redraw(cx);
            for part in ["hosts.identity.0", "hosts.favorite.0", "hosts.more.0"] {
                assert_fits_inside(bounds_of(cx, part), small, part);
            }
            assert!(
                bounds_of(cx, "hosts.identity.0").right()
                    <= bounds_of(cx, "hosts.favorite.0").left()
            );
        }
        close_test_windows(app);
    }
}

#[gpui::test]
async fn importing_syncing_and_restoring_are_one_menu_or_one_press_away(app: &mut TestAppContext) {
    // With hosts: under the toolbar's "⋯", which fits the smallest window by scrolling.
    let dir = TempDir::new("home-more-entries");
    seed_many(&dir.store(), 3);
    let (_view, cx) = hosts_view_at(app, dir.store(), design_window());
    assert!(cx.debug_bounds("home.more").is_none());
    click(cx, "hosts.more");
    for entry in [
        "hosts.more.quick",
        "hosts.import",
        "hosts.more.clients",
        "hosts.more.pull",
        "hosts.more.restore",
    ] {
        assert_fits_inside(bounds_of(cx, entry), design_window(), entry);
    }
    click(cx, "hosts.more.clients");
    assert!(cx.debug_bounds("hosts.import.dialog").is_some());
    close_test_windows(app);

    // Without: a plain list under the one primary action.
    let empty = TempDir::new("home-welcome-list");
    for window in [design_window(), size(px(720.0), px(480.0))] {
        let (_view, cx) = hosts_view_at(app, empty.store(), window);
        let ways = [
            "hosts.empty.quick",
            "hosts.import.open",
            "hosts.empty.clients",
            "hosts.empty.pull",
            "hosts.empty.local",
            "hosts.empty.restore",
        ];
        let mut above = bounds_of(cx, "hosts.empty.new");
        for way in ways {
            let row = bounds_of(cx, way);
            assert!(
                row.top() >= above.bottom() - px(0.5),
                "{way} at {window:?}: {row:?} under {above:?}"
            );
            above = row;
        }
        scroll_wholly_into_view(cx, "hosts.empty.scroll", "hosts.empty.restore");
    }
}
