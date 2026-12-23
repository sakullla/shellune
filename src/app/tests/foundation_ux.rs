//! Foundation tests of the redesign (ADR-1, ADR-2, R4): the shared primitives -
//! callout, submenu, drop-down, read-only block, settings section and group, the
//! one-line segmented track - drawn in a small window of their own the way a surface
//! wires them, and the window's Cmd/Ctrl+C for a read-only block on a page that is
//! not Markdown.

use super::*;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, Context, FocusHandle, KeyDownEvent, Window};

use crate::app::components::{
    self, DropdownKey, DropdownOption, DropdownState, ReadonlySurface, SUBMENU_HOVER_DELAY,
    SubmenuKey, SubmenuState,
};
use crate::app::markdown::MarkdownSelectionHandle;

/// The parent menu's rows: a name, its selector and its submenu's rows, if any.
const MENU: [(&str, &str, &[&str]); 4] = [
    ("Copy", "harness.menu.0", &[]),
    (
        "Tabs",
        "harness.menu.1",
        &["Duplicate", "Rename", "Move out"],
    ),
    ("Tools", "harness.menu.2", &["Forwards", "Snippets"]),
    ("Close", "harness.menu.3", &[]),
];

/// The submenu cards, by parent row.
const SUBMENU_CARDS: [&str; 4] = [
    "harness.sub.0",
    "harness.sub.1",
    "harness.sub.2",
    "harness.sub.3",
];

/// The submenu rows, by parent row and row.
fn submenu_item(parent: usize, row: usize) -> &'static str {
    Box::leak(format!("harness.sub.{parent}.item.{row}").into_boxed_str())
}

const DROPDOWN_OPTIONS: [&str; 4] = ["Claude Code", "Cursor", "Codex", "VS Code"];

const READONLY_TEXT: &str = "{\n  \"mcpServers\": {\n    \"shellune\": {\n      \"url\": \"http://127.0.0.1:49789/mcp\"\n    }\n  }\n}";

/// A small window that wires the primitives the way a surface does.
struct Harness {
    menu_focus: FocusHandle,
    dropdown_focus: FocusHandle,
    menu_left: Pixels,
    submenu: SubmenuState,
    parent_row: usize,
    activated: Vec<String>,
    dropdown: DropdownState,
    chosen: Option<usize>,
    surface: ReadonlySurface,
    segment_track_width: Pixels,
}

impl Harness {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            menu_focus: cx.focus_handle(),
            dropdown_focus: cx.focus_handle(),
            menu_left: px(20.0),
            submenu: SubmenuState::new(),
            parent_row: 0,
            activated: Vec::new(),
            dropdown: DropdownState::new(),
            chosen: None,
            surface: ReadonlySurface::new(
                MarkdownSelectionHandle::new(),
                Locale::English,
                Rc::new(Cell::new(false)),
            ),
            segment_track_width: px(160.0),
        }
    }

    fn metrics(&self) -> Metrics {
        Metrics::default()
    }

    /// Waits the hover delay, then lets the submenu state act on `token`.
    fn after_hover_delay(&mut self, token: Option<u64>, cx: &mut Context<Self>) {
        let Some(token) = token else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_HOVER_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.submenu.fire(token) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn activate(&mut self, name: &str, cx: &mut Context<Self>) {
        self.activated.push(name.to_owned());
        self.submenu.close();
        cx.notify();
    }

    fn menu_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if let Some(open) = self.submenu.open_row()
            && self.submenu.keyboard_inside()
        {
            let items = MENU[open].2;
            match self.submenu.key(key, items.len()) {
                SubmenuKey::Activate(row) => self.activate(items[row], cx),
                SubmenuKey::Moved | SubmenuKey::Back => cx.notify(),
                SubmenuKey::Ignored => return,
            }
            cx.stop_propagation();
            return;
        }
        let has_submenu = !MENU[self.parent_row].2.is_empty();
        match key {
            "down" => self.parent_row = (self.parent_row + 1).min(MENU.len() - 1),
            "up" => self.parent_row = self.parent_row.saturating_sub(1),
            "enter" if !has_submenu => {
                let name = MENU[self.parent_row].0;
                self.activate(name, cx);
            }
            "escape" => self.submenu.close(),
            _ => {
                if !self.submenu.parent_key(key, self.parent_row, has_submenu) {
                    return;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn submenu_panel(&self, parent: usize, cx: &mut Context<Self>) -> AnyElement {
        let metrics = self.metrics();
        let card = SUBMENU_CARDS[parent];
        let mut panel = components::submenu_card(card, metrics)
            .id(card)
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.submenu.hover_submenu();
                    cx.notify();
                }
            }));
        for (row, &name) in MENU[parent].2.iter().enumerate() {
            let selected = self.submenu.highlight() == Some(row);
            panel = panel.child(
                components::menu_entry_selected(
                    name,
                    submenu_item(parent, row),
                    None,
                    true,
                    false,
                    selected,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.activate(name, cx);
                })),
            );
        }
        panel.into_any_element()
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.metrics();
        let mut card = components::menu_card("harness.menu", metrics)
            .w(px(200.0))
            .absolute()
            .top(px(20.0))
            .left(self.menu_left);
        for (row, &(name, selector, items)) in MENU.iter().enumerate() {
            let selected = self.parent_row == row && !self.submenu.keyboard_inside();
            let has_submenu = !items.is_empty();
            let entry = if has_submenu {
                let panel = self
                    .submenu
                    .is_open(row)
                    .then(|| self.submenu_panel(row, cx));
                components::menu_submenu_entry(
                    name,
                    selector,
                    None,
                    true,
                    selected,
                    row,
                    &self.submenu,
                    panel,
                    false,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.submenu.open_now(row, false);
                    cx.notify();
                }))
            } else {
                components::menu_entry_selected(
                    name, selector, None, true, false, selected, metrics,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.activate(name, cx);
                }))
            };
            card = card.child(entry.on_hover(cx.listener(
                move |this, hovered: &bool, _window, cx| {
                    if *hovered {
                        let token = this.submenu.hover_row(row, has_submenu);
                        this.after_hover_delay(token, cx);
                        cx.notify();
                    }
                },
            )));
        }
        div()
            .id("harness.menu.keys")
            .track_focus(&self.menu_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.menu_key(event, cx);
            }))
            .child(card)
    }

    fn dropdown(&self, viewport: Size<Pixels>, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.metrics();
        let label = self
            .chosen
            .map_or("Pick a client", |index| DROPDOWN_OPTIONS[index]);
        let options: Vec<DropdownOption> = DROPDOWN_OPTIONS
            .iter()
            .map(|name| match *name {
                "Codex" => DropdownOption::new(*name).detail("CLI"),
                _ => DropdownOption::new(*name),
            })
            .collect();
        let entity = cx.entity().downgrade();
        let dismiss = cx.entity().downgrade();
        let menu = components::dropdown_menu(
            "harness.dropdown",
            &options,
            self.dropdown,
            self.chosen,
            viewport,
            Rc::new(move |index, _window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.chosen = Some(index);
                    this.dropdown.close();
                    cx.notify();
                });
            }),
            Rc::new(move |_window, cx| {
                let _ = dismiss.update(cx, |this, cx| {
                    this.dropdown.close();
                    cx.notify();
                });
            }),
            metrics,
        );
        div()
            .absolute()
            .top(px(260.0))
            .left(px(20.0))
            .w(px(200.0))
            .flex()
            .flex_col()
            .child(
                components::dropdown_trigger(
                    "harness.dropdown",
                    label,
                    None,
                    self.dropdown.is_open(),
                    true,
                    metrics,
                )
                .track_focus(&self.dropdown_focus)
                .on_click(cx.listener(|this, _event, window, cx| {
                    window.focus(&this.dropdown_focus);
                    let chosen = this.chosen;
                    this.dropdown.toggle(chosen);
                    cx.notify();
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, _window, cx| {
                        let chosen = this.chosen;
                        match this.dropdown.key(
                            event.keystroke.key.as_str(),
                            DROPDOWN_OPTIONS.len(),
                            chosen,
                        ) {
                            DropdownKey::Picked(index) => this.chosen = Some(index),
                            DropdownKey::Opened | DropdownKey::Moved | DropdownKey::Closed => {}
                            DropdownKey::Ignored => return,
                        }
                        cx.stop_propagation();
                        cx.notify();
                    },
                )),
            )
            .children(menu)
    }
}

impl Render for Harness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let segments = ["Streamable HTTP", "SSE", "stdio", "Token", "OAuth", "None"];
        let mut track = components::segmented_scroll("harness.segments", metrics);
        for (index, label) in segments.iter().enumerate() {
            track = track.child(
                components::segment(*label, index == 0, metrics)
                    .debug_selector(move || format!("harness.segment.{index}")),
            );
        }
        div()
            .relative()
            .size_full()
            .bg(theme::swatch(palette::CANVAS))
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(self.menu(cx))
            .child(self.dropdown(viewport, cx))
            .child(
                div()
                    .absolute()
                    .top(px(340.0))
                    .left(px(20.0))
                    .w(px(360.0))
                    .child(components::readonly_code_block(
                        "harness.readonly",
                        READONLY_TEXT,
                        &self.surface,
                        Some(px(64.0)),
                        None,
                        metrics,
                    )),
            )
            .child(
                div()
                    .absolute()
                    .top(px(300.0))
                    .left(px(420.0))
                    .w(px(400.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        components::callout(
                            Tone::Warning,
                            "harness.callout",
                            "The port changes on every start",
                            Some("Clients configured now stop working after a restart.".into()),
                            metrics,
                        )
                        .child(
                            components::compact_button(
                                "Fix the port",
                                components::Variant::Secondary,
                                metrics,
                            )
                            .debug_selector(|| "harness.callout.action".to_owned()),
                        ),
                    )
                    .child(
                        components::callout(
                            Tone::Danger,
                            "harness.callout_line",
                            "Disconnected: authentication failed at hop 2",
                            None,
                            metrics,
                        )
                        .child(
                            components::compact_button(
                                "Reconnect",
                                components::Variant::Primary,
                                metrics,
                            )
                            .debug_selector(|| "harness.callout_line.action".to_owned()),
                        ),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top(px(460.0))
                    .left(px(420.0))
                    .w(px(400.0))
                    .child(
                        components::settings_section(
                            "harness.section",
                            "Appearance",
                            Some("Theme and text size of this device"),
                            metrics,
                        )
                        .child(components::settings_group(
                            "harness.group",
                            [
                                components::settings_group_row("Theme", None, metrics)
                                    .child(components::compact_button(
                                        "System",
                                        components::Variant::Secondary,
                                        metrics,
                                    ))
                                    .into_any_element(),
                                components::settings_group_row(
                                    "Text size",
                                    Some("Applies to every window".into()),
                                    metrics,
                                )
                                .into_any_element(),
                            ],
                            metrics,
                        )),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top(px(640.0))
                    .left(px(420.0))
                    .w(self.segment_track_width)
                    .flex()
                    .child(track),
            )
    }
}

fn harness(cx: &mut TestAppContext) -> (Entity<Harness>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| Harness::new(cx));
    cx.simulate_resize(size(px(900.0), px(720.0)));
    cx.run_until_parked();
    (view, cx)
}

fn wait_hover_delay(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(SUBMENU_HOVER_DELAY + Duration::from_millis(10));
    cx.run_until_parked();
}

fn move_to(cx: &mut VisualTestContext, at: gpui::Point<Pixels>) {
    cx.simulate_mouse_move(at, None, Modifiers::default());
    cx.run_until_parked();
}

/// Whether the harness's drop-down list is open. The test window keeps the bounds of
/// everything it ever drew, so a closed list is read from the state, not the frame.
fn list_open(view: &Entity<Harness>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).dropdown.is_open())
}

/// The parent row the keyboard is on, and whether the keys are in its submenu.
fn keyboard_row(view: &Entity<Harness>, cx: &mut VisualTestContext) -> (usize, bool) {
    cx.update(|_window, app| {
        let harness = view.read(app);
        (harness.parent_row, harness.submenu.keyboard_inside())
    })
}

fn open_row(view: &Entity<Harness>, cx: &mut VisualTestContext) -> Option<usize> {
    cx.update(|_window, app| view.read(app).submenu.open_row())
}

#[test]
fn a_submenu_opens_after_its_delay_and_a_later_move_overtakes_an_earlier_one() {
    let mut state = SubmenuState::new();
    let first = state
        .hover_row(1, true)
        .expect("a submenu row schedules an open");
    let second = state.hover_row(2, true).expect("so does the next one");
    assert!(!state.fire(first), "an overtaken timer does nothing");
    assert!(state.fire(second));
    assert_eq!(state.open_row(), Some(2));
    // A plain row schedules the close; reaching the submenu cancels it.
    let close = state
        .hover_row(0, false)
        .expect("a plain row schedules a close");
    state.hover_submenu();
    assert!(!state.fire(close));
    assert_eq!(state.open_row(), Some(2));
    // Back on the open row nothing is pending.
    assert_eq!(state.hover_row(2, true), None);
    // With nothing open a plain row schedules nothing.
    state.close();
    assert_eq!(state.hover_row(0, false), None);
}

#[test]
fn the_submenu_keys_move_activate_and_return_to_the_parent() {
    let mut state = SubmenuState::new();
    assert_eq!(state.key("down", 3), SubmenuKey::Ignored, "nothing is open");
    assert!(
        !state.parent_key("right", 0, false),
        "a plain row has no submenu"
    );
    assert!(state.parent_key("right", 1, true));
    assert!(state.keyboard_inside());
    assert_eq!(state.highlight(), Some(0));
    assert_eq!(state.key("down", 3), SubmenuKey::Moved);
    assert_eq!(state.key("down", 3), SubmenuKey::Moved);
    assert_eq!(state.key("down", 3), SubmenuKey::Moved);
    assert_eq!(state.highlight(), Some(2), "the mark stops at the last row");
    assert_eq!(state.key("enter", 3), SubmenuKey::Activate(2));
    assert_eq!(state.key("left", 3), SubmenuKey::Back);
    assert_eq!(state.open_row(), None);
    state.open_now(1, true);
    assert_eq!(state.key("escape", 3), SubmenuKey::Back);
    assert!(!state.keyboard_inside());
}

#[test]
fn a_dropdown_opens_moves_picks_and_closes_from_the_keyboard() {
    let mut state = DropdownState::new();
    assert_eq!(state.key("up", 4, None), DropdownKey::Ignored);
    assert_eq!(state.key("down", 4, Some(1)), DropdownKey::Opened);
    assert_eq!(state.highlight(), 1, "it opens on the value in force");
    assert_eq!(state.key("down", 4, Some(1)), DropdownKey::Moved);
    assert_eq!(state.key("enter", 4, Some(1)), DropdownKey::Picked(2));
    assert!(!state.is_open());
    assert_eq!(state.key("enter", 4, None), DropdownKey::Opened);
    assert_eq!(state.key("escape", 4, None), DropdownKey::Closed);
    assert!(!state.is_open());
    assert_eq!(
        state.key("enter", 0, None),
        DropdownKey::Ignored,
        "an empty list does not open"
    );
}

#[gpui::test]
fn a_submenu_opens_on_hover_after_the_delay_beside_its_row(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    hover(cx, "harness.menu.1");
    assert_eq!(
        open_row(&view, cx),
        None,
        "it waits for the pointer to rest"
    );
    assert!(cx.debug_bounds("harness.sub.1").is_none());
    wait_hover_delay(cx);
    assert_eq!(open_row(&view, cx), Some(1));
    let menu = bounds_of(cx, "harness.menu");
    let row = bounds_of(cx, "harness.menu.1");
    let sub = bounds_of(cx, "harness.sub.1");
    assert!(
        sub.left() >= menu.right() - px(1.0),
        "the submenu opens to the right of its menu: {sub:?} vs {menu:?}"
    );
    assert!(
        sub.left() - menu.right() <= px(4.0),
        "and right beside it: {sub:?} vs {menu:?}"
    );
    assert!(
        (sub.top() - row.top()).abs() <= px(6.0),
        "its first row lines up with the parent row: {sub:?} vs {row:?}"
    );
    assert!(cx.debug_bounds("harness.menu.1.chevron").is_some());
    // A press on a submenu row runs it and closes the menus.
    click(cx, "harness.sub.1.item.1");
    assert_eq!(
        cx.update(|_window, app| view.read(app).activated.clone()),
        vec!["Rename".to_owned()]
    );
    assert_eq!(open_row(&view, cx), None);
}

#[gpui::test]
fn crossing_other_rows_on_the_way_into_a_submenu_does_not_close_it(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    hover(cx, "harness.menu.1");
    wait_hover_delay(cx);
    assert_eq!(open_row(&view, cx), Some(1));
    // The pointer cuts across the next row, which has a submenu of its own, and the
    // plain row after it, then reaches the open submenu before the delay runs out.
    hover(cx, "harness.menu.2");
    hover(cx, "harness.menu.3");
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
    let sub = bounds_of(cx, "harness.sub.1");
    move_to(cx, point(sub.left() + px(20.0), sub.top() + px(10.0)));
    wait_hover_delay(cx);
    assert_eq!(
        open_row(&view, cx),
        Some(1),
        "the submenu the pointer was heading for stays open"
    );
    // Resting on a plain row closes it.
    hover(cx, "harness.menu.3");
    wait_hover_delay(cx);
    assert_eq!(open_row(&view, cx), None);
    // Resting on another submenu row opens that one instead.
    hover(cx, "harness.menu.2");
    wait_hover_delay(cx);
    assert_eq!(open_row(&view, cx), Some(2));
}

#[gpui::test]
fn a_submenu_flips_to_the_left_where_the_window_has_no_room(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.menu_left = px(900.0 - 220.0);
            cx.notify();
        });
    });
    cx.run_until_parked();
    click(cx, "harness.menu.2");
    assert_eq!(open_row(&view, cx), Some(2));
    let menu = bounds_of(cx, "harness.menu");
    let sub = bounds_of(cx, "harness.sub.2");
    assert!(
        sub.right() <= menu.left() + px(1.0),
        "the submenu ends at its menu's left edge: {sub:?} vs {menu:?}"
    );
    assert!(sub.left() >= px(0.0), "and stays in the window: {sub:?}");
}

#[gpui::test]
fn the_keyboard_opens_walks_and_leaves_a_submenu(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    cx.update(|window, app| window.focus(&view.read(app).menu_focus));
    cx.run_until_parked();
    press_key(cx, "down");
    assert!(cx.debug_bounds("harness.menu.1.selected").is_some());
    press_key(cx, "right");
    assert_eq!(
        open_row(&view, cx),
        Some(1),
        "Right opens the row's submenu"
    );
    assert!(cx.debug_bounds("harness.sub.1.item.0.selected").is_some());
    press_key(cx, "down");
    assert!(cx.debug_bounds("harness.sub.1.item.1.selected").is_some());
    press_key(cx, "left");
    assert_eq!(open_row(&view, cx), None, "Left goes back");
    assert_eq!(
        keyboard_row(&view, cx),
        (1, false),
        "to the parent row, which has the keys again"
    );
    press_key(cx, "right");
    press_key(cx, "escape");
    assert_eq!(open_row(&view, cx), None, "Escape closes only the submenu");
    assert_eq!(keyboard_row(&view, cx), (1, false));
    press_key(cx, "right");
    press_key(cx, "down");
    press_key(cx, "down");
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_window, app| view.read(app).activated.clone()),
        vec!["Move out".to_owned()]
    );
}

#[gpui::test]
fn a_dropdown_picks_by_pointer_and_keyboard_and_closes_outside(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    click(cx, "harness.dropdown");
    let trigger = bounds_of(cx, "harness.dropdown");
    let list = bounds_of(cx, "harness.dropdown.list");
    assert!(
        list.top() >= trigger.bottom(),
        "the list opens under its trigger"
    );
    click(cx, "harness.dropdown.option.1");
    assert_eq!(cx.update(|_window, app| view.read(app).chosen), Some(1));
    assert!(!list_open(&view, cx));
    // The keyboard: Down opens on the value in force, Down moves, Enter takes.
    press_key(cx, "down");
    assert!(list_open(&view, cx));
    press_key(cx, "down");
    press_key(cx, "enter");
    assert_eq!(cx.update(|_window, app| view.read(app).chosen), Some(2));
    assert!(!list_open(&view, cx));
    // Escape closes without a choice.
    press_key(cx, "enter");
    press_key(cx, "up");
    press_key(cx, "escape");
    assert!(!list_open(&view, cx));
    assert_eq!(cx.update(|_window, app| view.read(app).chosen), Some(2));
    // A press anywhere else closes it too.
    click(cx, "harness.dropdown");
    assert!(list_open(&view, cx));
    cx.simulate_click(point(px(600.0), px(40.0)), Modifiers::default());
    cx.run_until_parked();
    assert!(!list_open(&view, cx));
    assert_eq!(cx.update(|_window, app| view.read(app).chosen), Some(2));
}

#[gpui::test]
fn a_readonly_block_selects_by_drag_copies_whole_and_scrolls_in_its_height(
    cx: &mut TestAppContext,
) {
    let (view, cx) = harness(cx);
    let block = bounds_of(cx, "harness.readonly");
    let scroll = bounds_of(cx, "harness.readonly.scroll");
    let text = bounds_of(cx, "harness.readonly.text");
    assert!(
        scroll.size.height <= px(64.0) + px(0.5),
        "the block keeps its height: {scroll:?}"
    );
    assert!(
        text.size.height > scroll.size.height,
        "the text is taller and scrolls inside it: {text:?}"
    );
    let copy_button = bounds_of(cx, "harness.readonly.copy");
    assert!(block.contains(&copy_button.center()));
    assert!(
        copy_button.left() >= text.right() - px(1.0),
        "the copy button does not sit on the text"
    );
    // A drag along the first line selects part of it.
    let from = point(text.left() + px(1.0), text.top() + px(4.0));
    let to = point(text.left() + px(60.0), text.top() + px(20.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).surface.selection.selected_text())
        .expect("the drag selected text");
    assert!(!selected.is_empty() && READONLY_TEXT.starts_with(&selected));
    assert!(
        cx.update(|_window, app| view.read(app).surface.drawn.get()),
        "the block says it was drawn"
    );
    // The button copies all of it.
    click(cx, "harness.readonly.copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(READONLY_TEXT.to_owned())
    );
}

#[gpui::test]
fn a_callout_draws_its_bar_icon_words_and_actions_in_one_row(cx: &mut TestAppContext) {
    let (_view, cx) = harness(cx);
    for selector in ["harness.callout", "harness.callout_line"] {
        let leak = |part: &str| -> &'static str {
            Box::leak(format!("{selector}.{part}").into_boxed_str())
        };
        let frame = bounds_of(cx, Box::leak(selector.to_owned().into_boxed_str()));
        let bar = bounds_of(cx, leak("bar"));
        let icon = bounds_of(cx, leak("icon"));
        let title = bounds_of(cx, leak("title"));
        let action = bounds_of(cx, leak("action"));
        assert!(
            (bar.size.width - px(components::CALLOUT_BAR_WIDTH)).abs() < px(0.5),
            "{selector}: the bar is 3px"
        );
        assert!(bar.left() > frame.left() && bar.right() < icon.left());
        assert!(bar.top() > frame.top() && bar.bottom() < frame.bottom());
        assert!(icon.right() <= title.left(), "{selector}: icon, then words");
        assert!(
            action.left() >= title.right(),
            "{selector}: the action is at the far end"
        );
        assert!(action.right() <= frame.right());
    }
    // Without a body the callout is one line high.
    let line = bounds_of(cx, "harness.callout_line");
    let title = bounds_of(cx, "harness.callout_line.title");
    assert!(cx.debug_bounds("harness.callout_line.body").is_none());
    assert!(line.size.height < title.size.height * 3.0);
    let body = bounds_of(cx, "harness.callout.body");
    let title = bounds_of(cx, "harness.callout.title");
    assert!(body.top() >= title.bottom(), "the body is under the title");
}

#[gpui::test]
fn a_settings_group_divides_its_rows_without_a_card_inside_a_card(cx: &mut TestAppContext) {
    let (_view, cx) = harness(cx);
    let section = bounds_of(cx, "harness.section");
    let heading = bounds_of(cx, "harness.section.heading");
    let group = bounds_of(cx, "harness.group");
    let first = bounds_of(cx, "harness.group.row.0");
    let second = bounds_of(cx, "harness.group.row.1");
    assert!(
        heading.bottom() <= group.top(),
        "the heading is over the group"
    );
    assert!(section.contains(&group.center()));
    assert!(
        (second.top() - first.bottom()).abs() < px(0.5),
        "the rows are flush, divided by a hairline, not spaced cards"
    );
    for row in [first, second] {
        assert!(row.left() >= group.left() && row.right() <= group.right());
        assert!(
            (row.size.width - group.size.width).abs() <= px(2.0),
            "a row spans its group: {row:?} vs {group:?}"
        );
    }
}

#[gpui::test]
fn a_scrolling_segmented_track_keeps_its_options_on_one_line(cx: &mut TestAppContext) {
    let (_view, cx) = harness(cx);
    let track = bounds_of(cx, "harness.segments");
    assert!(
        track.size.width <= px(160.0) + px(0.5),
        "the track keeps to its column: {track:?}"
    );
    let first = bounds_of(cx, "harness.segment.0");
    for index in 1..6 {
        let selector: &'static str = Box::leak(format!("harness.segment.{index}").into_boxed_str());
        let segment = bounds_of(cx, selector);
        assert!(
            (segment.top() - first.top()).abs() < px(0.5),
            "segment {index} wrapped onto another line"
        );
    }
    assert!(
        bounds_of(cx, "harness.segment.5").right() > track.right(),
        "the options that do not fit wait to be scrolled to"
    );
}

/// The window's copy chord on this platform.
fn copy_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    }
}

#[gpui::test]
fn a_drag_in_a_readonly_block_on_a_page_without_markdown_copies_with_the_shortcut(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("readonly-copy");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    let text = "claude mcp add --transport http shellune http://127.0.0.1:49789/mcp";
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.show_readonly_probe_for_test(text, cx));
    });
    cx.run_until_parked();
    let block = bounds_of(cx, "probe.readonly.text");
    let from = point(block.left() + px(1.0), block.top() + px(4.0));
    let to = point(block.left() + px(48.0), block.top() + px(4.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    // A frame passes: the selection is kept while the block is on screen.
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the command");
    assert!(text.starts_with(&selected) && selected.len() < text.len());
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(selected),
        "the shortcut copies the selected part, not the whole block"
    );
}

#[gpui::test]
fn the_copy_shortcut_stays_the_terminals_while_it_has_the_keys(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let _id = live_remote(cx, &view);
    let text = "ssh deploy@10.0.0.5 -p 2222";
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.show_readonly_probe_for_test(text, cx));
    });
    cx.run_until_parked();
    let block_id = components::readonly_block_id("probe.readonly");
    cx.update(|_window, app| {
        view.read(app)
            .markdown_selection_for_test()
            .set_for_test(block_id.clone(), text, 0..3);
    });
    cx.update(|window, _app| window.refresh());
    cx.run_until_parked();
    let pane = cx
        .update(|_window, app| view.read(app).pane().cloned())
        .expect("the remote terminal is on screen");
    cx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).markdown_selection_for_test().selected_text()),
        Some("ssh".to_owned()),
        "the read-only selection is still there"
    );
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("sentinel".to_owned()),
        "the terminal keeps the shortcut; the read-only text is not copied over it"
    );
}

#[gpui::test]
async fn layout_templates_open_a_fresh_pending_copy_and_preserve_the_source(
    cx: &mut TestAppContext,
) {
    use shellune_core::{PaneTarget, SplitAxis};
    use shellune_storage::templates::Templates;
    let dir = TempDir::new("layout-templates");
    let mut first = stored_host("api", "192.0.2.2", 22, "dev", None);
    first.set_startup_command(Some("DO_NOT_CAPTURE_COMMAND"));
    let second = stored_host("api", "192.0.2.3", 22, "dev", None);
    let mut book = seed(&dir.store(), vec![first.clone(), second.clone()]);
    let handle = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut main = VisualTestContext::from_window(handle.into(), cx);
    main.simulate_resize(design_window());
    main.run_until_parked();
    let source = handle.root(&mut main).unwrap();
    let source_tab = main.update(|window, app| {
        source.update(app, |view, cx| {
            view.attach_local_session_for_test(b"DO_NOT_CAPTURE_OUTPUT", Some(window), cx);
            view.attach_local_session_for_test(b"DO_NOT_CAPTURE_DRAFT", Some(window), cx);
            let ws = view.workspace_mut_for_test();
            let active = ws.layout().active_tab_id().unwrap();
            ws.rename_tab(active, Some("Release".into()));
            ws.layout_mut()
                .split_pending(SplitAxis::LeftRight, PaneTarget::remote(first.id()))
                .unwrap();
            ws.layout_mut()
                .split_pending(SplitAxis::TopBottom, PaneTarget::remote(second.id()))
                .unwrap();
            view.set_capture_locale(Locale::Chinese, cx);
            view.set_zoom_for_test(theme::Zoom::Comfortable, cx);
            active
        })
    });
    main.run_until_parked();
    click(&mut main, "nav.hosts");
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");

    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .expect("template manager");
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(size(px(720.), px(480.)));
    library.run_until_parked();
    click(&mut library, "templates.new");
    library.simulate_input("release");
    click(&mut library, "templates.save");
    assert_eq!(
        Templates::load(&dir.path()).unwrap().entries()[0].name,
        "release"
    );
    let raw = std::fs::read_to_string(dir.path().join("layout_templates.json")).unwrap();
    assert!(!raw.contains("DO_NOT_CAPTURE"));
    assert!(!raw.contains("192.0.2."));
    click(&mut library, "templates.preview.0");
    assert!(bounds_of(&mut library, "templates.open").right() <= px(720.));
    click(&mut library, "templates.rename");
    library.simulate_input(" 2");
    library.simulate_keystrokes("enter");
    library.run_until_parked();
    assert_eq!(
        Templates::load(&dir.path()).unwrap().entries()[0].name,
        "release 2"
    );
    click(&mut library, "templates.back");

    // The second saved host disappears between capture and opening.
    book.remove(second.id()).unwrap();
    dir.store().save(&book).unwrap();
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(design_window());
    library.run_until_parked();
    click(&mut library, "templates.preview.0");
    click(&mut library, "templates.open");
    let other = main.update(|_, app| {
        crate::app::AppHub::sibling_windows(Some(handle.window_id()), &dir.path(), app)[0].2
    });
    let mut target = VisualTestContext::from_window(other.into(), cx);
    target.run_until_parked();
    let view = other.root(&mut target).unwrap();
    target.update(|_, app| {
        let view = view.read(app);
        assert!(view.open_sessions().is_empty());
        let layout = view.workspace().layout();
        assert_eq!(layout.tabs().len(), 2);
        let tab = layout.active_tab().unwrap();
        assert_ne!(tab.id(), source_tab);
        assert_eq!(tab.custom_title(), Some("Release"));
        assert_eq!(tab.pane_count(), 3);
        let leaves = layout.leaves();
        assert!(leaves.iter().all(|leaf| leaf.is_pending()));
        assert_eq!(
            leaves.iter().filter(|leaf| leaf.mark().is_some()).count(),
            1
        );
        assert!(
            leaves
                .iter()
                .any(|leaf| leaf.target().host() == Some(first.id()) && leaf.mark().is_none())
        );
        assert!(
            leaves
                .iter()
                .any(|leaf| Some(leaf.id()) == layout.active_pane()
                    && leaf.target().host() == Some(second.id()))
        );
        assert_eq!(source.read(app).open_sessions().len(), 2);
    });
    let snapshot = shellune_storage::WorkspaceStore::at(dir.path())
        .load()
        .unwrap();
    assert_eq!(
        snapshot.windows().len(),
        2,
        "the two windows do not share pane ids"
    );

    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id() && w.window_id() != other.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(design_window());
    library.run_until_parked();
    click(&mut library, "templates.preview.0");
    click(&mut library, "templates.delete");
    click(&mut library, "templates.confirm-delete");
    assert!(Templates::load(&dir.path()).unwrap().entries().is_empty());
    main.update(|_, app| {
        assert_eq!(source.read(app).open_sessions().len(), 2);
        assert_eq!(view.read(app).workspace().layout().tabs().len(), 2);
    });
}

#[gpui::test]
async fn layout_templates_require_explicit_empty_slots_and_allow_a_one_time_choice(
    cx: &mut TestAppContext,
) {
    use shellune_core::{HostId, PaneTarget, SplitAxis};
    use shellune_storage::templates::Templates;
    let dir = TempDir::new("template-empty-slots");
    let host = stored_host("replacement", "192.0.2.4", 22, "dev", None);
    seed(&dir.store(), vec![host.clone()]);
    let handle = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut main = VisualTestContext::from_window(handle.into(), cx);
    main.simulate_resize(size(px(720.), px(480.)));
    main.run_until_parked();
    let source = handle.root(&mut main).unwrap();
    let temporary = HostId::new();
    let slot = main.update(|window, app| {
        source.update(app, |view, cx| {
            view.attach_local_session_for_test(b"", Some(window), cx);
            view.workspace_mut_for_test()
                .layout_mut()
                .split_pending(SplitAxis::LeftRight, PaneTarget::remote(temporary))
                .unwrap()
        })
    });
    main.run_until_parked();
    click(&mut main, "nav.hosts");
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(size(px(720.), px(480.)));
    library.run_until_parked();
    click(&mut library, "templates.new");
    assert!(library.debug_bounds("templates.omitted").is_some());
    library.simulate_input("cancel");
    library.simulate_keystrokes("enter");
    click(&mut library, "templates.back");
    assert!(Templates::load(&dir.path()).unwrap().entries().is_empty());
    click(&mut library, "templates.new");
    library.simulate_input("with slots");
    click(&mut library, "templates.save");
    let path = dir.path().join("layout_templates.json");
    let original = std::fs::read_to_string(&path).unwrap();
    assert!(!original.contains(&temporary.to_string()));
    click(&mut library, "templates.preview.0");
    click(
        &mut library,
        Box::leak(format!("templates.choose.{slot}").into_boxed_str()),
    );
    click(&mut library, "templates.assign.0");
    click(&mut library, "templates.open");
    let other = main.update(|_, app| {
        crate::app::AppHub::sibling_windows(Some(handle.window_id()), &dir.path(), app)[0].2
    });
    let mut target = VisualTestContext::from_window(other.into(), cx);
    target.run_until_parked();
    let view = other.root(&mut target).unwrap();
    target.update(|_, app| {
        let view = view.read(app);
        assert!(view.open_sessions().is_empty());
        let layout = view.workspace().layout();
        assert!(
            layout
                .leaves()
                .iter()
                .any(|leaf| leaf.target().host() == Some(host.id())
                    && Some(leaf.id()) == layout.active_pane()
                    && leaf.mark().is_none())
        );
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[gpui::test]
fn layout_templates_preserve_damaged_startup_workspace(cx: &mut TestAppContext) {
    check_protected_workspace(cx, b"{broken\n");
}

#[gpui::test]
fn layout_templates_preserve_newer_startup_workspace(cx: &mut TestAppContext) {
    check_protected_workspace(cx, br#"{"version":999,"windows":[{"future":true}]}"#);
}

fn check_protected_workspace(cx: &mut TestAppContext, original: &[u8]) {
    use shellune_core::{PaneNode, PaneTarget, SplitAxis, WorkspaceSnapshot, WorkspaceTab};
    use shellune_storage::templates::{LayoutTemplate, Templates};

    let dir = TempDir::new("template-protected-workspace");
    let path = dir.path().join(WORKSPACE_FILE_NAME);
    std::fs::write(&path, original).unwrap();
    let tab = WorkspaceTab::new(
        "Local",
        PaneNode::leaf(PaneTarget::local(None), Default::default()),
    )
    .unwrap();
    let template = LayoutTemplate {
        name: "Saved".into(),
        layout: WorkspaceSnapshot::new(vec![tab], Default::default()).unwrap(),
    };
    Templates::update(&dir.path(), None, Some(template)).unwrap();
    let handle = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut main = VisualTestContext::from_window(handle.into(), cx);
    main.simulate_resize(design_window());
    main.run_until_parked();
    let source = handle.root(&mut main).unwrap();
    main.update(|_, app| assert!(source.read(app).layout_error_for_test().is_some()));
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(size(px(720.), px(480.)));
    library.run_until_parked();
    click(&mut library, "templates.preview.0");
    click(&mut library, "templates.open");
    let other = main.update(|_, app| {
        crate::app::AppHub::sibling_windows(Some(handle.window_id()), &dir.path(), app)[0].2
    });
    let mut target = VisualTestContext::from_window(other.into(), cx);
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "opening the template"
    );
    let view = other.root(&mut target).unwrap();
    target.update(|window, app| {
        view.update(app, |view, cx| {
            assert_eq!(view.pending_pane_count_for_test(), 1);
            view.split_pending_for_test(SplitAxis::LeftRight, PaneTarget::local(None), window, cx)
                .unwrap();
            assert_eq!(view.pending_pane_count_for_test(), 2);
            assert!(view.open_sessions().is_empty());
        });
    });
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "editing the layout"
    );
    cx.update(crate::app::AppHub::begin_app_quit);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "freezing the windows"
    );
    close_test_windows(cx);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "closing the windows"
    );
}

#[gpui::test]
async fn layout_templates_share_the_hosts_more_menu_at_large_text(app_cx: &mut TestAppContext) {
    app_cx.update(|app| app.bind_keys(key_bindings(Platform::current())));
    for (locale, theme) in [
        (Locale::Chinese, theme::ThemeChoice::Dark),
        (Locale::English, theme::ThemeChoice::Light),
    ] {
        let dir = TempDir::new("layout-menu");
        seed(&dir.store(), batch_hosts());
        let (view, cx) = hosts_view_at(app_cx, dir.store(), narrow_window());
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.set_capture_locale(locale, cx);
                view.set_zoom_for_test(theme::Zoom::Comfortable, cx);
                view.set_theme_choice_for_test(theme, cx);
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("nav.templates").is_none());
        click(cx, "hosts.more");
        let entry = bounds_of(cx, "hosts.more.templates");
        assert_fits_inside(entry, narrow_window(), "layout menu item");
        assert!(bounds_of(cx, "hosts.more.new_window").bottom() <= entry.top());
        assert!(entry.bottom() <= bounds_of(cx, "hosts.import").top());
        press_key(cx, "escape");
        click(cx, "hosts.more");
        if locale == Locale::Chinese {
            click(cx, "hosts.more.templates");
            cx.update(|_, app| assert!(!view.read(app).home_menu_open()));
        } else {
            press_key(cx, "escape");
            press_key(cx, palette_keystroke());
            assert!(cx.update(|_, app| view.read(app).palette_open()));
            cx.simulate_input("Layout templates");
            cx.run_until_parked();
            cx.update(|_, app| assert_eq!(view.read(app).palette_titles(), ["Layout templates"]));
            press_key(cx, "enter");
            cx.update(|_, app| assert!(!view.read(app).palette_open()));
        }
        assert_eq!(app_cx.windows().len(), 2);
        close_test_windows(app_cx);
    }
}

/// Holds `text` in the function that measures it, as a text element holds its shaped lines.
struct Measured(Option<std::rc::Rc<()>>);

impl IntoElement for Measured {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for Measured {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        _cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        let text = self.0.take();
        let measure = move |_, _, _: &mut Window, _: &mut gpui::App| {
            assert!(text.is_some());
            size(px(10.0), px(10.0))
        };
        (
            window.request_measured_layout(gpui::Style::default(), measure),
            (),
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        _state: &mut (),
        _window: &mut Window,
        _cx: &mut gpui::App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut gpui::App,
    ) {
    }
}

struct MeasuredPage(Vec<std::rc::Rc<()>>);

impl Render for MeasuredPage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::div().children(self.0.iter().cloned().map(|text| Measured(Some(text))))
    }
}

/// R6: what a frame measured with is let go once the frame is over, not when a later frame
/// happens to have as many texts (the "Layout measure functions" patch of the vendored
/// GPUI, `vendor/README.md`).
#[gpui::test]
fn a_frame_keeps_no_text_it_measured(cx: &mut TestAppContext) {
    let texts: Vec<_> = (0..100).map(|_| std::rc::Rc::new(())).collect();
    let shown = texts.clone();
    let (page, cx) = cx.add_window_view(|_window, _cx| MeasuredPage(shown));
    cx.run_until_parked();
    let held = |texts: &[std::rc::Rc<()>]| {
        texts
            .iter()
            .map(|text| std::rc::Rc::strong_count(text) - 1)
            .sum::<usize>()
    };
    assert_eq!(held(&texts), 100, "only the page itself holds its texts");

    // Drawn again and again, they are still measured each time.
    for _ in 0..3 {
        cx.update(|window, _app| window.refresh());
        cx.run_until_parked();
        assert_eq!(held(&texts), 100);
    }
    cx.update(|_window, app| {
        page.update(app, |page, cx| {
            page.0.truncate(1);
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert_eq!(
        held(&texts),
        1,
        "a shorter page leaves nothing of the longer one"
    );
}
