//! What the pages of the bottom drawer share: one toolbar row, one filter menu, the
//! menu of a row, the pane with a row's details, and the rule that keeps the keyboard
//! in the drawer when the control that had it is gone (R8, ADR-9).

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Div, FocusHandle, Pixels, Point, SharedString, Stateful,
    UniformListScrollHandle, Window, div, relative,
};
use shellune_core::{ForwardId, TransferId};

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::theme::{self, Metrics, Tone, palette, spacing};
use crate::app::view::overlays::{DialogRing, ring_room};
use crate::app::view::shell::{PickerItem, PickerKind};
use crate::app::workbench::BottomDrawerTab;

/// The least width of a page's search field, before zoom.
const SEARCH_MIN_WIDTH: f32 = 140.0;
/// The widest the name of a filter in force gets, before zoom.
const CHIP_MAX_WIDTH: f32 = 180.0;
/// The share of the drawer the details of the chosen row take.
pub(in crate::app::view) const DETAILS_SHARE: f32 = 0.42;

/// The menus of a drawer page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerMenu {
    /// What the list is narrowed to.
    Filter,
    /// Commands about the whole list.
    More,
    /// The commands of one row.
    Row,
}

/// The entry a row menu was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum RowTarget {
    Transfer(TransferId),
    Forward(ForwardId),
}

/// The keyboard walk of the transfer and forward pages and the open row menu.
#[derive(Default)]
pub(in crate::app::view) struct DrawerTools {
    pub(in crate::app::view) ring: DialogRing,
    row: Option<(RowTarget, Point<Pixels>)>,
    /// The control of the drawer that had the keyboard as of the last frame.
    held: Option<FocusHandle>,
}

/// The height of a row on every page of the drawer.
pub(in crate::app::view) fn drawer_row_height(metrics: Metrics) -> Pixels {
    metrics.compact_control_height() + metrics.space(spacing::HAIRLINE)
}

/// The column a page is laid out in, so the toolbar and the list start at the same
/// place on every page.
pub(in crate::app::view) fn drawer_page(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .px(metrics.space(spacing::TIGHT))
        .py(metrics.space(spacing::HAIRLINE))
        .gap(metrics.space(spacing::HAIRLINE))
}

/// The one row above a list. The search takes what its controls leave.
pub(in crate::app::view) fn drawer_toolbar(search: Div, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::HAIRLINE))
        .child(
            search
                .flex_1()
                .min_w(metrics.scale(SEARCH_MIN_WIDTH))
                .mr(metrics.space(spacing::HAIRLINE)),
        )
}

/// One tab told by its icon where its name has no room: a [`components::page_tab`] with
/// `count` beside the icon, or nothing. The caller names it in a tooltip.
pub(in crate::app::view) fn icon_tab(
    icon: Icon,
    count: impl Into<SharedString>,
    selected: bool,
    metrics: Metrics,
) -> Div {
    let count = count.into();
    let ink = theme::swatch(if selected {
        palette::TEXT_PRIMARY
    } else {
        palette::TEXT_MUTED
    });
    components::page_tab("", selected, metrics)
        .gap(metrics.space(spacing::HALF))
        .child(icons::icon(icon, metrics.small_icon_size(), ink))
        .when(!count.is_empty(), |tab| tab.child(count))
}

/// The pane beside a list with the details of its chosen row: divided by one line, with
/// no box of its own.
pub(in crate::app::view) fn drawer_details(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(relative(DETAILS_SHARE))
        .h_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .pl(metrics.space(spacing::TIGHT))
        .gap(metrics.space(spacing::HAIRLINE))
        .border_l_1()
        .border_color(theme::swatch(palette::BORDER))
}

/// How a row's run ended, told by the shape of its icon; the words are in the tooltip.
pub(in crate::app::view) fn drawer_status_icon(
    id: impl Into<gpui::ElementId>,
    icon: Icon,
    tone: Tone,
    words: Option<SharedString>,
    metrics: Metrics,
) -> Stateful<Div> {
    let ink = if tone == Tone::Neutral {
        theme::swatch(palette::TEXT_MUTED)
    } else {
        tone.text()
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.small_icon_size())
        .when_some(words, |mark, words| {
            mark.tooltip(components::tooltip(words))
        })
        .child(icons::icon(icon, metrics.small_icon_size(), ink))
}

impl ShelluneView {
    /// Whether a menu of the drawer is on screen: its keys are not the list's.
    pub(in crate::app::view) fn drawer_menu_open(&self) -> bool {
        matches!(self.open_picker_kind(), Some(PickerKind::Drawer(..)))
            && self
                .open_picker
                .as_ref()
                .is_some_and(super::super::shell::OpenPicker::was_drawn)
    }

    /// The name of a filter in force. A press drops it and gives the keyboard to `clear`'s
    /// choice of place, as the chip is gone from the next frame.
    pub(in crate::app::view) fn drawer_filter_chip(
        &self,
        ring: &DialogRing,
        selector: &'static str,
        label: &str,
        cx: &mut Context<Self>,
        clear: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let words = copy::drawer_ux::drawer_ux_for(self.workspace.locale());
        let button = components::compact_button("", Variant::Ghost, metrics)
            .max_w(metrics.scale(CHIP_MAX_WIDTH))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(components::line_text(label.to_owned())),
            )
            .child(icons::icon(
                Icon::Close,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .tooltip(components::tooltip(words.filter_clear));
        ring.control(selector, button, cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                clear(view, window, cx);
                cx.notify();
            }))
    }

    /// An icon of the toolbar that opens a menu under itself.
    #[allow(clippy::too_many_arguments)]
    fn drawer_menu_button(
        &self,
        ring: &DialogRing,
        kind: PickerKind,
        selector: &'static str,
        button: Div,
        hint: String,
        items: Vec<PickerItem>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.picker_is_open(kind);
        let count = items.len();
        let button = ring_room(button.id(selector))
            .debug_selector(move || selector.to_owned())
            .when(!open, |button| button.tooltip(components::tooltip(hint)));
        div()
            .relative()
            .flex_none()
            .child(ring.control(selector, button, cx).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.toggle_picker(kind, count, window, cx);
                },
            )))
            .children(self.picker_popover(kind, items, on_pick, cx))
    }

    /// What the list holds that needs a look, whatever it is scrolled to: `label` says it
    /// in words, and a press narrows the list to it.
    pub(in crate::app::view) fn drawer_alert(
        &self,
        ring: &DialogRing,
        selector: &'static str,
        label: String,
        tone: Tone,
        cx: &mut Context<Self>,
        show: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let button = components::compact_button("", Variant::Ghost, metrics)
            .flex_none()
            .child(components::status_words(label, tone, metrics))
            .id(selector)
            .debug_selector(move || selector.to_owned());
        ring.control(selector, button, cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                show(view, window, cx);
                cx.notify();
            }))
    }

    /// The filter menu of a page.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app::view) fn drawer_filter(
        &self,
        ring: &DialogRing,
        tab: BottomDrawerTab,
        selector: &'static str,
        narrowed: bool,
        items: Vec<PickerItem>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let words = copy::drawer_ux::drawer_ux_for(self.workspace.locale());
        let kind = PickerKind::Drawer(tab, DrawerMenu::Filter);
        let on = narrowed || self.picker_is_open(kind);
        let hint = words.filter.to_owned();
        let button = components::toggle_icon_button(Icon::Filter, on, metrics);
        self.drawer_menu_button(ring, kind, selector, button, hint, items, on_pick, cx)
    }

    /// The "⋯" of a page: commands about the whole list.
    pub(in crate::app::view) fn drawer_more(
        &self,
        ring: &DialogRing,
        tab: BottomDrawerTab,
        selector: &'static str,
        items: Vec<PickerItem>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let words = copy::drawer_ux::drawer_ux_for(self.workspace.locale());
        let kind = PickerKind::Drawer(tab, DrawerMenu::More);
        let button = components::toggle_icon_button(Icon::More, self.picker_is_open(kind), metrics);
        self.drawer_menu_button(
            ring,
            kind,
            selector,
            button,
            words.more.to_owned(),
            items,
            on_pick,
            cx,
        )
    }

    /// Opens the menu of a row at `position`. `list` gets the keyboard back when it
    /// closes, whichever way it was opened.
    pub(in crate::app::view) fn open_drawer_row_menu(
        &mut self,
        target: RowTarget,
        position: Point<Pixels>,
        list: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_picker(window, cx);
        window.focus(list);
        self.drawer_tools.row = Some((target, position));
        let tab = match target {
            RowTarget::Transfer(_) => BottomDrawerTab::Transfers,
            RowTarget::Forward(_) => BottomDrawerTab::Forwards,
        };
        self.toggle_picker(PickerKind::Drawer(tab, DrawerMenu::Row), 0, window, cx);
    }

    /// The row the open row menu of `tab` belongs to.
    pub(in crate::app::view) fn drawer_row_target(
        &self,
        tab: BottomDrawerTab,
    ) -> Option<RowTarget> {
        self.drawer_tools
            .row
            .filter(|_| self.picker_is_open(PickerKind::Drawer(tab, DrawerMenu::Row)))
            .map(|(target, _)| target)
    }

    /// The open row menu of `tab`, drawn where it was asked for.
    pub(in crate::app::view) fn drawer_row_popover(
        &self,
        tab: BottomDrawerTab,
        items: Vec<PickerItem>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (_, position) = self.drawer_tools.row?;
        let menu =
            self.picker_popover(PickerKind::Drawer(tab, DrawerMenu::Row), items, on_pick, cx)?;
        Some(
            gpui::anchored()
                .position(position)
                .child(div().child(menu))
                .into_any_element(),
        )
    }

    /// Just below row `index` of `list`, for a row menu opened with the keyboard.
    pub(in crate::app::view) fn drawer_row_point(
        &self,
        list: &UniformListScrollHandle,
        index: usize,
        height: Pixels,
    ) -> Point<Pixels> {
        let list = list.0.borrow().base_handle.clone();
        let (area, offset) = (list.bounds(), list.offset());
        let below = area.top() + offset.y + height * (index + 1) as f32;
        gpui::point(
            area.left() + self.metrics().space(spacing::LOOSE),
            below.clamp(area.top(), area.bottom().max(area.top())),
        )
    }

    #[cfg(feature = "ui-capture")]
    pub fn capture_drawer_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = PickerKind::Drawer(self.bottom_drawer.tab, DrawerMenu::Filter);
        self.toggle_picker(kind, 0, window, cx);
    }

    /// Notes, before a frame is built, which control of the blocks or history page has
    /// the keyboard: it can be missing from the coming frame.
    pub(in crate::app::view) fn drawer_note_keyboard(&mut self, window: &Window, cx: &App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let inside = self.bottom_drawer_drawn()
            && matches!(
                self.bottom_drawer.tab,
                BottomDrawerTab::Blocks | BottomDrawerTab::History
            )
            && self.bottom_drawer_focus.contains(&focused, window);
        // A menu that just closed is no longer in the drawer and still has the focus.
        if inside || self.drawer_tools.held.as_ref() != Some(&focused) {
            self.drawer_tools.held = inside.then_some(focused);
        }
    }

    /// Keeps the keyboard in the blocks or history page when the control that had it is
    /// gone, and answers whether it did. Left to the page, the next keys would be typed
    /// into the shell. The other pages are given it back by the page itself.
    pub(in crate::app::view) fn drawer_keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(self.open_picker_kind(), Some(PickerKind::Drawer(..)))
            && !self.drawer_menu_open()
        {
            // The menu went with its row or its page.
            self.open_picker = None;
        }
        if self.drawer_tools.held.take().is_none()
            || self.palette.is_some()
            || self.has_blocking_modal(cx)
            || !self.bottom_drawer_drawn()
        {
            return false;
        }
        let handle = match self.bottom_drawer.tab {
            BottomDrawerTab::Blocks => self.drawer_block_focus(cx),
            BottomDrawerTab::History => self
                .command_history_focus(cx)
                .unwrap_or_else(|| self.bottom_drawer_focus.clone()),
            _ => return false,
        };
        window.focus(&handle);
        cx.notify();
        true
    }
}
