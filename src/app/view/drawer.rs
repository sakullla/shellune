//! Non-blocking collapsible bottom workbench drawer hosting Transfers, Forwards,
//! Command Blocks, and Command History beneath the terminal workspace (R3, R4).

use gpui::prelude::*;
use gpui::{
    Context, DispatchPhase, Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, Stateful, Window, div, px,
};
use shellune_core::SessionKind;
mod blocks;
pub(super) use blocks::DrawerBlocks;

use super::ShelluneView;
use super::file_browser::toolbar::compact_button_room;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::Icon;
use crate::app::nav::Destination;
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::workbench::{BottomDrawerState, BottomDrawerTab};
use crate::app::workspace::SectionState;

/// Height of the bottom drawer tab bar header before scaling.
const DRAWER_HEADER_HEIGHT: f32 = 30.0;
/// Crisp 1px top border line inside the drawer resize handle.
const DRAWER_HANDLE_LINE: f32 = 1.0;
/// Unit scale factor for converting physical/scaled pixels back to logical height.
const DRAWER_SCALE_UNIT: f32 = 1.0;
/// Estimated non-workspace vertical chrome subtracted when clamping drawer height.
const DRAWER_CHROME_RESERVE: f32 = 88.0;
/// Preferred logical height while editing a port-forward rule inside the bottom drawer,
/// still clamped so the terminal keeps at least [`BottomDrawerState::TERMINAL_MIN_HEIGHT`].
const DRAWER_EDITOR_MIN_HEIGHT: f32 = 640.0;
/// Minimum logical height for a populated port-forwards list inside the bottom drawer
/// so filter controls, inline banners, and tunnel rows stay unobstructed without clipping.
const DRAWER_FORWARDS_LIST_MIN_HEIGHT: f32 = 400.0;
const DRAWER_FILES_LIST_MIN_HEIGHT: f32 = 400.0;
const DRAWER_FILES_FORM_MIN_HEIGHT: f32 = 462.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct BottomDrawerDrag {
    pub origin_y: f32,
    pub origin_height: f32,
}

impl ShelluneView {
    /// Whether the collapsible bottom drawer is currently visible on screen.
    ///
    /// Mounted at workspace level across Home, Settings, full-screen tools, and
    /// Terminal so Transfers, Forwards, Blocks, and History open in the same
    /// non-blocking drawer everywhere without interrupting active tasks/tunnels (R2).
    pub(super) fn bottom_drawer_drawn(&self) -> bool {
        self.bottom_drawer.open && !self.focus_mode && self.desktop_fullscreen.is_none()
    }

    /// Whether the collapsible bottom drawer is currently open and showing `tab`.
    pub(super) fn bottom_drawer_showing(&self, tab: BottomDrawerTab) -> bool {
        self.bottom_drawer_drawn() && self.bottom_drawer.tab == tab
    }

    /// Whether keyboard focus currently resides inside the non-blocking bottom drawer
    /// (so Escape closes the drawer or its inline editor and background session updates
    /// never steal focus away from it).
    pub(super) fn bottom_drawer_holds_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        if !self.bottom_drawer_drawn() {
            return false;
        }
        self.bottom_drawer_focus.contains_focused(window, cx)
            || self.transfer_inspection.center_focus.is_focused(window)
            || (self.bottom_drawer.tab == BottomDrawerTab::Forwards
                && self.forwards.editor().is_some())
            || (self.bottom_drawer.tab == BottomDrawerTab::History
                && self
                    .command_history_modal
                    .as_ref()
                    .is_some_and(|modal| modal.search.read(cx).focus_handle().is_focused(window)))
            || (self.bottom_drawer.tab == BottomDrawerTab::Files
                && (self.files_remote_focus.is_focused(window)
                    || self.files_local_focus.is_focused(window)
                    || self.files_follow_focus.is_focused(window)
                    || self.files_toolbar_upload_focus.is_focused(window)
                    || self.files_toolbar_download_focus.is_focused(window)
                    || self
                        .active
                        .and_then(|id| self.files_search_inputs.get(&id))
                        .is_some_and(|f| f.read(cx).focus_handle().is_focused(window))
                    || self
                        .files_filter_fields
                        .values()
                        .any(|f| f.read(cx).focus_handle().is_focused(window))))
    }

    /// Opens the collapsible bottom drawer on `tab` (non-blocking: never sets `modal_drawn`
    /// and never pauses Monitor polling, R3).
    pub(super) fn open_bottom_drawer_tab(&mut self, tab: BottomDrawerTab, cx: &mut Context<Self>) {
        if self.focus_mode || self.desktop_fullscreen.is_some() {
            return;
        }
        if tab == BottomDrawerTab::History {
            if !self.command_history_enabled() {
                return;
            }
            self.ensure_command_history_state(cx);
        } else {
            self.command_history_modal = None;
        }
        if tab == BottomDrawerTab::Forwards {
            self.sync_forward_section();
        } else if self.bottom_drawer.tab == BottomDrawerTab::Forwards {
            self.dismiss_forward_actions();
        }
        if tab == BottomDrawerTab::Files {
            self.files_in_bottom_drawer = true;
            self.files_focused = false;
            self.right_dock
                .close(crate::app::workbench::DockTool::Files);
            if let Some(id) = self.active
                && self.files.can_browse(id)
                && !self.files.is_open(id)
                && self.files.open(id)
            {
                self.ensure_files_filters(id, cx);
                self.watch_files(cx);
            }
            self.sync_session_side_panel_from_dock();
        } else if self.files_in_bottom_drawer {
            self.file_bookmarks = None;
        }
        if tab != BottomDrawerTab::Blocks {
            self.drawer_blocks = DrawerBlocks::default();
        }
        self.remember_tool_focus_pending = true;
        self.bottom_drawer.open_tab(tab);
        self.sync_bottom_drawer_prefs();
        self.persist_preferences();
        cx.notify();
    }

    /// Toggles the collapsible bottom drawer open/closed (`Ctrl/Cmd+J`, R3).
    pub(super) fn toggle_bottom_drawer(&mut self, cx: &mut Context<Self>) {
        if self.focus_mode || self.desktop_fullscreen.is_some() {
            return;
        }
        if self.bottom_drawer.open {
            self.close_bottom_drawer(cx);
        } else {
            let tab = if self.bottom_drawer.tab == BottomDrawerTab::History
                && !self.command_history_enabled()
            {
                BottomDrawerTab::Transfers
            } else {
                self.bottom_drawer.tab
            };
            self.open_bottom_drawer_tab(tab, cx);
        }
    }

    /// Collapses the bottom drawer without disrupting active transfers or port forwards (R3).
    pub(super) fn close_bottom_drawer(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.bottom_drawer.close() {
            return false;
        }
        self.bottom_drawer_drag = None;
        if self.bottom_drawer.tab == BottomDrawerTab::Forwards {
            self.dismiss_forward_actions();
        }
        self.command_history_modal = None;
        self.drawer_blocks = DrawerBlocks::default();
        if self.files_in_bottom_drawer || self.bottom_drawer.tab == BottomDrawerTab::Files {
            self.files_in_bottom_drawer = false;
            if let Some(id) = self.active
                && self.files.is_open(id)
            {
                self.cancel_pending_previews_for_session(id, cx);
                self.close_files_question(id);
                self.files.close(id);
                self.forget_files_filters(id);
                self.files_on_close();
            }
        }
        if self.shows_terminal(self.workspace.destination()) {
            self.pane_focus_pending = self.active;
        } else {
            self.restore_focus_pending = true;
        }
        self.sync_bottom_drawer_prefs();
        self.persist_preferences();
        cx.notify();
        true
    }

    /// Synchronizes persisted preference mirrors from [`Self::bottom_drawer`].
    pub(super) fn sync_bottom_drawer_prefs(&mut self) {
        self.bottom_drawer_open_pref = Some(self.bottom_drawer.open);
        self.bottom_drawer_height_pref = Some(self.bottom_drawer.height);
        self.bottom_drawer_tab_pref = Some(self.bottom_drawer.tab.id().to_owned());
    }

    /// Computes the actual rendered pixel height of the bottom drawer for the current
    /// viewport (incorporating window clamping, maximized state, and inline editor floor).
    /// Returns `0px` when the drawer is closed or hidden.
    pub(super) fn bottom_drawer_rendered_height(&self, window: &Window) -> Pixels {
        if !self.bottom_drawer_drawn() {
            return px(0.0);
        }
        let metrics = self.metrics();
        let scale = f32::from(metrics.scale(DRAWER_SCALE_UNIT)).max(0.5);
        let available_h = (f32::from(window.viewport_size().height) / scale
            - DRAWER_CHROME_RESERVE)
            .max(BottomDrawerState::TERMINAL_MIN_HEIGHT);
        let mut logical_h = self.bottom_drawer.clamped_height(available_h);
        if self.bottom_drawer.tab == BottomDrawerTab::Forwards {
            let max_for_panel = (available_h - BottomDrawerState::TERMINAL_MIN_HEIGHT).max(0.0);
            if self.forwards.editor().is_some() {
                logical_h = logical_h.max(DRAWER_EDITOR_MIN_HEIGHT.min(max_for_panel));
            } else if self.forward_confirm.is_some()
                || self.pending_exposure.is_some()
                || !self.forwards.book().rules().is_empty()
            {
                logical_h = logical_h.max(DRAWER_FORWARDS_LIST_MIN_HEIGHT.min(max_for_panel));
            }
        } else if self.bottom_drawer.tab == BottomDrawerTab::Files {
            let max_for_panel = (available_h - BottomDrawerState::TERMINAL_MIN_HEIGHT).max(0.0);
            let floor = if self
                .files_dialog
                .as_ref()
                .is_some_and(|dialog| self.active == Some(dialog.session()))
            {
                DRAWER_FILES_FORM_MIN_HEIGHT
            } else {
                DRAWER_FILES_LIST_MIN_HEIGHT
            };
            logical_h = logical_h.max(floor.min(max_for_panel));
        }
        if logical_h <= 0.0 {
            px(0.0)
        } else {
            px((logical_h * scale).round())
        }
    }

    /// Renders the non-blocking collapsible bottom workbench drawer beneath the terminal (R3).
    pub(super) fn bottom_drawer_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let drawer_height = self.bottom_drawer_rendered_height(window);
        if drawer_height <= px(0.0) {
            return None;
        }
        let active_tab = self.bottom_drawer.tab;

        let body: gpui::AnyElement = match active_tab {
            BottomDrawerTab::Transfers => self.bottom_drawer_transfers_body(cx).into_any_element(),
            BottomDrawerTab::Forwards => self.bottom_drawer_forwards_body(cx).into_any_element(),
            BottomDrawerTab::Blocks => self.bottom_drawer_blocks_body(cx).into_any_element(),
            BottomDrawerTab::History => self
                .bottom_drawer_history_body(window, cx)
                .into_any_element(),
            BottomDrawerTab::Files => self.bottom_drawer_files_body(window, cx).into_any_element(),
        };
        // The files body may just have reopened the session after a tab switch.
        let header = self.bottom_drawer_header(active_tab, cx);

        let mut drawer = div()
            .id("bottom_drawer")
            .debug_selector(|| "bottom_drawer".to_owned())
            .track_focus(&self.bottom_drawer_focus)
            .when(active_tab == BottomDrawerTab::Forwards, |drawer| {
                drawer.on_key_down(cx.listener(Self::forward_rules_key))
            })
            .when(active_tab == BottomDrawerTab::Blocks, |drawer| {
                drawer.capture_key_down(cx.listener(Self::drawer_block_key))
            })
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .h(drawer_height)
            .min_h_0()
            .bg(theme::swatch(palette::CANVAS))
            .child(self.bottom_drawer_resize_handle(cx))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .debug_selector(|| "bottom_drawer.body".to_owned())
                    .child(body),
            );
        if self.bottom_drawer_drag.is_some() {
            drawer = drawer.child(self.bottom_drawer_drag_canvas(cx));
        }
        Some(drawer)
    }

    fn bottom_drawer_resize_handle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let dragging = self.bottom_drawer_drag.is_some();
        div()
            .id("bottom_drawer.resize_handle")
            .debug_selector(|| "bottom_drawer.resize_handle".to_owned())
            .relative()
            .flex()
            .flex_none()
            .w_full()
            .h(metrics.scale(BottomDrawerState::HANDLE_HEIGHT))
            .cursor_row_resize()
            .when(dragging, |d| d.bg(theme::swatch(palette::SURFACE_HOVER)))
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.bottom_drawer_drag = Some(BottomDrawerDrag {
                        origin_y: f32::from(event.position.y),
                        origin_height: this.bottom_drawer.height,
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h(px(DRAWER_HANDLE_LINE))
                    .bg(theme::swatch(if dragging {
                        palette::ACCENT
                    } else {
                        palette::BORDER_STRONG
                    })),
            )
    }

    fn bottom_drawer_drag_canvas(&self, cx: &mut Context<Self>) -> gpui::Canvas<()> {
        let view_move = cx.entity().downgrade();
        let view_up = cx.entity().downgrade();
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let view_move = view_move.clone();
                let view_up = view_up.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, app| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let _ = view_move.update(app, |this, cx| {
                        this.bottom_drawer_drag_to(event.position.y, cx);
                    });
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, app| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    let _ = view_up.update(app, |this, cx| {
                        if this.bottom_drawer_drag.take().is_some() {
                            this.sync_bottom_drawer_prefs();
                            this.persist_preferences();
                            cx.notify();
                        }
                    });
                });
            },
        )
    }

    fn bottom_drawer_drag_to(&mut self, pointer_y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.bottom_drawer_drag else {
            return;
        };
        let scale = f32::from(self.metrics().scale(DRAWER_SCALE_UNIT)).max(0.5);
        let delta_logical = (drag.origin_y - f32::from(pointer_y)) / scale;
        self.bottom_drawer
            .set_height((drag.origin_height + delta_logical).round());
        cx.notify();
    }

    fn bottom_drawer_header(&self, active: BottomDrawerTab, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);

        let transfer_count = self
            .transfers
            .transfers()
            .iter()
            .filter(|t| t.is_active())
            .count();
        let forward_count = self.forwards.active_rules().len();
        let block_count = self
            .active
            .and_then(|id| self.pane_for(id))
            .map_or(0, |pane| pane.read(cx).recent_command_blocks(0).0);

        let mut tabs_meta = vec![
            (
                BottomDrawerTab::Transfers,
                Icon::Transfer,
                wb.drawer_tab_transfers,
                transfer_count,
            ),
            (
                BottomDrawerTab::Forwards,
                Icon::Forward,
                wb.drawer_tab_forwards,
                forward_count,
            ),
            (
                BottomDrawerTab::Blocks,
                Icon::Terminal,
                wb.drawer_tab_blocks,
                block_count,
            ),
        ];
        if self.command_history_enabled() {
            tabs_meta.push((
                BottomDrawerTab::History,
                Icon::Clock,
                wb.drawer_tab_history,
                0,
            ));
        }
        if self.active.is_some_and(|id| self.files.can_browse(id))
            || active == BottomDrawerTab::Files
        {
            tabs_meta.push((BottomDrawerTab::Files, Icon::Folder, wb.drawer_tab_files, 0));
        }

        let mut tab_strip = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .flex_1()
            .min_w_0()
            .overflow_hidden();

        // The Files page puts its commands in this same row. When the names of the pages
        // would not leave room for them, the other pages keep only their icons, so the
        // header stays one row whichever page is open.
        let icon_room = metrics.hit_target() + metrics.space(spacing::HAIRLINE);
        let gap = metrics.space(spacing::HAIRLINE);
        let named = |label: &str, badge: usize| {
            let text = if badge > 0 {
                format!("{label} ({badge})")
            } else {
                label.to_owned()
            };
            compact_button_room(&text, metrics) + gap
        };
        let frame = icon_room * 2.0
            + metrics.space(spacing::TIGHT) * 2.0
            + metrics.space(spacing::HALF) * 2.0
            + gap * 2.0;
        let width = (self.viewport_width - self.workbench_left_inline_width()).max(px(0.0)) - frame;
        let all_named = tabs_meta.iter().fold(px(0.0), |sum, (_, _, label, badge)| {
            sum + named(label, *badge)
        });
        let browsable = self.active.filter(|id| self.files.can_browse(*id));
        let commands = browsable.map_or(px(0.0), |id| self.files_drawer_bar_room(id));
        let icons_only = all_named + commands > width;
        let tabs_width = tabs_meta
            .iter()
            .fold(px(0.0), |sum, (tab, _, label, badge)| {
                sum + if icons_only && *tab != active {
                    if *badge > 0 {
                        named(&badge.to_string(), 0)
                    } else {
                        icon_room
                    }
                } else {
                    named(label, *badge)
                }
            });

        for (tab, icon, label, badge) in tabs_meta {
            let selected = tab == active;
            if icons_only && !selected {
                let selector = format!("drawer.tab.{}", tab.id());
                let button = if badge > 0 {
                    components::icon_label_button_sized(
                        icon,
                        SharedString::from(badge.to_string()),
                        Variant::Ghost,
                        components::ButtonSize::Compact,
                        metrics,
                    )
                } else {
                    components::icon_only_button(icon, metrics).w(metrics.hit_target())
                };
                tab_strip = tab_strip.child(
                    button
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .flex_none()
                        .h(metrics.hit_target())
                        .tooltip(components::tooltip(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_bottom_drawer_tab(tab, cx);
                        })),
                );
                continue;
            }
            let text = if badge > 0 {
                format!("{label} ({badge})")
            } else {
                label.to_owned()
            };
            let selector = format!("drawer.tab.{}", tab.id());
            tab_strip = tab_strip.child(
                components::icon_label_button_sized(
                    icon,
                    SharedString::from(text),
                    if selected {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .h(metrics.hit_target())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_bottom_drawer_tab(tab, cx);
                })),
            );
        }

        let max_icon = if self.bottom_drawer.maximized {
            Icon::Restore
        } else {
            Icon::Maximize
        };
        let max_tip = if self.bottom_drawer.maximized {
            wb.drawer_restore
        } else {
            wb.drawer_maximize
        };
        let files = browsable
            .filter(|_| active == BottomDrawerTab::Files)
            .map(|id| self.files_toolbar_controls(id, None, width - tabs_width, cx));

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .min_h(metrics.scale(DRAWER_HEADER_HEIGHT))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .bg(theme::swatch(palette::CHROME))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "bottom_drawer.header".to_owned())
            .child(tab_strip)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .when_some(files, |actions, controls| {
                        actions.child(controls).child(
                            components::divider_vertical(metrics).mx(metrics.space(spacing::HALF)),
                        )
                    })
                    .child(
                        components::icon_only_button(max_icon, metrics)
                            .id("drawer.maximize")
                            .debug_selector(|| "drawer.maximize".to_owned())
                            .size(metrics.hit_target())
                            .tooltip(components::tooltip(max_tip))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.bottom_drawer.toggle_maximized();
                                cx.notify();
                            })),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .id("drawer.close")
                            .debug_selector(|| "drawer.close".to_owned())
                            .size(metrics.hit_target())
                            .tooltip(components::tooltip(wb.drawer_close))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_bottom_drawer(cx);
                            })),
                    ),
            )
    }

    fn bottom_drawer_transfers_body(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let state = self.workspace.state(Destination::Transfers);
        let list = match state {
            SectionState::Populated => return self.transfer_center(cx),
            SectionState::Empty => div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::SNUG))
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .bg(theme::swatch(palette::SURFACE))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "transfers.empty".to_owned())
                .child(crate::app::icons::icon(
                    Icon::Transfer,
                    metrics.icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(
                            div()
                                .text_size(metrics.body_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(self.strings().empty_transfers_title)),
                        )
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(self.strings().empty_transfers_body)),
                        ),
                ),
            SectionState::Loading | SectionState::Failed => {
                let (leading, title, body) = match state {
                    SectionState::Loading => (
                        components::attention_dot(Tone::Warning, metrics),
                        self.strings().loading_title.to_owned(),
                        self.strings().loading_body.to_owned(),
                    ),
                    _ => {
                        let detail = self.workspace.failure(Destination::Transfers).map_or_else(
                            || self.strings().loading_body.to_owned(),
                            |f| f.reason().to_owned(),
                        );
                        (
                            crate::app::icons::icon(
                                Icon::AlertCircle,
                                metrics.icon_size(),
                                Tone::Danger.text(),
                            )
                            .into_any_element(),
                            self.strings().failed_title.to_owned(),
                            detail,
                        )
                    }
                };
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .px(metrics.space(spacing::SNUG))
                    .py(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch(palette::SURFACE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .debug_selector(|| "state.card".to_owned())
                    .child(leading)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(
                                div()
                                    .text_size(metrics.body_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(title)),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(body)),
                            ),
                    )
            }
        };
        div()
            .id("drawer.transfers.scroll")
            .debug_selector(|| "drawer.transfers".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .child(list)
    }

    fn bottom_drawer_forwards_body(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let active_is_ssh = self
            .active
            .and_then(|id| self.workspace.session(id))
            .is_some_and(|session| matches!(session.kind(), SessionKind::Remote { .. }));

        let ssh_hint =
            (self.shows_terminal(self.workspace.destination()) && !active_is_ssh).then(|| {
                components::callout_frame(Tone::Info, "drawer.forwards.ssh_hint", metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .child(components::line_text(wb.drawer_ssh_required_hint)),
                )
            });

        let live_list = self.forward_list_active();
        let body = self.forward_rows(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .when(live_list, |el| el.flex_1().min_h_0().overflow_hidden())
                .when(!live_list, |el| el.flex_none()),
            cx,
        );
        div()
            .id("drawer.forwards.scroll")
            .debug_selector(|| "drawer.forwards".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when(live_list, |el| el.overflow_hidden())
            .when(!live_list, |el| el.overflow_y_scroll())
            .p(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .children(ssh_hint)
            .child(body)
    }

    fn bottom_drawer_history_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.ensure_command_history_state(cx);
        self.command_history_drawer_content(window, cx)
    }

    fn bottom_drawer_files_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let Some(id) = self.active.filter(|id| self.files.can_browse(*id)) else {
            return div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .items_center()
                .justify_center()
                .p(metrics.space(spacing::BASE))
                .debug_selector(|| "drawer.files.unavailable".to_owned())
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(wb.drawer_files_unavailable);
        };
        if !self.files_in_bottom_drawer {
            self.files_in_bottom_drawer = true;
            self.files_focused = false;
            self.right_dock
                .close(crate::app::workbench::DockTool::Files);
            self.sync_session_side_panel_from_dock();
        }
        if !self.files.is_open(id) && self.files.open(id) {
            self.ensure_files_filters(id, cx);
            self.watch_files(cx);
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .debug_selector(|| "drawer.files.body".to_owned())
            .child(self.files_view(id, window, cx))
    }
}
