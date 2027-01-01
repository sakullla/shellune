//! The home list: what one press does, and what it must never do.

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

    // While picking, only the row with the cursor has commands beside its box.
    let at = |cx: &mut VisualTestContext, row: usize| {
        let edit = format!("hosts.edit.{row}");
        cx.debug_bounds(Box::leak(edit.into_boxed_str())).is_some()
    };
    let cursor = cx.update(|_, app| {
        let view = view.read(app);
        let rows = view.connectable_host_rows();
        rows.iter()
            .position(|(_, id)| Some(*id) == view.hosts_cursor())
    });
    for row in 0..6 {
        assert_eq!(at(cx, row), Some(row) == cursor, "row {row}");
    }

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
            favorite,
            "the star, wanted {favorite}"
        );
        assert!(!dialled(&view, cx), "the star, wanted {favorite}");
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

    // While that attempt is on its way another press returns to it; only the menu's
    // Connect starts a second one.
    let dialling = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.update(app, |view, cx| view.script_remote_attempt(vec![], cx)));
        cx.run_until_parked();
        cx.update(|_, app| view.read(app).open_tabs())
    };
    let tabs = dialling(cx);
    assert_eq!(tabs.len(), 1);
    click(cx, "nav.hosts");
    press_at(cx, from, from, 1, (NONE, NONE));
    redraw(cx);
    assert_eq!(destination_of(&view, cx), Destination::LocalShells);
    assert_eq!(cx.update(|_, app| view.read(app).open_tabs()), tabs);
    assert_eq!(
        cx.update(|_, app| view.read(app).active_session()),
        Some(tabs[0])
    );
    click(cx, "nav.hosts");
    click(cx, "hosts.more.0");
    click(cx, "host.menu.connect");
    assert_eq!(dialling(cx).len(), 2, "the menu always opens another");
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
    press_key(cx, "tab");
    press_key(cx, "right");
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
    press_key(cx, "right");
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

/// How many hosts share the first line of the list, and that the lines fill the page: the
/// first card starts under the title and the last one ends with the search.
fn columns(cx: &mut VisualTestContext, label: &str) -> usize {
    let first = bounds_of(cx, "hosts.row.0");
    let mut count = 1;
    let mut last = first;
    while let Some(next) = cx
        .debug_bounds(Box::leak(format!("hosts.row.{count}").into_boxed_str()))
        .filter(|next| next.top() == first.top())
    {
        assert!(next.left() > last.right(), "{label}: a gap between hosts");
        assert!(
            (next.size.width - first.size.width).abs() <= px(1.0),
            "{label}: one width"
        );
        last = next;
        count += 1;
    }
    let title = bounds_of(cx, "header.title");
    let end = bounds_of(cx, "hosts.filter");
    assert!((first.left() - title.left()).abs() <= px(1.0), "{label}");
    assert!((last.right() - end.right()).abs() <= px(1.0), "{label}");
    count
}

#[gpui::test]
async fn hosts_fill_the_page_in_columns_the_arrows_walk_and_only_visible_lines_are_built(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("home-columns");
    seed_many(&dir.store(), 5000);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
        });
    });
    redraw(cx);

    // Default mode is the centered minimalist 1-column list at every viewport width (R2).
    for window in [
        (720.0, 480.0),
        (1120.0, 720.0),
        (1536.0, 864.0),
        (2560.0, 1440.0),
    ] {
        cx.simulate_resize(size(px(window.0), px(window.1)));
        redraw(cx);
        assert_eq!(columns(cx, &format!("list {window:?}")), 1, "{window:?}");
    }
    let wide_row = bounds_of(cx, "hosts.row.0");
    assert!(
        wide_row.size.width <= px(crate::app::components::PAGE_LIST_MAX_WIDTH + 1.0),
        "default list stays capped to centered reading width on 4K: {wide_row:?}"
    );
    // Only visible lines of 5000 hosts are built.
    let drawn = cx.update(|_, app| view.read(app).hosts_rows_drawn_for_test());
    assert!((5..=35).contains(&drawn), "{drawn} lines of 5000 hosts");

    // Switching to optional spacious 2–3 column grid via the Home "…" menu persists locally (R2).
    click(cx, "hosts.more");
    click(cx, "hosts.more.view.grid");
    assert!(cx.update(|_, app| view.read(app).hosts_grid_mode()));
    let saved_prefs = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert_eq!(saved_prefs.hosts_view_mode(), "grid");

    for (window, wanted) in [
        ((720.0, 480.0), 1),
        ((1280.0, 720.0), 2),
        ((1920.0, 1080.0), 3),
        ((2560.0, 1440.0), 3),
    ] {
        cx.simulate_resize(size(px(window.0), px(window.1)));
        redraw(cx);
        assert_eq!(
            columns(cx, &format!("grid {window:?}")),
            wanted,
            "{window:?}"
        );
    }

    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    redraw(cx);
    let ids: Vec<HostId> = cx.update(|_, app| {
        let rows = view.read(app).connectable_host_rows();
        rows.into_iter().map(|(_, id)| id).collect()
    });
    let point_at = |cx: &mut VisualTestContext, place: usize| {
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                window.focus(&view.destination_focus(Destination::Hosts).clone());
                view.point_at_host(ids[place], cx);
            })
        });
        cx.run_until_parked();
    };
    let place = |cx: &mut VisualTestContext| {
        let cursor = cx.update(|_, app| view.read(app).hosts_cursor())?;
        ids.iter().position(|id| *id == cursor)
    };
    // 5000 hosts in lines of three: the last line holds 4998 and 4999.
    for (from, key, to) in [
        (0, "right", 1),
        (2, "right", 3),
        (3, "left", 2),
        (0, "left", 0),
        (1, "down", 4),
        (4, "up", 1),
        (1, "up", 1),
        (4997, "down", 4999),
        (4999, "down", 4999),
        (4999, "right", 4999),
        (4999, "up", 4996),
    ] {
        point_at(cx, from);
        press_key(cx, key);
        assert_eq!(place(cx), Some(to), "{key} from {from}");
        let row = Box::leak(format!("hosts.row.{to}").into_boxed_str());
        assert_inside_bounds(bounds_of(cx, row), bounds_of(cx, "hosts.panel"), row);
    }

    // The keyboard's menu opens at its host, in whichever column that is.
    for to in [4996, 1] {
        point_at(cx, to);
        press_key(cx, "left");
        press_key(cx, "right");
        let row = bounds_of(cx, Box::leak(format!("hosts.row.{to}").into_boxed_str()));
        press_key(cx, "shift-f10");
        let menu = bounds_of(cx, "host.menu.connect");
        assert!(
            menu.left() >= row.left() && menu.left() < row.right(),
            "{to}: {menu:?} for {row:?}"
        );
        press_key(cx, "escape");
    }

    // Shift takes the hosts between the two in reading order, not a rectangle.
    point_at(cx, 1);
    press_as(cx, "hosts.row.6", 1, shift());
    assert_eq!(picked(&view, cx), 6);
    let chosen = cx.update(|_, app| view.read(app).hosts_state().selected().ids());
    assert!(ids[1..=6].iter().all(|id| chosen.contains(id)));
    click(cx, "hosts.select.none");

    // A typed address has a line of its own above the hosts, and Up goes back to it from
    // any column of the first line.
    let same = cx.update(|_, app| {
        let host = &view.read(app).book().hosts()[0];
        format!("{}@{}", host.user(), host.address())
    });
    cx.update(|_, app| view.update(app, |view, cx| view.search_hosts(&same, cx)));
    cx.run_until_parked();
    let direct = bounds_of(cx, "hosts.direct");
    let (first, second) = (bounds_of(cx, "hosts.row.0"), bounds_of(cx, "hosts.row.1"));
    assert_eq!(first.top(), second.top());
    assert!(direct.right() > second.right() && direct.bottom() < first.top());
    click(cx, "hosts.search");
    press_key(cx, "tab");
    press_key(cx, "right");
    let cursor = cx.update(|_, app| view.read(app).hosts_cursor());
    assert!(cursor.is_some());
    press_key(cx, "up");
    assert_eq!(place(cx), None, "the address is what Enter means again");
    assert!(!dialled(&view, cx));

    // Switch back to default List view and verify persistence.
    cx.update(|_, app| view.update(app, |view, cx| view.search_hosts("", cx)));
    click(cx, "hosts.more");
    click(cx, "hosts.more.view.list");
    assert!(!cx.update(|_, app| view.read(app).hosts_grid_mode()));
    assert_eq!(
        shellune_storage::PreferencesStore::at(dir.path())
            .load()
            .hosts_view_mode(),
        "list"
    );

    // From the search the arrows reach every host of a single line: Left and Right are the
    // caret's there.
    cx.update(|_, app| view.update(app, |view, cx| view.search_hosts("node-000", cx)));
    cx.run_until_parked();
    let found: Vec<HostId> = cx.update(|_, app| {
        let rows = view.read(app).connectable_host_rows();
        rows.into_iter().map(|(_, id)| id).collect()
    });
    click(cx, "hosts.search");
    press_key(cx, "end");
    let cursor = |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).hosts_cursor());
    press_key(cx, "left");
    assert_eq!(cursor(cx), None);
    for _ in 0..found.len() {
        press_key(cx, "down");
    }
    assert_eq!(cursor(cx), found.last().copied());
    std::mem::forget(dir);
}

/// A preferences file that asks for the removed card view opens as the list with every
/// other choice kept, and a row says no more than who the host is and when it was reached.
#[gpui::test]
async fn an_old_card_view_file_opens_a_quiet_list_that_says_why_a_search_found_a_row(
    cx: &mut TestAppContext,
) {
    let mut opened = None;
    for layout in ["grid", "list", "mosaic"] {
        let dir = TempDir::new("home-old-layout");
        let mut hosts = crate::app::hosts::deterministic_hosts(12);
        hosts[2]
            .set_tags(["Billing"])
            .expect("a tag the host accepts");
        for host in &mut hosts[8..] {
            host.set_identity_file(Some("/nowhere/shellune-missing-key"));
        }
        seed(&dir.store(), hosts);
        let store = shellune_storage::PreferencesStore::at(dir.path());
        let kept = shellune_storage::Preferences {
            language: Some("zh".to_owned()),
            theme: Some("light".to_owned()),
            text_size: Some(115),
            ..Default::default()
        };
        store.save(&kept).expect("the preferences are written");
        let text = std::fs::read_to_string(store.path()).expect("the file reads");
        let old = text.replacen('{', &format!("{{\"host_layout\": \"{layout}\","), 1);
        std::fs::write(store.path(), old).expect("the old file is written");
        let (read, problem) = store.load_reported();
        assert!(problem.is_none(), "{layout}");
        assert_eq!(read, kept, "{layout}");
        opened = Some((dir, read));
    }

    let (dir, saved) = opened.expect("a file was read");
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&saved, cx);
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        let view = view.read(app);
        assert_eq!(view.workspace().locale(), Locale::Chinese);
        assert_eq!(view.theme_choice(), theme::ThemeChoice::Light);
        assert_eq!(view.workspace().zoom(), theme::Zoom::Comfortable);
    });
    hover(cx, "header.title");
    assert!(cx.debug_bounds("hosts.layout").is_none());
    let (first, second) = (bounds_of(cx, "hosts.row.0"), bounds_of(cx, "hosts.row.1"));
    assert!(
        first.bottom() <= second.top() && (first.left() - second.left()).abs() <= px(1.0),
        "default mode renders a vertical minimalist list: {first:?} vs {second:?}"
    );
    assert!(cx.debug_bounds("hosts.actions.0.hidden").is_some());
    assert!(cx.debug_bounds("header.count").is_none(), "nothing narrows");
    // Under the pointer the commands lie over the end of the text, which stays in place.
    let name = bounds_of(cx, "hosts.name.0");
    hover(cx, "hosts.row.0");
    assert_eq!(bounds_of(cx, "hosts.name.0"), name);
    assert_inside_bounds(bounds_of(cx, "hosts.more.0"), first, "the commands");
    hover(cx, "header.title");

    // The title stands at one place on the list and in the vault.
    let title = bounds_of(cx, "header.title").origin;
    click(cx, "hosts.view.vault");
    assert_eq!(bounds_of(cx, "header.title").origin, title);
    click(cx, "hosts.view.all");

    // R5: Group default configuration modal, persistence (v2), >8 jump picker,
    // host dialog auth/proxy/proxy_command inheritance, jump loop rejection,
    // main-path tab accent, palette jump count, and MCP preflight resolution.
    let prod = shellune_core::GroupPath::parse("Prod").expect("group path");
    // Host index 9 (`node-0010`, 10th host) is ungrouped and past the old `.take(8)` cap.
    let hop_10 = cx.update(|_, app| {
        view.read(app)
            .book()
            .hosts()
            .get(9)
            .cloned()
            .expect("at least 10 deterministic hosts")
    });
    let hop_10_name = hop_10.name().to_owned();
    let hop_10_id = hop_10.id();
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.open_group_defaults_dialog(prod.clone(), window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("group.defaults.body").is_some());
    click(cx, "group.defaults.user");
    cx.simulate_input("ops");
    // Configure group default auth (Agent) to test inherit_auth defaulting & collapse.
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.auth.Agent",
    );
    click(cx, "group.defaults.auth.Agent");
    // P1 regression: jump host picker exposes 9th+ host without `.take(8)` truncation
    // and supports keyword filtering to pick the 10th host (`hop_10`).
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.jump.search",
    );
    click(cx, "group.defaults.jump.search");
    cx.simulate_input(&hop_10_name);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group.defaults.jump.add.0").is_some(),
        "10th host is reachable in group defaults jump picker via search"
    );
    click(cx, "group.defaults.jump.add.0");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group.defaults.jump.hop.0").is_some(),
        "10th host added to group default jump chain"
    );
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.proxy_command",
    );
    click(cx, "group.defaults.proxy_command");
    cx.simulate_input("ssh -W %h:%p gw.internal");
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.profile.strict_pq",
    );
    click(cx, "group.defaults.profile.strict_pq");
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.reconnect.enabled",
    );
    click(cx, "group.defaults.reconnect.enabled");
    scroll_wholly_into_view(
        cx,
        "group.defaults.dialog.body",
        "group.defaults.accent.Teal",
    );
    click(cx, "group.defaults.accent.Teal");
    click(cx, "group.defaults.save");
    cx.run_until_parked();
    assert!(cx.debug_bounds("group.defaults.body").is_none());
    let reloaded_groups = shellune_storage::GroupStore::at(dir.path())
        .load()
        .expect("saved group defaults");
    assert_eq!(reloaded_groups.effective_version(), 2);
    assert_eq!(
        reloaded_groups
            .defaults_for(&prod)
            .and_then(shellune_core::GroupDefaults::user),
        Some("ops")
    );
    assert_eq!(
        reloaded_groups
            .defaults_for(&prod)
            .and_then(shellune_core::GroupDefaults::jumps),
        Some(&[hop_10_id][..])
    );

    // Opening a new host inside `Prod` defaults `inherit_auth = true`, collapses explicit
    // auth inputs, shows inherited user & ProxyCommand provenance, and preserves
    // `host.auth() == None` on save.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_create_host_in_group(Some(prod.clone()), cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.field.user.inherited").is_some(),
        "blank user field shows inherited group provenance"
    );
    assert!(
        cx.debug_bounds("hosts.auth.inherited").is_some(),
        "new host in group with default auth shows inherited auth summary"
    );
    assert!(
        cx.debug_bounds("hosts.auth.hint").is_none(),
        "explicit auth method/secret inputs are collapsed while inheriting group auth"
    );
    // Toggling override expands explicit auth controls; toggling back re-collapses them.
    click(cx, "hosts.auth.inherit.toggle");
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.auth.hint").is_some());
    click(cx, "hosts.auth.inherit.toggle");
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.auth.hint").is_none());

    click(cx, "hosts.editor.advanced");
    assert!(
        cx.debug_bounds("hosts.editor.tab.general.count").is_none(),
        "numeric tab badges are removed"
    );
    click(cx, "hosts.editor.tab.network");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.field.proxy.inherited").is_some(),
        "ProxyCommand shows inherited provenance from eff.proxy_command_source"
    );
    click(cx, "hosts.field.address");
    cx.simulate_input("db-inherit.internal");
    click(cx, "hosts.save");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.editor.body").is_none(),
        "host inheriting group default user and auth saves cleanly"
    );
    let saved_inherited = cx.update(|_, app| {
        view.read(app)
            .book()
            .hosts()
            .iter()
            .find(|h| h.address() == "db-inherit.internal")
            .cloned()
    });
    let saved_inherited = saved_inherited.expect("inherited host saved");
    assert_eq!(
        saved_inherited.auth(),
        None,
        "saving new host in group with default auth preserves auth=None inheritance"
    );
    let effective = shellune_core::resolve_effective_host(
        &saved_inherited,
        &reloaded_groups,
        shellune_core::GlobalHostDefaults::default(),
    );
    assert_eq!(effective.user.as_deref(), Some("ops"));
    assert_eq!(effective.auth, Some(shellune_core::AuthMethodKind::Agent));
    assert_eq!(effective.jumps, vec![hop_10_id]);
    assert_eq!(effective.accent_color, Some(shellune_core::TabAccent::Teal));
    assert_eq!(
        effective.security_profile,
        shellune_core::SshSecurityProfile::StrictPostQuantum
    );
    assert!(effective.auto_reconnect.enabled);

    // P1 regression: a new host created with no initial group automatically enables
    // `inherit_auth = true` when first assigned to a group with default auth (while auth
    // has not been manually edited).
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_create_host_in_group(None, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.auth.hint").is_some());
    click(cx, "hosts.editor.advanced");
    click(cx, "hosts.field.group");
    cx.simulate_input("Prod");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.auth.inherited").is_some()
            && cx.debug_bounds("hosts.auth.hint").is_none(),
        "typing a group with default auth onto a fresh host enables auth inheritance"
    );
    click(cx, "hosts.editor.close");
    cx.run_until_parked();
    if cx.debug_bounds("hosts.discard.ok").is_some() {
        click(cx, "hosts.discard.ok");
        cx.run_until_parked();
    }

    // P1 regression: Proxy (SOCKS5) inheritance provenance renders in `hosts.proxy.inherited`.
    let proxy_group = shellune_core::GroupPath::parse("ProxyGroup").expect("group path");
    let mut with_proxy = reloaded_groups.clone();
    with_proxy.insert(&proxy_group).expect("insert ProxyGroup");
    let mut proxy_defaults = shellune_core::GroupDefaults::new();
    proxy_defaults
        .set_proxy(Some(
            shellune_core::ProxyConfig::new(
                shellune_core::ProxyKind::Socks5,
                "socks.internal",
                1080,
            )
            .expect("valid proxy"),
        ))
        .expect("set proxy default");
    with_proxy
        .set_defaults(&proxy_group, Some(proxy_defaults))
        .expect("save proxy defaults");
    shellune_storage::GroupStore::at(dir.path())
        .save(&with_proxy)
        .expect("persist proxy defaults");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
            view.open_create_host_in_group(Some(proxy_group.clone()), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "hosts.editor.advanced");
    click(cx, "hosts.editor.tab.network");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.proxy.inherited").is_some(),
        "inherited SOCKS5/HTTP proxy displays group provenance"
    );
    click(cx, "hosts.editor.close");
    cx.run_until_parked();

    // P1 regression: moving `hop_10` (which is `Prod`'s default jump host) into `Prod`
    // creates a cross-group jump loop and is rejected at save time with a visible error.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_edit_host(&hop_10, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "hosts.editor.advanced");
    click(cx, "hosts.field.group");
    cx.simulate_input("Prod");
    click(cx, "hosts.save");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("hosts.editor.body").is_some(),
        "cross-group jump loop refuses save and keeps host dialog open"
    );
    assert!(
        cx.debug_bounds("hosts.message").is_some(),
        "cross-group jump loop displays readable error banner"
    );
    click(cx, "hosts.editor.close");
    cx.run_until_parked();
    if cx.debug_bounds("hosts.discard.ok").is_some() {
        click(cx, "hosts.discard.ok");
        cx.run_until_parked();
    }
    assert!(
        cx.debug_bounds("hosts.editor.body").is_none(),
        "host editor closed after discarding loop edit"
    );

    // P2 regression: GroupService::{move_hosts, rename_group, delete_group} reject
    // cross-group jump cycles before persisting to disk.
    {
        let scratch = TempDir::new("group-jump-cycle");
        let service = shellune_storage::GroupService::at(scratch.path());
        let (book_now, groups_now) = cx.update(|_, app| {
            let current = view.read(app);
            (current.book().clone(), current.groups().clone())
        });
        scratch
            .store()
            .save(&book_now)
            .expect("save baseline hosts");
        shellune_storage::GroupStore::at(scratch.path())
            .save(&groups_now)
            .expect("save baseline groups");
        let err = service
            .move_hosts(&book_now, &groups_now, &[hop_10_id], Some(&prod))
            .expect_err("moving Prod's default jump host into Prod creates a jump cycle");
        assert!(
            matches!(err, shellune_storage::GroupError::JumpCycle(_)),
            "expected JumpCycle error, got: {err:?}"
        );
        let staging = shellune_core::GroupPath::parse("Staging").expect("staging path");
        let moved = service
            .move_hosts(&book_now, &groups_now, &[hop_10_id], Some(&staging))
            .expect("moving hop_10 into unrelated Staging group succeeds");
        let prod_sub = shellune_core::GroupPath::parse("Prod/Sub").expect("prod sub path");
        let rename_err = service
            .rename_group(&moved.hosts, &moved.groups, &staging, &prod_sub)
            .expect_err("renaming Staging under Prod introduces a cross-group jump cycle");
        assert!(
            matches!(rename_err, shellune_storage::GroupError::JumpCycle(_)),
            "expected JumpCycle on rename_group, got: {rename_err:?}"
        );
        let delete_err = service
            .delete_group(&moved.hosts, &moved.groups, &staging, Some(&prod))
            .expect_err("deleting Staging into Prod introduces a cross-group jump cycle");
        assert!(
            matches!(delete_err, shellune_storage::GroupError::JumpCycle(_)),
            "expected JumpCycle on delete_group, got: {delete_err:?}"
        );
        let (reloaded_hosts, reloaded_tree) = service.load().expect("reload after rejected edits");
        assert_eq!(
            reloaded_hosts.host(hop_10_id).and_then(|h| h.group_path()),
            Some(staging.clone()),
            "rejected rename/delete leave disk state untouched"
        );
        assert!(reloaded_tree.contains(&staging));
    }

    // Sibling consumers: palette jump count & MCP preflight review fingerprint reflect
    // group-inherited settings.
    cx.update(|_, app| {
        let current = view.read(app);
        let entry = current
            .palette_entries_for_test()
            .into_iter()
            .find(|e| e.command == crate::app::palette::Command::Connect(saved_inherited.id()))
            .expect("saved host in palette");
        assert!(
            entry.detail.contains("jump") || entry.detail.contains("跳板"),
            "palette detail reflects group-inherited jump count: {}",
            entry.detail
        );
        let before_fp = current
            .mcp_preflight_connect_host_for_test(&saved_inherited.id().to_string())
            .expect("mcp preflight succeeds")
            .review_fingerprint;
        assert!(before_fp.is_some());
    });

    // P2 regression: main connection path (`open_remote` -> `session_for_form`) applies
    // group default tab `accent_color`.
    let before_fp = cx.update(|_, app| {
        view.read(app)
            .mcp_preflight_connect_host_for_test(&saved_inherited.id().to_string())
            .expect("preflight")
            .review_fingerprint
    });
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.open_remote(&saved_inherited, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        let current = view.read(app);
        let session_id = current
            .workspace()
            .sessions()
            .items()
            .iter()
            .find(|s| {
                matches!(
                    s.kind(),
                    shellune_core::SessionKind::Remote { host } if *host == saved_inherited.id()
                )
            })
            .map(shellune_core::Session::id)
            .expect("main connection path registered remote session");
        let tab_id = current
            .workspace()
            .tab_of_session(session_id)
            .expect("tab for remote session");
        assert_eq!(
            current.workspace().tab_accent(tab_id),
            Some(shellune_core::TabAccent::Teal),
            "main connection path applies group default accent_color to the new tab"
        );
    });
    // Close the test remote session and return to Home before cleanup.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            let ids: Vec<_> = view
                .workspace()
                .sessions()
                .items()
                .iter()
                .map(shellune_core::Session::id)
                .collect();
            for id in ids {
                view.close_session(id, cx);
            }
        });
    });
    click(cx, "nav.hosts");
    cx.run_until_parked();

    // Clear group defaults back to version 1 and remove the temporary test host so
    // subsequent row-count assertions stay exact.
    cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.open_group_defaults_dialog(prod.clone(), window, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "group.defaults.clear");
    cx.run_until_parked();
    let after_fp = cx.update(|_, app| {
        view.read(app)
            .mcp_preflight_connect_host_for_test(&saved_inherited.id().to_string())
            .expect("preflight after clearing group defaults")
            .review_fingerprint
    });
    assert_ne!(
        before_fp, after_fp,
        "MCP preflight review fingerprint changes when inherited group defaults change"
    );
    shellune_storage::GroupStore::at(dir.path())
        .save(&shellune_core::GroupBook::new())
        .expect("reset groups");
    assert_eq!(
        shellune_storage::GroupStore::at(dir.path())
            .load()
            .expect("cleared groups")
            .effective_version(),
        1
    );
    let mut book = dir.store().load().expect("reload hosts");
    book.remove(saved_inherited.id()).expect("remove temp host");
    dir.store().save(&book).expect("save hosts");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        });
    });
    cx.run_until_parked();

    // The group or tag that matched is said, in a narrow window too; a name or an address
    // that matched says itself.
    for narrow in [false, true] {
        if narrow {
            cx.simulate_resize(size(px(720.0), px(480.0)));
        }
        for (phrase, said) in [
            ("prod/web", true),
            ("bill", true),
            ("node-0003", false),
            ("10.10.", false),
        ] {
            cx.update(|_, app| view.update(app, |view, cx| view.search_hosts(phrase, cx)));
            cx.run_until_parked();
            let row = bounds_of(cx, "hosts.row.0");
            let why = cx.debug_bounds("hosts.found.0");
            assert_eq!(why.is_some(), said, "{phrase}, narrow: {narrow}");
            if let Some(why) = why {
                assert_inside_bounds(why, row, phrase);
                assert!(why.size.width > px(20.0), "{phrase}, narrow: {narrow}");
            }
            assert!(cx.debug_bounds("header.count").is_some(), "{phrase}");
        }
    }

    // Hosts that came without their key say so with a mark, and are still told apart by
    // their names: eight characters of one fit beside the mark in the narrowest columns.
    cx.update(|_, app| view.update(app, |view, cx| view.search_hosts("", cx)));
    cx.run_until_parked();
    let ids: Vec<HostId> = cx.update(|_, app| {
        let rows = view.read(app).connectable_host_rows();
        rows.into_iter().map(|(_, id)| id).collect()
    });
    for (window, zoom, locale) in [
        ((1120.0, 720.0), theme::Zoom::Comfortable, Locale::English),
        ((1000.0, 720.0), theme::Zoom::Regular, Locale::English),
        ((720.0, 480.0), theme::Zoom::Regular, Locale::Chinese),
    ] {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.set_zoom_for_test(zoom, cx);
                view.set_capture_locale(locale, cx);
            });
        });
        cx.simulate_resize(size(px(window.0), px(window.1)));
        redraw(cx);
        // The keyboard goes to the tenth host, which a small window has to scroll to.
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                window.focus(&view.destination_focus(Destination::Hosts).clone());
                view.point_at_host(ids[8], cx);
            });
        });
        press_key(cx, "right");
        redraw(cx);
        let mut warned = Vec::new();
        for row in 0..12 {
            let part = |cx: &mut VisualTestContext, name: &str| {
                let selector = format!("hosts.{name}.{row}");
                cx.debug_bounds(Box::leak(selector.into_boxed_str()))
            };
            let (Some(card), Some(mark)) = (part(cx, "row"), part(cx, "warning")) else {
                continue;
            };
            warned.push(row);
            let label = format!("{window:?} {locale:?} row {row}");
            let name = part(cx, "name").expect("a name");
            let body = cx.update(|_, _| theme::metrics().body_size());
            // A letter of the interface font is a little over half as wide as it is high.
            assert!(name.size.width >= body * 0.6 * 8.0, "{label}: {name:?}");
            assert!(mark.size.width >= px(12.0), "{label}: {mark:?}");
            assert!(mark.left() >= name.right(), "{label}");
            assert_inside_bounds(mark, card, &label);
        }
        assert!(warned.contains(&9), "{window:?}: {warned:?}");
        assert!(warned.iter().all(|row| *row >= 8), "{window:?}: {warned:?}");
    }
}

#[gpui::test]
async fn chinese_pinyin_multi_keyword_exact_search_and_clear_work(cx: &mut TestAppContext) {
    let dir = TempDir::new("home-search-pinyin");
    let mut chinese = stored_host("北京测试服务器", "203.0.113.10", 22, "ops", Some("生产"));
    chinese
        .set_notes(Some("核心库".to_owned()))
        .expect("notes fit");
    let billing = stored_host("billing-web", "192.0.2.20", 22, "deploy", Some("Prod"));
    let staging = stored_host("staging-db", "192.0.2.30", 22, "postgres", Some("Staging"));
    seed(&dir.store(), vec![chinese, billing, staging]);
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| {
        app.bind_keys(key_bindings(Platform::current()));
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
        });
    });
    redraw(cx);

    let count = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).connectable_host_rows().len())
    };
    assert_eq!(count(cx), 3);

    // Typing pinyin initials in the search field narrows the list as the user types.
    click(cx, "hosts.search");
    type_here(cx, "bjcsfwq");
    assert_eq!(count(cx), 1, "pinyin initials find the Chinese host");
    redraw(cx);
    assert!(
        cx.debug_bounds("field.clear").is_some(),
        "a non-empty search offers its clear button"
    );
    click(cx, "field.clear");
    assert_eq!(count(cx), 3, "clearing the search restores every host");
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().search().to_owned()),
        ""
    );

    // Full pinyin and whitespace-separated AND keywords.
    for (phrase, expected) in [
        ("beijing", 1usize),
        ("billing 192.0.2.20", 1),
        ("billing staging", 0),
        ("生产", 1),
        ("web prod", 1),
    ] {
        cx.update(|_, app| {
            view.update(app, |view, cx| view.search_hosts(phrase, cx));
        });
        cx.run_until_parked();
        assert_eq!(count(cx), expected, "{phrase}");
    }

    // The exact literal mode is switched in Settings, saved locally and applied.
    click(cx, "nav.settings");
    click(cx, "settings.search.open");
    cx.simulate_input("exact host search");
    cx.run_until_parked();
    click(cx, "settings.search.result.host-search-exact");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).settings_page_id()),
        ("appearance", "host-search-exact")
    );
    click(cx, "settings.host_search_exact");
    redraw(cx);
    assert!(cx.update(|_, app| view.read(app).hosts_state().search_exact()));
    assert!(
        shellune_storage::PreferencesStore::at(dir.path())
            .load()
            .host_search_exact(),
        "the exact-search choice is saved on this computer"
    );
    click(cx, "nav.hosts");
    for (phrase, expected) in [
        ("北京", 0usize),
        ("北京测试服务器", 1),
        ("beijing", 0),
        ("web", 1),
        ("eb", 0),
        ("billing 192.0.2.20", 1),
    ] {
        cx.update(|_, app| {
            view.update(app, |view, cx| view.search_hosts(phrase, cx));
        });
        cx.run_until_parked();
        assert_eq!(count(cx), expected, "{phrase}");
    }

    cx.update(|_, app| {
        view.update(app, |view, cx| view.search_hosts("billing", cx));
    });
    redraw(cx);
    click(cx, "field.clear");
    assert_eq!(count(cx), 3);
}

#[gpui::test]
async fn selection_bulk_edit_connect_selected_group_actions_and_drag_order_persist(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("home-bulk-order");
    let prod = GroupPath::parse("Prod").expect("path");
    let staging = GroupPath::parse("Staging").expect("path");
    let archive = GroupPath::parse("Archive").expect("path");
    let a = stored_host("web-a", "192.0.2.1", 22, "deploy", Some("Prod"));
    let b = stored_host("web-b", "192.0.2.2", 22, "deploy", Some("Prod"));
    let c = stored_host("db-c", "192.0.2.3", 22, "postgres", Some("Staging"));
    let d = stored_host("old-d", "192.0.2.4", 22, "ops", Some("Archive"));
    // A group named only by a host (no groups.json entry) is still drawn in the
    // sidebar and counts as a sibling when another group is dropped (R1).
    let e = stored_host("edge-e", "192.0.2.5", 22, "edge", Some("Implicit"));
    seed(
        &dir.store(),
        vec![a.clone(), b.clone(), c.clone(), d.clone(), e.clone()],
    );
    shellune_storage::GroupStore::at(dir.path())
        .save(
            &shellune_core::GroupBook::from_paths([prod.clone(), staging.clone(), archive.clone()])
                .expect("groups"),
        )
        .expect("save groups");
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    redraw(cx);

    // Dragging host row 0 onto row 2 reorders the saved host list and persists.
    let from = bounds_of(cx, "hosts.row.0").center();
    let to = bounds_of(cx, "hosts.row.2").center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let names: Vec<String> = cx.update(|_, app| {
        view.read(app)
            .book()
            .hosts()
            .iter()
            .map(|host| host.name().to_owned())
            .collect()
    });
    assert_eq!(names, ["web-b", "db-c", "web-a", "old-d", "edge-e"]);
    let reloaded_names: Vec<String> = dir
        .store()
        .load()
        .expect("reload hosts")
        .hosts()
        .iter()
        .map(|host| host.name().to_owned())
        .collect();
    assert_eq!(
        reloaded_names, names,
        "the dragged order survives a restart"
    );
    redraw(cx);

    // Dragging a sidebar group onto another reorders siblings and persists the tree.
    let group_from = bounds_of(cx, "hosts.tree.0").center();
    let group_to = bounds_of(cx, "hosts.tree.2").center();
    cx.simulate_mouse_down(group_from, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_move(group_to, Some(MouseButton::Left), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_up(group_to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let group_order: Vec<String> = shellune_storage::GroupStore::at(dir.path())
        .load()
        .expect("reload groups")
        .children(None)
        .into_iter()
        .map(GroupPath::to_canonical)
        .collect();
    assert_eq!(
        group_order,
        ["Staging", "Archive", "Prod", "Implicit"],
        "dragging stored groups keeps an implicit sibling visible in order"
    );
    redraw(cx);

    // The group menu collapses/expands the branch and opens every host in its own tab.
    right_click(cx, "hosts.tree.2");
    click(cx, "hosts.group.collapse.open");
    assert!(!cx.update(|_, app| view.read(app).hosts_state().is_expanded(&prod)));
    right_click(cx, "hosts.tree.2");
    click(cx, "hosts.group.expand.open");
    assert!(cx.update(|_, app| view.read(app).hosts_state().is_expanded(&prod)));
    right_click(cx, "hosts.tree.2");
    click(cx, "hosts.group.open_all.open");
    let opened = cx.update(|_, app| view.read(app).open_tabs().len());
    assert_eq!(opened, 2, "the two Prod hosts open one tab each");
    click(cx, "nav.hosts");

    // Connect selected opens the selected SSH hosts as separate tabs and clears the pick.
    click(cx, "hosts.select.0");
    click(cx, "hosts.select.1");
    assert_eq!(picked(&view, cx), 2);
    click(cx, "hosts.select.connect");
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs().len()),
        4,
        "connecting the selection opens one more tab per host"
    );
    assert_eq!(picked(&view, cx), 0);
    click(cx, "nav.hosts");
    redraw(cx);

    // Bulk edit changes every picked host at once through one validated dialog.
    click(cx, "hosts.select.0");
    click(cx, "hosts.select.1");
    click(cx, "hosts.select.bulk");
    assert!(cx.debug_bounds("hosts.bulk.dialog").is_some());
    type_into(cx, "hosts.bulk.user", "ops");
    click(cx, "hosts.bulk.auth.key");
    type_into(cx, "hosts.bulk.identity", "/keys/ops");
    type_into(cx, "hosts.bulk.tags", "prod, db");
    click(cx, "hosts.bulk.x11.restricted");
    click(cx, "hosts.bulk.apply");
    assert!(cx.debug_bounds("hosts.bulk.dialog").is_none());
    let updated = dir.store().load().expect("reload edited hosts");
    let edited: Vec<_> = updated
        .hosts()
        .iter()
        .filter(|host| ["web-b", "db-c"].contains(&host.name()))
        .collect();
    assert_eq!(edited.len(), 2);
    for host in edited {
        assert_eq!(host.user(), "ops");
        assert_eq!(host.auth(), Some(shellune_core::AuthMethodKind::KeyFile));
        assert_eq!(host.identity_file(), Some("/keys/ops"));
        assert_eq!(host.tags(), ["prod", "db"]);
        assert_eq!(host.x11(), X11Forwarding::Restricted);
    }
    let untouched = updated.host(d.id()).expect("old-d stays");
    assert_eq!(
        untouched.user(),
        "ops",
        "a host not picked keeps its own user"
    );
    assert!(untouched.tags().is_empty());
    let implicit = updated.host(e.id()).expect("edge-e stays");
    assert_eq!(implicit.user(), "edge");
    assert!(implicit.tags().is_empty());
}
