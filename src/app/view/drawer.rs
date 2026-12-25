//! Non-blocking collapsible bottom workbench drawer hosting Transfers, Forwards,
//! Command Blocks, and Command History beneath the terminal workspace (R3, R4).

use gpui::prelude::*;
use gpui::{
    Context, DispatchPhase, Div, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, Stateful, Window, div, px,
};
use shellune_core::SessionKind;
use shellune_terminal::BlockStatus;

use super::ShelluneView;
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
/// Maximum preview characters shown for a command block output snippet in the drawer.
const DRAWER_BLOCK_PREVIEW_CHARS: usize = 160;
/// Maximum command blocks rendered in the drawer list.
const DRAWER_MAX_BLOCKS: usize = 60;
/// Preferred logical height while editing a port-forward rule inside the bottom drawer,
/// still clamped so the terminal keeps at least [`BottomDrawerState::TERMINAL_MIN_HEIGHT`].
const DRAWER_EDITOR_MIN_HEIGHT: f32 = 640.0;
/// Minimum logical height for a populated port-forwards list inside the bottom drawer
/// so filter controls, inline banners, and tunnel rows stay unobstructed without clipping.
const DRAWER_FORWARDS_LIST_MIN_HEIGHT: f32 = 400.0;

/// Active exit-status filter for the workspace Command Blocks browser (R4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DrawerBlockFilter {
    #[default]
    All,
    Running,
    Failed,
    Succeeded,
}

impl DrawerBlockFilter {
    fn matches(self, status: BlockStatus) -> bool {
        match self {
            Self::All => true,
            Self::Running => matches!(status, BlockStatus::Running),
            Self::Failed => matches!(status, BlockStatus::Exited(code) if code != 0),
            Self::Succeeded => matches!(status, BlockStatus::Exited(0)),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Succeeded => "succeeded",
        }
    }
}

/// Active pointer drag state for resizing the bottom drawer vertically.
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
        self.command_history_modal = None;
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
            logical_h = logical_h.max(DRAWER_FORWARDS_LIST_MIN_HEIGHT.min(max_for_panel));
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

        let header = self.bottom_drawer_header(active_tab, cx);
        let body: gpui::AnyElement = match active_tab {
            BottomDrawerTab::Transfers => self.bottom_drawer_transfers_body(cx).into_any_element(),
            BottomDrawerTab::Forwards => self.bottom_drawer_forwards_body(cx).into_any_element(),
            BottomDrawerTab::Blocks => self
                .bottom_drawer_blocks_body(window, cx)
                .into_any_element(),
            BottomDrawerTab::History => self
                .bottom_drawer_history_body(window, cx)
                .into_any_element(),
            BottomDrawerTab::Files => self.bottom_drawer_files_body(window, cx).into_any_element(),
        };

        let mut drawer = div()
            .id("bottom_drawer")
            .debug_selector(|| "bottom_drawer".to_owned())
            .track_focus(&self.bottom_drawer_focus)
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
            .map_or(0, |pane| pane.read(cx).command_blocks().len());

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
            (
                BottomDrawerTab::History,
                Icon::Clock,
                wb.drawer_tab_history,
                0,
            ),
        ];
        if self.active.is_some_and(|id| self.files.can_browse(id))
            || active == BottomDrawerTab::Files
        {
            tabs_meta.push((BottomDrawerTab::Files, Icon::Folder, wb.drawer_tab_files, 0));
        }

        let mut tab_strip = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .min_w_0();

        for (tab, icon, label, badge) in tabs_meta {
            let selected = tab == active;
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
        let ux = copy::ux_for(self.workspace.locale());
        let state = self.workspace.state(Destination::Transfers);
        let list = match state {
            SectionState::Populated => {
                let card = self.section_card(Destination::Transfers, state);
                self.rows_for(Destination::Transfers, card, cx)
            }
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
        let clear_bar = self.transfers.has_finished().then(|| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::HAIRLINE))
                .child(self.text_button(
                    SharedString::from("transfers.center.clear_finished"),
                    ux.transfers_clear_finished,
                    Variant::Secondary,
                    cx,
                    |this, cx| this.clear_finished_transfers(None, cx),
                ))
        });

        div()
            .id("drawer.transfers.scroll")
            .debug_selector(|| "drawer.transfers".to_owned())
            .track_scroll(&self.transfer_inspection.center_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .children(clear_bar)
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

        let body = if self.forwards.book().rules().is_empty()
            && self.forwards.editor().is_none()
            && self.pending_exposure.is_none()
        {
            let ux = copy::ux_for(self.workspace.locale());
            let no_hosts = self.book.hosts().is_empty();
            let action = (!no_hosts).then(|| {
                self.icon_text_button(
                    SharedString::from("forwards.new"),
                    Icon::Plus,
                    ux.fwd_new,
                    Variant::Primary,
                    cx,
                    |view, cx| view.open_forward_editor(cx),
                )
                .h(metrics.control_height())
            });
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(metrics.space(spacing::TIGHT))
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .bg(theme::swatch(palette::SURFACE))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "forwards.empty".to_owned())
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
                                .child(SharedString::from(ux.fwd_empty_title)),
                        )
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(if no_hosts {
                                    ux.fwd_no_hosts
                                } else {
                                    ux.fwd_empty_body
                                })),
                        ),
                )
                .children(action)
        } else {
            self.forward_rows(
                div().flex().flex_col().gap(metrics.space(spacing::TIGHT)),
                cx,
            )
        };

        div()
            .id("drawer.forwards.scroll")
            .debug_selector(|| "drawer.forwards".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .children(ssh_hint)
            .child(body)
    }

    fn bottom_drawer_blocks_body(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let strings = self.strings();
        let active_pane = self.active.and_then(|id| self.pane_for(id)).cloned();
        let all_blocks = active_pane
            .as_ref()
            .map(|pane| pane.read(cx).command_blocks())
            .unwrap_or_default();

        let root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "drawer.blocks".to_owned());

        if all_blocks.is_empty() {
            return root.p(metrics.space(spacing::SNUG)).child(
                components::empty_state(
                    Icon::Terminal,
                    wb.drawer_tab_blocks,
                    Some(SharedString::from(strings.terminal_blocks_empty)),
                    None,
                    metrics,
                )
                .debug_selector(|| "drawer.blocks.empty".to_owned()),
            );
        }

        let total_count = all_blocks.len();
        let running_count = all_blocks
            .iter()
            .filter(|b| DrawerBlockFilter::Running.matches(b.status))
            .count();
        let failed_count = all_blocks
            .iter()
            .filter(|b| DrawerBlockFilter::Failed.matches(b.status))
            .count();
        let succeeded_count = all_blocks
            .iter()
            .filter(|b| DrawerBlockFilter::Succeeded.matches(b.status))
            .count();

        let active_filter = self.drawer_blocks_filter;
        let filters = [
            (DrawerBlockFilter::All, wb.blocks_filter_all, total_count),
            (
                DrawerBlockFilter::Running,
                wb.blocks_filter_running,
                running_count,
            ),
            (
                DrawerBlockFilter::Failed,
                wb.blocks_filter_failed,
                failed_count,
            ),
            (
                DrawerBlockFilter::Succeeded,
                wb.blocks_filter_succeeded,
                succeeded_count,
            ),
        ];

        let mut filter_bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::HAIRLINE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CHROME))
            .debug_selector(|| "drawer.blocks.filters".to_owned());
        for (filter, label, count) in filters {
            let selected = filter == active_filter;
            let text = format!("{label} ({count})");
            let selector = format!("drawer.blocks.filter.{}", filter.id());
            filter_bar = filter_bar.child(
                components::compact_button(
                    SharedString::from(text),
                    if selected {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .h(metrics.hit_target())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.drawer_blocks_filter = filter;
                    cx.notify();
                })),
            );
        }

        let filtered: Vec<shellune_terminal::CommandBlock> = all_blocks
            .into_iter()
            .rev()
            .filter(|b| active_filter.matches(b.status))
            .take(DRAWER_MAX_BLOCKS)
            .collect();

        if filtered.is_empty() {
            return root.child(filter_bar).child(
                div().flex_1().p(metrics.space(spacing::SNUG)).child(
                    components::empty_state(
                        Icon::Terminal,
                        wb.drawer_tab_blocks,
                        Some(SharedString::from(wb.blocks_filter_empty)),
                        None,
                        metrics,
                    )
                    .debug_selector(|| "drawer.blocks.filter_empty".to_owned()),
                ),
            );
        }

        let selected_block = self
            .drawer_blocks_selected
            .and_then(|sel| filtered.iter().find(|b| b.id == sel))
            .or_else(|| filtered.first())
            .cloned();
        let selected_id = selected_block.as_ref().map(|b| b.id);

        let mut list = div()
            .id("drawer.blocks.scroll")
            .debug_selector(|| "drawer.blocks.list".to_owned())
            .track_scroll(&self.bottom_drawer_blocks_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE));

        for (index, block) in filtered.iter().enumerate() {
            let block_id = block.id;
            let is_selected = selected_id == Some(block_id);
            let (tone, badge) = match block.status {
                BlockStatus::Running => (Tone::Accent, "...".to_owned()),
                BlockStatus::Exited(0) => (Tone::Positive, "0".to_owned()),
                BlockStatus::Exited(code) => (Tone::Danger, format!("{code}")),
                BlockStatus::Unknown => (Tone::Neutral, "?".to_owned()),
            };
            let cmd_text = if block.command.trim().is_empty() {
                "(empty)".to_owned()
            } else {
                block.command.trim().to_owned()
            };
            let preview: String = block
                .output
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("")
                .chars()
                .take(DRAWER_BLOCK_PREVIEW_CHARS)
                .collect();
            let output_for_copy = block.output.clone();
            let output_for_ai = block.output.clone();
            let cmd_for_ai = cmd_text.clone();
            let cwd_for_ai = block.cwd.clone();
            let exit_code_for_ai = match block.status {
                BlockStatus::Exited(code) => Some(code),
                _ => None,
            };
            let pane_for_rerun = active_pane.clone();

            list = list.child(
                div()
                    .id(SharedString::from(format!("drawer.block.{index}")))
                    .debug_selector(move || format!("drawer.block.{index}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_small())
                    .cursor_pointer()
                    .bg(theme::swatch(if is_selected {
                        palette::SURFACE_SELECTED
                    } else {
                        palette::SURFACE
                    }))
                    .border_1()
                    .border_color(theme::swatch(if is_selected {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.drawer_blocks_selected = Some(block_id);
                        this.drawer_blocks_detail_scroll
                            .set_offset(Default::default());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(components::chip(SharedString::from(badge), tone, metrics))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(crate::app::terminal::monospace_family())
                                            .text_size(metrics.caption_size())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(SharedString::from(cmd_text)),
                                    )
                                    .when(!preview.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .text_size(metrics.caption_size())
                                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                                .child(SharedString::from(preview)),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(
                                components::icon_only_button(Icon::Play, metrics)
                                    .id(SharedString::from(format!("drawer.block.rerun.{index}")))
                                    .debug_selector(move || format!("drawer.block.rerun.{index}"))
                                    .size(metrics.hit_target())
                                    .tooltip(components::tooltip(
                                        copy::terminal_ops_ux::terminal_ops_ux_for(locale)
                                            .history_run,
                                    ))
                                    .on_click(cx.listener(move |_this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(pane) = pane_for_rerun.as_ref() {
                                            pane.update(cx, |pane, cx| {
                                                pane.rerun_block(block_id, cx);
                                            });
                                        }
                                    })),
                            )
                            .child(
                                components::icon_only_button(Icon::Copy, metrics)
                                    .id(SharedString::from(format!("drawer.block.copy.{index}")))
                                    .debug_selector(move || format!("drawer.block.copy.{index}"))
                                    .size(metrics.hit_target())
                                    .tooltip(components::tooltip(strings.terminal_copy))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            output_for_copy.clone(),
                                        ));
                                        this.toast(
                                            Tone::Positive,
                                            copy::ux().toast_copied,
                                            None,
                                            cx,
                                        );
                                    })),
                            )
                            .when(self.ai_enabled, |row| {
                                row.child(
                                    components::icon_only_button(Icon::Sparkle, metrics)
                                        .id(SharedString::from(format!(
                                            "drawer.block.ask_ai.{index}"
                                        )))
                                        .debug_selector(move || {
                                            format!("drawer.block.ask_ai.{index}")
                                        })
                                        .size(metrics.hit_target())
                                        .tooltip(components::tooltip(wb.history_ask_ai))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.ai_attach_command_block(
                                                shellune_ai::CommandBlockContext {
                                                    command: cmd_for_ai.clone(),
                                                    output: output_for_ai.clone(),
                                                    exit_code: exit_code_for_ai,
                                                    cwd: cwd_for_ai.clone(),
                                                    unredacted: false,
                                                },
                                                cx,
                                            );
                                            this.open_ai_panel(cx);
                                        })),
                                )
                            }),
                    ),
            );
        }

        let detail =
            self.bottom_drawer_block_detail(selected_block.as_ref(), active_pane.as_ref(), cx);

        let wide = f32::from(window.viewport_size().width) >= 780.0;
        let split = if wide {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(gpui::relative(0.42))
                        .min_w_0()
                        .min_h_0()
                        .border_r_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .child(list),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(detail),
                )
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .h(gpui::relative(0.45))
                        .min_h_0()
                        .border_b_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .child(list),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(detail),
                )
        };

        root.child(filter_bar).child(split)
    }

    fn bottom_drawer_block_detail(
        &self,
        block: Option<&shellune_terminal::CommandBlock>,
        active_pane: Option<&gpui::Entity<crate::app::terminal::TerminalPane>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let Some(block) = block else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p(metrics.space(spacing::SNUG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "drawer.blocks.detail.empty".to_owned())
                .child(wb.blocks_select_hint);
        };

        let block_id = block.id;
        let (tone, badge) = match block.status {
            BlockStatus::Running => (Tone::Accent, wb.blocks_filter_running.to_owned()),
            BlockStatus::Exited(0) => (Tone::Positive, "0".to_owned()),
            BlockStatus::Exited(code) => (Tone::Danger, format!("{code}")),
            BlockStatus::Unknown => (Tone::Neutral, "?".to_owned()),
        };
        let duration_label = block.duration.map(|d| {
            let ms = d.as_millis();
            if ms < 1_000 {
                format!("{ms}ms")
            } else {
                format!("{:.2}s", d.as_secs_f64())
            }
        });
        let cmd_text = if block.command.trim().is_empty() {
            "(empty)".to_owned()
        } else {
            block.command.trim().to_owned()
        };
        let copy_cmd = block.copy_part(shellune_terminal::CopyPart::Command);
        let copy_out = block.copy_part(shellune_terminal::CopyPart::Output);
        let copy_both = block.copy_part(shellune_terminal::CopyPart::Both);
        let rerun_reason = active_pane.and_then(|pane| pane.read(cx).rerun_block_reason(block_id));
        let can_rerun = rerun_reason.is_none();
        let pane_for_jump = active_pane.cloned();
        let pane_for_rerun = active_pane.cloned();
        let cmd_for_ai = cmd_text.clone();
        let out_for_ai = block.output.clone();
        let cwd_for_ai = block.cwd.clone();
        let exit_code_for_ai = match block.status {
            BlockStatus::Exited(code) => Some(code),
            _ => None,
        };
        let cmd_for_snippet = cmd_text.clone();
        let cmd_for_runbook = cmd_text.clone();
        let out_for_runbook = block.output.clone();
        let cwd_for_runbook = block.cwd.clone();

        let actions = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "drawer.blocks.detail.actions".to_owned())
            .child(
                components::icon_label_button_sized(
                    Icon::ArrowUp,
                    wb.blocks_jump,
                    Variant::Secondary,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("drawer.blocks.detail.jump")
                .debug_selector(|| "drawer.blocks.detail.jump".to_owned())
                .h(metrics.hit_target())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(pane) = pane_for_jump.as_ref() {
                        let jumped = pane.update(cx, |pane, cx| pane.jump_to_block(block_id, cx));
                        if jumped {
                            let focus = pane.read(cx).focus_handle().clone();
                            window.focus(&focus);
                        } else {
                            let wb = copy::workbench_ux::workbench_ux_for(this.workspace.locale());
                            this.toast(Tone::Neutral, wb.blocks_jump_not_found, None, cx);
                        }
                    }
                })),
            )
            .child({
                let btn = components::icon_label_button_sized(
                    Icon::Play,
                    ops.history_run,
                    Variant::Primary,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("drawer.blocks.detail.rerun")
                .debug_selector(|| "drawer.blocks.detail.rerun".to_owned())
                .h(metrics.hit_target())
                .when(!can_rerun, |b| b.opacity(0.45))
                .when_some(rerun_reason, |b, reason| {
                    b.tooltip(components::tooltip(reason))
                });
                if can_rerun {
                    btn.on_click(cx.listener(move |_this, _, _, cx| {
                        if let Some(pane) = pane_for_rerun.as_ref() {
                            pane.update(cx, |pane, cx| pane.rerun_block(block_id, cx));
                        }
                    }))
                } else {
                    btn
                }
            })
            .child(
                components::compact_button(wb.blocks_copy_command, Variant::Ghost, metrics)
                    .id("drawer.blocks.detail.copy_cmd")
                    .debug_selector(|| "drawer.blocks.detail.copy_cmd".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_cmd.clone()));
                        this.toast(Tone::Positive, copy::ux().toast_copied, None, cx);
                    })),
            )
            .child(
                components::compact_button(wb.blocks_copy_output, Variant::Ghost, metrics)
                    .id("drawer.blocks.detail.copy_out")
                    .debug_selector(|| "drawer.blocks.detail.copy_out".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_out.clone()));
                        this.toast(Tone::Positive, copy::ux().toast_copied, None, cx);
                    })),
            )
            .child(
                components::compact_button(wb.blocks_copy_both, Variant::Ghost, metrics)
                    .id("drawer.blocks.detail.copy_both")
                    .debug_selector(|| "drawer.blocks.detail.copy_both".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_both.clone()));
                        this.toast(Tone::Positive, copy::ux().toast_copied, None, cx);
                    })),
            )
            .when(self.ai_enabled, |bar| {
                bar.child(
                    components::icon_label_button_sized(
                        Icon::Sparkle,
                        wb.history_ask_ai,
                        Variant::Secondary,
                        components::ButtonSize::Compact,
                        metrics,
                    )
                    .id("drawer.blocks.detail.ask_ai")
                    .debug_selector(|| "drawer.blocks.detail.ask_ai".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ai_attach_command_block(
                            shellune_ai::CommandBlockContext {
                                command: cmd_for_ai.clone(),
                                output: out_for_ai.clone(),
                                exit_code: exit_code_for_ai,
                                cwd: cwd_for_ai.clone(),
                                unredacted: false,
                            },
                            cx,
                        );
                        this.open_ai_panel(cx);
                    })),
                )
            })
            .child(
                components::icon_label_button_sized(
                    Icon::Star,
                    wb.blocks_save_snippet,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("drawer.blocks.detail.save_snippet")
                .debug_selector(|| "drawer.blocks.detail.save_snippet".to_owned())
                .h(metrics.hit_target())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.history_save_as_snippet(&cmd_for_snippet, cx);
                })),
            )
            .when(self.notes_enabled, |bar| {
                bar.child(
                    components::icon_label_button_sized(
                        Icon::File,
                        wb.blocks_save_runbook,
                        Variant::Ghost,
                        components::ButtonSize::Compact,
                        metrics,
                    )
                    .id("drawer.blocks.detail.save_runbook")
                    .debug_selector(|| "drawer.blocks.detail.save_runbook".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_note_draft_from_command_block(
                            cmd_for_runbook.clone(),
                            out_for_runbook.clone(),
                            exit_code_for_ai,
                            cwd_for_runbook.clone(),
                            cx,
                        );
                    })),
                )
            });

        let mut output_container = div()
            .id("drawer.blocks.detail.output")
            .debug_selector(|| "drawer.blocks.detail.output".to_owned())
            .track_scroll(&self.drawer_blocks_detail_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::SURFACE))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY));

        if block.output.is_empty() {
            output_container = output_container.child(
                div()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(wb.blocks_no_output),
            );
        } else {
            for (line_idx, line) in block.output.lines().enumerate() {
                output_container = output_container.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .debug_selector(move || format!("drawer.blocks.detail.line.{line_idx}"))
                        .child(SharedString::from(line.to_owned())),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "drawer.blocks.detail".to_owned())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::chip(SharedString::from(badge), tone, metrics))
                    .when_some(duration_label, |row, dur| {
                        row.child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(dur)),
                        )
                    })
                    .when_some(block.cwd.clone(), |row, cwd| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(cwd)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "drawer.blocks.detail.command".to_owned())
                    .child(SharedString::from(cmd_text)),
            )
            .child(actions)
            .when(block.output_omitted, |col| {
                col.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .child(wb.blocks_output_omitted),
                )
            })
            .child(output_container)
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

    #[cfg(test)]
    pub(crate) fn drawer_blocks_filtered_count_for_test(&self, cx: &gpui::App) -> usize {
        let filter = self.drawer_blocks_filter;
        self.active
            .and_then(|id| self.pane_for(id))
            .map(|pane| {
                pane.read(cx)
                    .command_blocks()
                    .into_iter()
                    .filter(|b| filter.matches(b.status))
                    .count()
            })
            .unwrap_or(0)
    }
}
