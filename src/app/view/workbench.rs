//! Unified IDE-style left workbench sidebar, concurrent multi-panel right dock,
//! and fixed unified terminal bottom status bar (R2, R3, R4).

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, DispatchPhase, Div, EntityInputHandler as _, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollStrategy, SharedString, Stateful,
    Window, div, px, uniform_list,
};
use shellune_core::{HostId, ProtocolKind, SessionId, SplitAxis};

use super::shell::{NoticeForm, notice_badge};
use super::{SessionSidePanel, ShelluneView};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::copy::workbench_ux::workbench_ux_for;
use crate::app::hosts::{QuickTarget, parse_quick_target};
use crate::app::icons::{self, Icon};
use crate::app::nav::Destination;
use crate::app::terminal::SHELL_BAR_HEIGHT;
use crate::app::theme::{self, Elevated as _, Tone, palette, spacing};
use crate::app::workbench::{
    BottomDrawerTab, DockTool, RightDockLayout, RightDockState, WorkbenchLeftMode,
    WorkbenchLeftState, WorkbenchRegion, step_workbench_region,
};

/// Unit scale constant for computing the active metrics scale factor.
const SCALE_UNIT: f32 = 1.0;
/// Subtle border opacity separating the left workbench sidebar from the workspace canvas.
const SIDEBAR_BORDER_ALPHA: f32 = 0.55;
/// Width of the draggable divider between right-dock panels, before scaling.
const DOCK_DIVIDER_BAND: f32 = 6.0;
/// Crisp 1px divider line inside the right-dock split handle.
const DOCK_DIVIDER_LINE: f32 = 1.0;
/// Width of the narrow-window floating left sidebar overlay, before scaling.
const OVERLAY_SIDEBAR_WIDTH: f32 = 264.0;
/// Height of the compact primary navigation strip at the top of the expanded sidebar, before scaling.
const COMPACT_NAV_STRIP_HEIGHT: f32 = 34.0;
/// Maximum recent connections rendered inside the Quick Host Tree Recent section.
const QUICK_TREE_MAX_RECENT: usize = 6;
/// Uniform row height for the virtualized Quick Host Tree `uniform_list`, before scaling (R3).
const QUICK_TREE_ROW_HEIGHT: f32 = 40.0;

/// Ordered selectable target inside the Terminal Quick Host Tree (R2, R3).
#[derive(Clone, Debug, PartialEq, Eq)]
enum QuickTreeItem {
    Direct(QuickTarget),
    Shell(usize),
    Group(String),
    Connection(HostId),
}

/// One flat virtualized row in the Terminal Quick Host Tree (R3).
#[derive(Clone)]
enum QuickTreeRow {
    DirectConnect {
        target: QuickTarget,
        display: String,
        nav_index: usize,
    },
    SectionHeader {
        label: &'static str,
    },
    Shell {
        idx: usize,
        name: String,
        nav_index: usize,
    },
    GroupHeader {
        group_index: usize,
        key: String,
        label: String,
        count: usize,
        collapsed: bool,
        nav_index: usize,
    },
    Connection {
        prefix: &'static str,
        index: usize,
        id: HostId,
        protocol: ProtocolKind,
        name: String,
        target: String,
        group: Option<String>,
        connected: bool,
        favorite: bool,
        nav_index: usize,
    },
    Empty {
        label: &'static str,
    },
}

/// Which boundary of [`RightDockState`] is currently being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RightDockDragTarget {
    /// Resizes the primary docked panel horizontally.
    PrimaryWidth,
    /// Resizes the secondary docked panel horizontally in `SideBySide` mode.
    SecondaryWidth,
    /// Resizes the vertical split ratio in `Stacked` mode.
    StackedSplit,
}

/// Active pointer drag state for right-dock resizing.
#[derive(Clone, Copy, Debug)]
pub(super) struct RightDockDrag {
    pub target: RightDockDragTarget,
    pub origin_pos: f32,
    pub origin_value: f32,
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Unified Left Workbench Sidebar (R2)
    // -----------------------------------------------------------------------

    /// Whether the current destination is a full-screen tool workspace (AI, Notes, Monitor, Batch, Logs).
    pub(super) fn is_fullscreen_tool_destination(&self) -> bool {
        matches!(
            self.workspace.destination(),
            Destination::Ai
                | Destination::Notes
                | Destination::Monitor
                | Destination::Batch
                | Destination::Logs
        )
    }

    /// Resolves the active inline display mode of the unified left workbench sidebar (R2).
    pub(super) fn workbench_left_effective_mode(&self) -> WorkbenchLeftMode {
        let dest = self.workspace.destination();
        let is_terminal = self.shows_terminal(dest);
        self.workbench_left.effective_inline_mode(
            self.viewport_width,
            self.metrics(),
            is_terminal,
            self.is_fullscreen_tool_destination(),
            self.focus_mode,
            self.desktop_fullscreen.is_some(),
        )
    }

    /// Whether the unified left sidebar is currently drawn as a narrow-window overlay drawer.
    pub(super) fn workbench_left_overlay_drawn(&self) -> bool {
        self.workbench_left.overlay_drawn(
            self.viewport_width,
            self.metrics(),
            self.is_fullscreen_tool_destination(),
            self.focus_mode,
            self.desktop_fullscreen.is_some(),
        )
    }

    /// Horizontal logical width currently consumed inline by the unified left sidebar.
    pub(super) fn workbench_left_inline_width(&self) -> Pixels {
        let mode = self.workbench_left_effective_mode();
        self.metrics()
            .scale(WorkbenchLeftState::width_for_mode(mode))
    }

    /// Toggles the unified left workbench sidebar (`Ctrl/Cmd+B` or topbar button, R2).
    pub(super) fn toggle_workbench_left(&mut self, cx: &mut Context<Self>) {
        if self.focus_mode || self.desktop_fullscreen.is_some() {
            return;
        }
        let dest = self.workspace.destination();
        let is_terminal = self.shows_terminal(dest);
        self.workbench_left.toggle(
            self.viewport_width,
            self.metrics(),
            is_terminal,
            self.is_fullscreen_tool_destination(),
        );
        if is_terminal {
            let quick_tree_open = self.workbench_left_effective_mode()
                == WorkbenchLeftMode::Expanded
                || self.workbench_left_overlay_drawn();
            if quick_tree_open {
                self.focus_quick_hosts_pending = true;
                self.workbench_quick_selected = 0;
            } else {
                self.focus_quick_hosts_pending = false;
                self.pane_focus_pending = self.active;
            }
        }
        self.sync_left_sidebar_prefs();
        self.persist_preferences();
        cx.notify();
    }

    /// Explicitly sets the unified left workbench sidebar mode (`Expanded` / `Rail` / `Hidden`).
    pub(super) fn set_workbench_left_mode(
        &mut self,
        mode: WorkbenchLeftMode,
        cx: &mut Context<Self>,
    ) {
        self.workbench_left.set_mode(mode);
        if mode == WorkbenchLeftMode::Expanded
            && !self.focus_mode
            && self.desktop_fullscreen.is_none()
            && !self.is_fullscreen_tool_destination()
        {
            if self.shows_terminal(self.workspace.destination()) {
                if WorkbenchLeftState::is_narrow(self.viewport_width, self.metrics()) {
                    self.workbench_left.overlay_open = true;
                } else {
                    self.workbench_left.terminal_open = true;
                }
                self.focus_quick_hosts_pending = true;
                self.workbench_quick_selected = 0;
            } else if WorkbenchLeftState::is_narrow(self.viewport_width, self.metrics()) {
                self.workbench_left.overlay_open = true;
            }
        }
        self.sync_left_sidebar_prefs();
        self.persist_preferences();
        cx.notify();
    }

    #[cfg(test)]
    pub fn set_workbench_left_mode_for_test(
        &mut self,
        mode: WorkbenchLeftMode,
        cx: &mut Context<Self>,
    ) {
        self.set_workbench_left_mode(mode, cx);
    }

    /// Keeps legacy `home_sidebar_fold` and `workbench_left_mode_pref` synchronized with
    /// [`Self::workbench_left`].
    pub(super) fn sync_left_sidebar_prefs(&mut self) {
        match self.workbench_left.mode {
            Some(mode) => {
                self.workbench_left_mode_pref = Some(mode.id().to_owned());
                self.home_sidebar_fold = Some(mode.is_collapsed());
            }
            None => {
                self.workbench_left_mode_pref = None;
                self.home_sidebar_fold = None;
            }
        }
    }

    /// Renders the unified collapsible left workbench sidebar inline (R2).
    ///
    /// Eliminates double-sidebar stacking on Home and Settings by combining primary
    /// navigation with the page's contextual tree (Home sections/groups, Settings
    /// categories, or Terminal Quick Host Tree) inside one sidebar container.
    pub(super) fn workbench_left_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.workbench_left_overlay_drawn() {
            // While the narrow floating overlay drawer is open over Home/Settings,
            // keep the inline rail width reserved as a passive spacer so the underlying
            // page does not shift and no duplicate `nav.*`/`home.local` selectors or
            // `sidebar_place_focus` handles are mounted underneath.
            let width = self.workbench_left_inline_width();
            return (width > px(0.0)).then(|| {
                div()
                    .flex_none()
                    .w(width)
                    .h_full()
                    .bg(theme::swatch(palette::CHROME))
                    .debug_selector(|| "workbench.sidebar.overlay_spacer".to_owned())
                    .into_any_element()
            });
        }
        let mode = self.workbench_left_effective_mode();
        let on_home = self.home_is_shown();
        match mode {
            WorkbenchLeftMode::Hidden => None,
            WorkbenchLeftMode::Rail => {
                let rail = self.workbench_left_rail(cx);
                Some(if on_home {
                    self.home_entrance(rail, "startup.page.sidebar", 0)
                } else {
                    rail.into_any_element()
                })
            }
            WorkbenchLeftMode::Expanded => {
                let expanded = self.workbench_left_expanded(false, window, cx);
                Some(if on_home {
                    self.home_entrance(expanded, "startup.page.sidebar", 0)
                } else {
                    expanded.into_any_element()
                })
            }
        }
    }

    /// Renders the narrow-window floating overlay drawer for the unified left sidebar (R2).
    pub(super) fn workbench_left_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.workbench_left_overlay_drawn() {
            return None;
        }
        let metrics = self.metrics();
        let panel = self
            .workbench_left_expanded(true, window, cx)
            .w(metrics.scale(OVERLAY_SIDEBAR_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .elevation(theme::Elevation::Overlay);
        Some(
            div()
                .absolute()
                .inset_0()
                .debug_selector(|| "workbench.sidebar.overlay".to_owned())
                .flex()
                .flex_row()
                .child(
                    div()
                        .flex()
                        .h_full()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(panel),
                )
                .child(div().flex_1().h_full().bg(theme::scrim()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.workbench_left.close_overlay() {
                            cx.notify();
                        }
                    }),
                )),
        )
    }

    /// Compact 48px icon rail mode of the unified left workbench sidebar (R2).
    fn workbench_left_rail(&self, cx: &mut Context<Self>) -> Div {
        let on_home = self.home_is_shown();
        let rail = self.activity_rail(cx);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .debug_selector(move || {
                if on_home {
                    "home.sidebar.folded".to_owned()
                } else {
                    "workbench.sidebar.rail".to_owned()
                }
            })
            .child(rail)
    }

    /// Expanded 240px unified left workbench sidebar:
    /// global workspace switcher at top, contextual tree in the middle, and a
    /// bottom-pinned footer holding Settings + Vault lock + Collapse (matching Rail
    /// mode's bottom-left anchor so navigation never teleports, R2).
    fn workbench_left_expanded(
        &self,
        is_overlay: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let dest = self.workspace.destination();
        let on_home = self.home_is_shown();
        let on_settings = dest == Destination::Settings;
        let width = metrics.scale(WorkbenchLeftState::EXPANDED_WIDTH);

        let nav_strip = self.workbench_primary_nav_strip(cx);
        let footer = self.workbench_sidebar_footer(is_overlay, cx);
        let body: AnyElement = if on_home {
            let list = self
                .hosts
                .list(&self.book, &self.groups, &|id| self.record_is_open(id));
            self.home_sidebar_body(&list, window, cx).into_any_element()
        } else if on_settings {
            self.settings_navigation(self.settings_active_category(), cx)
                .w_full()
                .flex_1()
                .min_h_0()
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::TIGHT))
                .into_any_element()
        } else {
            self.workbench_quick_host_tree(cx).into_any_element()
        };

        div()
            .id("workbench.sidebar")
            .debug_selector(move || {
                if on_home {
                    "home.sidebar".to_owned()
                } else {
                    "workbench.sidebar".to_owned()
                }
            })
            .track_focus(&self.workbench_left_focus)
            .flex()
            .flex_col()
            .flex_none()
            .w(width)
            .h_full()
            .min_h_0()
            .bg(theme::swatch(palette::CHROME))
            .border_r_1()
            .border_color(theme::faded(
                theme::swatch(palette::BORDER),
                SIDEBAR_BORDER_ALPHA,
            ))
            .child(nav_strip)
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(components::HAIRLINE_WIDTH))
                    .bg(theme::swatch(palette::BORDER)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(body),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(components::HAIRLINE_WIDTH))
                    .bg(theme::swatch(palette::BORDER)),
            )
            .child(footer)
    }

    /// Compact single-row global workspace switcher at the top of the expanded left sidebar.
    ///
    /// Keeps only primary global workspaces (`Hosts`, optional `Workspace`, `AI`, `Notes`,
    /// `Batch`, `Logs`) at the top while anchoring `Settings`, optional `Vault`, and
    /// `Collapse` in [`Self::workbench_sidebar_footer`] at the bottom-left (R2).
    fn workbench_primary_nav_strip(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let ux = copy::ux_for(locale);
        let wb = workbench_ux_for(locale);
        let dest = self.workspace.destination();

        let hosts_selected = self.home_is_shown();
        let hosts_btn = components::toggle_icon_button(Icon::Server, hosts_selected, metrics)
            .id("nav.hosts")
            .debug_selector(|| "nav.hosts".to_owned())
            .size(metrics.hit_target())
            .tooltip(components::tooltip(strings.nav_hosts))
            .on_click(cx.listener(|this, _, window, cx| {
                this.workbench_left.close_overlay();
                this.select(Destination::Hosts, window, cx);
            }));

        let workspace_btn = (!self.workspace.layout().tabs().is_empty()).then(|| {
            let selected = self.shows_terminal(dest);
            components::toggle_icon_button(Icon::Terminal, selected, metrics)
                .id("nav.local")
                .debug_selector(|| "nav.local".to_owned())
                .size(metrics.hit_target())
                .tooltip(components::tooltip(wb.nav_workspace_label))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workbench_left.close_overlay();
                    this.select(Destination::LocalShells, window, cx);
                }))
        });

        let ai_btn = self.ai_enabled.then(|| {
            let ai_strings = copy::ai_for(locale);
            let selected = dest == Destination::Ai;
            components::toggle_icon_button(Icon::Sparkle, selected, metrics)
                .id("nav.ai")
                .debug_selector(|| "nav.ai".to_owned())
                .size(metrics.hit_target())
                .tooltip(components::tooltip(ai_strings.panel_title))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workbench_left.close_overlay();
                    this.select(Destination::Ai, window, cx);
                }))
        });

        let notes_btn = self.notes_enabled.then(|| {
            let notes_strings = copy::notes_for(locale);
            let selected = dest == Destination::Notes;
            components::toggle_icon_button(Icon::File, selected, metrics)
                .id("nav.notes")
                .debug_selector(|| "nav.notes".to_owned())
                .size(metrics.hit_target())
                .tooltip(components::tooltip(notes_strings.title))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workbench_left.close_overlay();
                    this.select(Destination::Notes, window, cx);
                }))
        });

        let batch_selected = dest == Destination::Batch;
        let batch_folded = self
            .batch_notice()
            .filter(|_| self.topbar_notice_form() == NoticeForm::Folded);
        let batch_btn = components::toggle_icon_button(Icon::Layers, batch_selected, metrics)
            .id("topbar.batch")
            .debug_selector(|| "topbar.batch".to_owned())
            .size(metrics.hit_target())
            .relative()
            .tooltip(components::tooltip(ux.batch_center_open))
            .when_some(batch_folded.clone(), |btn, (_, tone)| {
                btn.child(notice_badge(tone, "topbar.batch.active", metrics))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.workbench_left.close_overlay();
                if batch_folded.is_some() && this.batch.show_active_run() {
                    this.enter_batch_destination(cx);
                } else {
                    this.open_batch_library(cx);
                }
            }));

        let logs_selected = dest == Destination::Logs;
        let logs_btn = components::toggle_icon_button(Icon::TabList, logs_selected, metrics)
            .id("nav.logs")
            .debug_selector(|| "nav.logs".to_owned())
            .size(metrics.hit_target())
            .tooltip(components::tooltip(wb.nav_logs_label))
            .on_click(cx.listener(|this, _, _, cx| {
                this.workbench_left.close_overlay();
                this.open_session_logs(None, cx);
            }));

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .min_h(metrics.scale(COMPACT_NAV_STRIP_HEIGHT))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "nav.rail".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(hosts_btn)
                    .children(workspace_btn)
                    .children(ai_btn)
                    .children(notes_btn),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(batch_btn)
                    .child(logs_btn),
            )
    }

    /// Bottom-pinned footer of the expanded left sidebar anchoring `nav.settings`,
    /// conditional `topbar.vault`, and `workbench.sidebar.collapse` in the same
    /// bottom-left location as Rail mode (R2).
    fn workbench_sidebar_footer(&self, is_overlay: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = copy::ux_for(locale);
        let wb = workbench_ux_for(locale);
        let dest = self.workspace.destination();

        let settings_selected = dest == Destination::Settings;
        let (settings_tip, sync, leads_to_update) = self.settings_control_parts();
        let leads_to_sync = sync.is_some();
        let settings_btn = components::icon_label_button_sized(
            Icon::Settings,
            ux.settings_title,
            if settings_selected {
                Variant::Secondary
            } else {
                Variant::Ghost
            },
            components::ButtonSize::Compact,
            metrics,
        )
        .id("nav.settings")
        .debug_selector(|| "nav.settings".to_owned())
        .h(metrics.hit_target())
        .relative()
        .tooltip(components::tooltip(SharedString::from(settings_tip)))
        .when_some(sync, |btn, (_, tone)| {
            btn.child(notice_badge(tone, "topbar.sync", metrics))
        })
        .when(leads_to_update, |btn| {
            let tone = sync.map_or(Tone::Accent, |(_, tone)| tone);
            btn.child(notice_badge(tone, "topbar.update", metrics))
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.workbench_left.close_overlay();
            this.activate_settings_control(leads_to_sync, leads_to_update, window, cx);
        }));

        let vault_btn = self.security_topbar_lock_shown().then(|| {
            let (icon, tip, locked) = self.vault_control_parts();
            components::toggle_icon_button(icon, locked, metrics)
                .id("topbar.vault")
                .debug_selector(|| "topbar.vault".to_owned())
                .size(metrics.hit_target())
                .relative()
                .tooltip(components::tooltip(SharedString::from(tip)))
                .when(locked, |btn| {
                    btn.child(notice_badge(Tone::Warning, "topbar.vault.locked", metrics))
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workbench_left.close_overlay();
                    this.toggle_vault_lock_control(cx);
                }))
        });

        let collapse_tip = if is_overlay {
            wb.sidebar_hide
        } else {
            wb.sidebar_collapse_rail
        };
        let collapse_btn = components::icon_only_button(Icon::ChevronLeft, metrics)
            .id("workbench.sidebar.collapse")
            .debug_selector(|| "workbench.sidebar.collapse".to_owned())
            .size(metrics.hit_target())
            .tooltip(components::tooltip(collapse_tip))
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_overlay {
                    this.workbench_left.close_overlay();
                    cx.notify();
                } else {
                    this.toggle_workbench_left(cx);
                }
            }));

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .min_h(metrics.scale(COMPACT_NAV_STRIP_HEIGHT))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "workbench.sidebar.footer".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(settings_btn)
                    .children(vault_btn),
            )
            .child(collapse_btn)
    }

    /// Quick Host Tree rendered inside the unified left sidebar while in terminal views (R2, R3).
    ///
    /// Virtualized with `uniform_list` (no host count cap), covering all 5 protocols
    /// (SSH, RDP, VNC, Serial, Telnet), Favorites, Local Shells, Recent, collapsible groups,
    /// inline `user@host[:port]` direct connect, and keyboard new-tab/split-connect.
    fn workbench_quick_host_tree(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let raw_query = self
            .workbench_quick_search
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let query = raw_query.to_lowercase();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .px(metrics.space(spacing::TIGHT))
            .pt(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(wb.sidebar_hosts_title),
            );

        let search_box = div()
            .flex_none()
            .px(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::TIGHT))
            .debug_selector(|| "workbench.quick_hosts.search".to_owned())
            .child(self.workbench_quick_search.clone());

        let vault_hint = self.vault_locked().then(|| {
            div()
                .flex_none()
                .mx(metrics.space(spacing::TIGHT))
                .mb(metrics.space(spacing::TIGHT))
                .p(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .bg(Tone::Warning.chip_background())
                .text_size(metrics.caption_size())
                .text_color(Tone::Warning.text())
                .debug_selector(|| "workbench.quick_hosts.vault_locked".to_owned())
                .child(wb.sidebar_vault_locked_hint)
        });

        let mut rows: Vec<QuickTreeRow> = Vec::new();
        // Parallel list of (QuickTreeItem, row_index_in_rows) for keyboard navigation & scroll-to-item.
        let mut nav_items: Vec<(QuickTreeItem, usize)> = Vec::new();

        // 0. Inline direct connect (`user@host[:port]`) when search input parses cleanly.
        if let Some(target) = parse_quick_target(&raw_query) {
            let nav_index = nav_items.len();
            let row_index = rows.len();
            let display = match target.port {
                Some(port) => format!("{}@{}:{port}", target.user, target.host),
                None => format!("{}@{}", target.user, target.host),
            };
            nav_items.push((QuickTreeItem::Direct(target.clone()), row_index));
            rows.push(QuickTreeRow::DirectConnect {
                target,
                display,
                nav_index,
            });
        }

        // Helper matching a ConnectionRecord against the active quick-tree query.
        let record_matches = |record: &shellune_core::ConnectionRecord| -> bool {
            if query.is_empty() {
                return true;
            }
            record.matches(&query)
                || record
                    .group_text()
                    .is_some_and(|g| g.to_lowercase().contains(&query))
        };

        // 1. Favorites across all 5 protocols
        let favorite_records: Vec<shellune_core::ConnectionRecord> = self
            .book
            .favorites()
            .iter()
            .filter_map(|id| self.book.connection(*id))
            .filter(&record_matches)
            .collect();
        if !favorite_records.is_empty() {
            rows.push(QuickTreeRow::SectionHeader {
                label: wb.sidebar_favorites_group,
            });
            for (index, record) in favorite_records.into_iter().enumerate() {
                let nav_index = nav_items.len();
                let row_index = rows.len();
                let id = record.id();
                nav_items.push((QuickTreeItem::Connection(id), row_index));
                rows.push(QuickTreeRow::Connection {
                    prefix: "favorite",
                    index,
                    id,
                    protocol: record.protocol(),
                    name: record.name().to_owned(),
                    target: record.target(),
                    group: record.group_text(),
                    connected: self.record_is_open(id),
                    favorite: true,
                    nav_index,
                });
            }
        }

        // 2. Local shells quick launch
        let matching_shells: Vec<(usize, String)> = self
            .workspace
            .shells()
            .iter()
            .enumerate()
            .filter(|(_, shell)| query.is_empty() || shell.name().to_lowercase().contains(&query))
            .map(|(idx, shell)| (idx, shell.name().to_owned()))
            .collect();
        if !matching_shells.is_empty() {
            rows.push(QuickTreeRow::SectionHeader {
                label: wb.sidebar_local_shells_group,
            });
            for (idx, name) in matching_shells {
                let nav_index = nav_items.len();
                let row_index = rows.len();
                nav_items.push((QuickTreeItem::Shell(idx), row_index));
                rows.push(QuickTreeRow::Shell {
                    idx,
                    name,
                    nav_index,
                });
            }
        }

        // 3. Recent connections across all 5 protocols (when query is empty)
        if query.is_empty() {
            let recent_records: Vec<shellune_core::ConnectionRecord> = self
                .book
                .recent_records()
                .into_iter()
                .map(|(record, _, _)| record)
                .take(QUICK_TREE_MAX_RECENT)
                .collect();
            if !recent_records.is_empty() {
                rows.push(QuickTreeRow::SectionHeader {
                    label: wb.sidebar_recent_group,
                });
                for (index, record) in recent_records.into_iter().enumerate() {
                    let nav_index = nav_items.len();
                    let row_index = rows.len();
                    let id = record.id();
                    nav_items.push((QuickTreeItem::Connection(id), row_index));
                    rows.push(QuickTreeRow::Connection {
                        prefix: "recent",
                        index,
                        id,
                        protocol: record.protocol(),
                        name: record.name().to_owned(),
                        target: record.target(),
                        group: record.group_text(),
                        connected: self.record_is_open(id),
                        favorite: self.book.is_favorite(id),
                        nav_index,
                    });
                }
            }
        }

        // 4. All saved connections across all 5 protocols, grouped with collapsible headers,
        //    with NO 40-host cap (virtualized via uniform_list).
        let mut all_matching: Vec<(shellune_core::ConnectionRecord, Option<String>)> = self
            .book
            .records()
            .into_iter()
            .filter(&record_matches)
            .map(|record| {
                let group = record.group_text().filter(|g| !g.trim().is_empty());
                (record, group)
            })
            .collect();
        all_matching.sort_by(|a, b| match (&a.1, &b.1) {
            (Some(ga), Some(gb)) => ga
                .to_lowercase()
                .cmp(&gb.to_lowercase())
                .then_with(|| a.0.name().to_lowercase().cmp(&b.0.name().to_lowercase())),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.0.name().to_lowercase().cmp(&b.0.name().to_lowercase()),
        });

        rows.push(QuickTreeRow::SectionHeader {
            label: wb.sidebar_all_hosts_group,
        });
        if all_matching.is_empty() {
            rows.push(QuickTreeRow::Empty {
                label: wb.sidebar_empty_hosts,
            });
        } else {
            // Group records preserving sorted order so each group gets a collapsible header.
            let mut grouped: Vec<(Option<String>, Vec<shellune_core::ConnectionRecord>)> =
                Vec::new();
            for (record, group) in all_matching {
                if let Some((last_group, items)) = grouped.last_mut()
                    && *last_group == group
                {
                    items.push(record);
                    continue;
                }
                grouped.push((group, vec![record]));
            }
            let has_named_groups = grouped.iter().any(|(group, _)| group.is_some());
            let mut host_index: usize = 0;
            let mut group_index: usize = 0;
            for (group, records) in grouped {
                let collapsed = if let Some(group_label) = group.as_deref() {
                    let key = group_label.to_owned();
                    let is_collapsed =
                        query.is_empty() && self.workbench_quick_collapsed_groups.contains(&key);
                    let nav_index = nav_items.len();
                    let row_index = rows.len();
                    nav_items.push((QuickTreeItem::Group(key.clone()), row_index));
                    rows.push(QuickTreeRow::GroupHeader {
                        group_index,
                        key,
                        label: group_label.to_owned(),
                        count: records.len(),
                        collapsed: is_collapsed,
                        nav_index,
                    });
                    group_index += 1;
                    is_collapsed
                } else if has_named_groups {
                    let key = String::new();
                    let is_collapsed =
                        query.is_empty() && self.workbench_quick_collapsed_groups.contains(&key);
                    let nav_index = nav_items.len();
                    let row_index = rows.len();
                    nav_items.push((QuickTreeItem::Group(key.clone()), row_index));
                    rows.push(QuickTreeRow::GroupHeader {
                        group_index,
                        key,
                        label: wb.sidebar_ungrouped_group.to_owned(),
                        count: records.len(),
                        collapsed: is_collapsed,
                        nav_index,
                    });
                    group_index += 1;
                    is_collapsed
                } else {
                    false
                };

                if collapsed {
                    continue;
                }
                for record in records {
                    let nav_index = nav_items.len();
                    let row_index = rows.len();
                    let id = record.id();
                    nav_items.push((QuickTreeItem::Connection(id), row_index));
                    rows.push(QuickTreeRow::Connection {
                        prefix: "host",
                        index: host_index,
                        id,
                        protocol: record.protocol(),
                        name: record.name().to_owned(),
                        target: record.target(),
                        group: group.clone(),
                        connected: self.record_is_open(id),
                        favorite: self.book.is_favorite(id),
                        nav_index,
                    });
                    host_index += 1;
                }
            }
        }

        let selected_nav = if nav_items.is_empty() {
            0
        } else {
            self.workbench_quick_selected.min(nav_items.len() - 1)
        };
        let row_height = metrics
            .scale(QUICK_TREE_ROW_HEIGHT)
            .max(metrics.hit_target());
        let rows_rc = std::rc::Rc::new(rows);
        let row_count = rows_rc.len();
        let weak = cx.entity().downgrade();
        let direct_split_tip = wb.sidebar_open_split;

        let list = uniform_list(
            "workbench.quick_hosts.list",
            row_count,
            move |range, _window, _cx| {
                let mut items = Vec::with_capacity(range.len());
                for row_idx in range {
                    let row = &rows_rc[row_idx];
                    items.push(quick_tree_row_element(
                        row,
                        selected_nav,
                        row_height,
                        metrics,
                        wb,
                        direct_split_tip,
                        &weak,
                    ));
                }
                items
            },
        )
        .track_scroll(self.workbench_quick_list.clone())
        .flex_1()
        .h_full()
        .w_full()
        .min_h_0()
        .px(metrics.space(spacing::TIGHT))
        .pb(metrics.space(spacing::BASE))
        .debug_selector(|| "workbench.quick_hosts.list".to_owned());

        let list_wrap = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(list);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "workbench.quick_hosts".to_owned())
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if this
                    .workbench_quick_search
                    .update(cx, |field, cx| field.marked_text_range(window, cx))
                    .is_some()
                {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let modifiers = &event.keystroke.modifiers;
                let mac = crate::app::nav::Platform::current() == crate::app::nav::Platform::MacOs;
                let primary = if mac {
                    modifiers.platform
                } else {
                    modifiers.control
                };
                let split_axis = if modifiers.alt || (primary && modifiers.shift) {
                    Some(SplitAxis::TopBottom)
                } else if modifiers.shift || primary {
                    Some(SplitAxis::LeftRight)
                } else {
                    None
                };
                match key {
                    "down" if !nav_items.is_empty() => {
                        this.workbench_quick_selected =
                            (this.workbench_quick_selected + 1).min(nav_items.len() - 1);
                        let (_, row_idx) = nav_items[this.workbench_quick_selected];
                        this.workbench_quick_list
                            .scroll_to_item(row_idx, ScrollStrategy::Center);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "up" if !nav_items.is_empty() => {
                        this.workbench_quick_selected =
                            this.workbench_quick_selected.saturating_sub(1);
                        let (_, row_idx) = nav_items[this.workbench_quick_selected];
                        this.workbench_quick_list
                            .scroll_to_item(row_idx, ScrollStrategy::Center);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "left" | "right"
                        if !nav_items.is_empty()
                            && this.workbench_quick_search.read(cx).text().is_empty() =>
                    {
                        let (chosen, _) =
                            &nav_items[this.workbench_quick_selected.min(nav_items.len() - 1)];
                        if let QuickTreeItem::Group(group_key) = chosen {
                            if key == "left" {
                                this.workbench_quick_collapsed_groups
                                    .insert(group_key.clone());
                            } else {
                                this.workbench_quick_collapsed_groups.remove(group_key);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                    "enter" if !nav_items.is_empty() => {
                        let (chosen, _) = nav_items
                            [this.workbench_quick_selected.min(nav_items.len() - 1)]
                        .clone();
                        match chosen {
                            QuickTreeItem::Group(group_key) => {
                                this.toggle_quick_tree_group(&group_key, cx);
                            }
                            QuickTreeItem::Direct(target) => {
                                this.workbench_left.close_overlay();
                                this.connect_quick_target_in(&target, split_axis, window, cx);
                            }
                            QuickTreeItem::Shell(idx) => {
                                this.workbench_left.close_overlay();
                                if let Some(axis) = split_axis {
                                    this.open_shell_in_split(idx, axis, window, cx);
                                } else {
                                    this.open_shell_by_index(idx, window, cx);
                                }
                            }
                            QuickTreeItem::Connection(host_id) => {
                                this.workbench_left.close_overlay();
                                this.connect_saved_host_from_quick_tree(
                                    host_id, split_axis, window, cx,
                                );
                            }
                        }
                        cx.stop_propagation();
                    }
                    "escape" if this.workbench_quick_search.read(cx).text().is_empty() => {
                        if this.workbench_left.close_overlay() {
                            this.pane_focus_pending = this.active;
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.shows_terminal(this.workspace.destination())
                            && this.workbench_left_effective_mode() == WorkbenchLeftMode::Expanded
                        {
                            this.toggle_workbench_left(cx);
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .child(header)
            .child(search_box)
            .children(vault_hint)
            .child(list_wrap)
    }

    /// Toggles collapse state of a group inside the Terminal Quick Host Tree (R3).
    fn toggle_quick_tree_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.workbench_quick_collapsed_groups.remove(key) {
            self.workbench_quick_collapsed_groups.insert(key.to_owned());
        }
        cx.notify();
    }

    /// Launches a local shell from the Quick Host Tree into a new tab without leaving active context.
    fn open_shell_by_index(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx < self.workspace.shells().len() {
            self.workbench_left.close_terminal_sidebar();
            self.launch_choice(idx, window, cx);
        }
    }

    /// Launches a local shell from the Quick Host Tree into a split pane beside the active terminal.
    fn open_shell_in_split(
        &mut self,
        idx: usize,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx < self.workspace.shells().len() && self.workspace.arm_split(axis) {
            self.launch_choice(idx, window, cx);
        }
    }

    /// Connects a saved connection of ANY protocol (SSH, RDP, VNC, Serial, Telnet) from
    /// the Quick Host Tree (new tab or split pane) without interrupting the active session (R2, R3).
    pub(super) fn connect_saved_host_from_quick_tree(
        &mut self,
        host_id: HostId,
        split_axis: Option<SplitAxis>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let split = split_axis.filter(|_| self.workspace.layout().active_tab().is_some());
        if split.is_none() {
            self.workbench_left.close_terminal_sidebar();
        }
        self.connect_saved_connection_in(host_id, split, cx);
    }

    // -----------------------------------------------------------------------
    // Concurrent Multi-Panel Right Dock (R3)
    // -----------------------------------------------------------------------

    /// Returns the valid open tools in [`Self::right_dock`] for the active session,
    /// reconciling SFTP (`self.files.is_open(active)`) and feature toggles (`ai_enabled`,
    /// `notes_enabled`, `monitor_available_for_active`).
    pub(super) fn effective_right_dock_tools(&self) -> Vec<DockTool> {
        let files_open = !self.files_hosted_in_bottom_drawer()
            && self.active.is_some_and(|id| self.files.is_open(id));
        let mut tools: Vec<DockTool> = self
            .right_dock
            .slots()
            .iter()
            .copied()
            .filter(|tool| match tool {
                DockTool::Files => files_open,
                DockTool::Ai => self.ai_enabled,
                DockTool::Notes => self.notes_enabled,
                DockTool::Monitor => self.monitor_available_for_active(),
            })
            .collect();
        if files_open && !tools.contains(&DockTool::Files) {
            if tools.len() >= 2 {
                tools.remove(0);
            }
            tools.insert(0, DockTool::Files);
        }
        tools
    }

    /// Computes the responsive [`RightDockLayout`] for the current terminal workspace.
    pub(super) fn right_dock_layout(&self) -> RightDockLayout {
        if !self.side_panel_context() || self.focus_mode || self.desktop_fullscreen.is_some() {
            return RightDockLayout::Hidden;
        }
        let tools = self.effective_right_dock_tools();
        if tools.is_empty() {
            return RightDockLayout::Hidden;
        }
        let available_w = (self.viewport_width - self.workbench_left_inline_width()).max(px(0.0));
        let mut effective_dock = self.right_dock.clone();
        effective_dock.retain(|tool| tools.contains(&tool));
        for tool in &tools {
            if !effective_dock.contains(*tool) {
                effective_dock.open(*tool);
            }
        }
        effective_dock.narrow_hidden = self.right_dock.narrow_hidden;
        effective_dock.layout_for_size(
            available_w,
            self.viewport_height,
            self.metrics(),
            self.files_focused(),
            self.files_dock_capable(),
        )
    }

    /// Whether `tool` is currently open AND visibly rendered in the right dock (R3).
    pub(super) fn right_dock_tool_drawn(&self, tool: DockTool) -> bool {
        if self.tool.is_some() {
            return false;
        }
        let layout = self.right_dock_layout();
        if layout == RightDockLayout::Hidden {
            return false;
        }
        let tools = self.effective_right_dock_tools();
        if !tools.contains(&tool) {
            return false;
        }
        match layout {
            RightDockLayout::Hidden => false,
            RightDockLayout::SideBySide | RightDockLayout::Stacked => true,
            RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull => {
                let active = self
                    .right_dock
                    .active()
                    .filter(|t| tools.contains(t))
                    .or_else(|| tools.last().copied());
                active == Some(tool)
            }
        }
    }

    /// Synchronizes legacy `self.session_side_panel` from [`Self::right_dock`].
    pub(super) fn sync_session_side_panel_from_dock(&mut self) {
        let active_non_files = self
            .right_dock
            .active()
            .and_then(Self::dock_tool_to_side_panel)
            .or_else(|| {
                self.right_dock
                    .slots()
                    .iter()
                    .rev()
                    .copied()
                    .find_map(Self::dock_tool_to_side_panel)
            });
        self.session_side_panel = active_non_files;
    }

    pub(super) fn side_panel_to_dock_tool(tab: SessionSidePanel) -> DockTool {
        match tab {
            SessionSidePanel::Ai => DockTool::Ai,
            SessionSidePanel::Notes => DockTool::Notes,
            SessionSidePanel::Monitor => DockTool::Monitor,
        }
    }

    pub(super) fn dock_tool_to_side_panel(tool: DockTool) -> Option<SessionSidePanel> {
        match tool {
            DockTool::Files => None,
            DockTool::Ai => Some(SessionSidePanel::Ai),
            DockTool::Notes => Some(SessionSidePanel::Notes),
            DockTool::Monitor => Some(SessionSidePanel::Monitor),
        }
    }

    /// Closes one specific tool from the right dock while leaving any partner tool open (R3).
    pub(super) fn close_right_dock_tool(&mut self, tool: DockTool, cx: &mut Context<Self>) {
        match tool {
            DockTool::Files => {
                if let Some(id) = self.active
                    && self.files.is_open(id)
                {
                    self.toggle_files(id, cx);
                    return;
                }
                self.right_dock.close(DockTool::Files);
            }
            DockTool::Notes => {
                self.notes_close_side_panel(cx);
                return;
            }
            DockTool::Ai => {
                self.right_dock.close(DockTool::Ai);
                self.drop_ai_pickers();
                self.ai_reset_non_draft_transient_ui();
            }
            DockTool::Monitor => {
                self.right_dock.close(DockTool::Monitor);
                self.monitor.stop_all_polling();
            }
        }
        self.sync_session_side_panel_from_dock();
        if self.right_dock.is_empty() {
            self.markdown_selection.clear();
            self.pane_focus_pending = self.active;
        }
        self.monitor_follow_surface(cx);
        cx.notify();
    }

    /// Renders one tool panel for the right dock.
    fn render_right_dock_tool(
        &mut self,
        tool: DockTool,
        session_id: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match tool {
            DockTool::Files => {
                let id = session_id.filter(|id| self.files.is_open(*id))?;
                Some(self.files_view(id, window, cx).into_any_element())
            }
            DockTool::Ai if self.ai_enabled => {
                Some(self.ai_side_panel(window, cx).into_any_element())
            }
            DockTool::Notes if self.notes_enabled => {
                Some(self.notes_side_panel(cx).into_any_element())
            }
            DockTool::Monitor if self.monitor_available_for_active() => {
                Some(self.monitor_side_panel(cx).into_any_element())
            }
            _ => None,
        }
    }

    /// Opens `tool` in the right dock and emits an informative status toast when opening
    /// a 3rd tool replaces an inactive slot (R2).
    pub(super) fn open_right_dock_tool(&mut self, tool: DockTool, cx: &mut Context<Self>) {
        if let Some(replaced) = self.right_dock.open(tool) {
            let (_, opened_name) = self.dock_tool_label(tool);
            let (_, replaced_name) = self.dock_tool_label(replaced);
            let wb = workbench_ux_for(self.workspace.locale());
            let message = copy::fill(
                wb.right_dock_replaced_notice,
                &[("opened", opened_name), ("replaced", replaced_name)],
            );
            self.toast(Tone::Info, message, None, cx);
        }
    }

    /// Compact switcher tab strip integrated directly into the active panel's single
    /// header bar when 2 tools share 1 column (`SingleTabbed` or `NarrowFull`),
    /// eliminating double headers (R2).
    pub(super) fn right_dock_integrated_tabs(&self, cx: &mut Context<Self>) -> Option<Div> {
        let layout = self.right_dock_layout();
        if !matches!(
            layout,
            RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull
        ) {
            return None;
        }
        let tools = self.effective_right_dock_tools();
        if tools.len() < 2 {
            return None;
        }
        let active = self
            .right_dock
            .active()
            .filter(|t| tools.contains(t))
            .or_else(|| tools.last().copied())?;
        let metrics = self.metrics();

        let mut tabs = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .min_w_0()
            .overflow_hidden()
            .debug_selector(|| "right_dock.tabs".to_owned());
        for &tool in &tools {
            let selected = tool == active;
            let (icon, label) = self.dock_tool_label(tool);
            let selector = format!("right_dock.tab.{}", tool.id());
            tabs = tabs.child(
                components::icon_label_button_sized(
                    icon,
                    label,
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
                    if this.right_dock.contains(tool) {
                        this.right_dock.focus(tool);
                    } else {
                        this.open_right_dock_tool(tool, cx);
                    }
                    this.sync_session_side_panel_from_dock();
                    this.monitor_follow_surface(cx);
                    cx.notify();
                })),
            );
        }
        Some(tabs)
    }

    /// Explicit right-dock arrangement toggle (`SideBySide` / `Stacked` / `SingleTabbed`)
    /// shown in the primary/active panel header when 2 open tools can switch layouts (R2).
    pub(super) fn right_dock_layout_toggle_button(
        &self,
        for_tool: DockTool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let layout = self.right_dock_layout();
        if matches!(
            layout,
            RightDockLayout::Hidden | RightDockLayout::NarrowFull
        ) {
            return None;
        }
        let tools = self.effective_right_dock_tools();
        if tools.len() < 2 {
            return None;
        }
        let host_tool = match layout {
            RightDockLayout::SingleTabbed => self
                .right_dock
                .active()
                .filter(|t| tools.contains(t))
                .or_else(|| tools.last().copied())?,
            RightDockLayout::SideBySide | RightDockLayout::Stacked => tools[0],
            RightDockLayout::Hidden | RightDockLayout::NarrowFull => return None,
        };
        if host_tool != for_tool {
            return None;
        }
        let metrics = self.metrics();
        let available_w = (self.viewport_width - self.workbench_left_inline_width()).max(px(0.0));
        let mut effective_dock = self.right_dock.clone();
        effective_dock.retain(|tool| tools.contains(&tool));
        for tool in &tools {
            if !effective_dock.contains(*tool) {
                let _ = effective_dock.open(*tool);
            }
        }
        if !effective_dock.can_toggle_layout(available_w, self.viewport_height, metrics) {
            return None;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        let (icon, mode_name) = match layout {
            RightDockLayout::SideBySide => (Icon::SplitRight, wb.right_dock_mode_side_by_side),
            RightDockLayout::Stacked => (Icon::SplitDown, wb.right_dock_mode_stacked),
            RightDockLayout::SingleTabbed => (Icon::Layers, wb.right_dock_mode_tabbed),
            RightDockLayout::Hidden | RightDockLayout::NarrowFull => return None,
        };
        let tip = copy::fill(wb.right_dock_layout_cycle, &[("mode", mode_name)]);
        Some(
            components::icon_only_button(icon, metrics)
                .id("right_dock.layout.toggle")
                .debug_selector(|| "right_dock.layout.toggle".to_owned())
                .flex_none()
                .size(metrics.hit_target())
                .tooltip(components::tooltip(SharedString::from(tip)))
                .on_click(cx.listener(|this, _, _, cx| {
                    let available_w =
                        (this.viewport_width - this.workbench_left_inline_width()).max(px(0.0));
                    let metrics = this.metrics();
                    this.right_dock
                        .cycle_layout(available_w, this.viewport_height, metrics);
                    cx.notify();
                })),
        )
    }

    /// Always-visible `Back to terminal` header action when the right dock takes full
    /// width on narrow windows (`NarrowFull`), for both 1 and 2 open tools (R2).
    pub(super) fn right_dock_back_to_terminal_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.right_dock_layout() != RightDockLayout::NarrowFull {
            return None;
        }
        let metrics = self.metrics();
        let ux = copy::ux_for(self.workspace.locale());
        Some(
            components::icon_label_button_sized(
                Icon::Terminal,
                ux.settings_terminal,
                Variant::Ghost,
                components::ButtonSize::Compact,
                metrics,
            )
            .id("right_dock.back_to_terminal")
            .debug_selector(|| "right_dock.back_to_terminal".to_owned())
            .flex_none()
            .h(metrics.hit_target())
            .on_click(cx.listener(|this, _, _, cx| {
                this.right_dock.narrow_hidden = true;
                this.pane_focus_pending = this.active;
                cx.notify();
            })),
        )
    }

    fn dock_tool_label(&self, tool: DockTool) -> (Icon, &'static str) {
        let locale = self.workspace.locale();
        match tool {
            DockTool::Files => (Icon::Folder, self.strings().files_open),
            DockTool::Ai => (Icon::Sparkle, copy::ai_for(locale).panel_title),
            DockTool::Notes => (Icon::File, copy::notes_for(locale).title),
            DockTool::Monitor => (
                Icon::Monitor,
                copy::monitor_ux::monitor_ux_for(locale).panel_title,
            ),
        }
    }

    /// Composes the central terminal column (including optional collapsible bottom drawer)
    /// with the concurrent multi-panel right dock (R3).
    pub(super) fn compose_terminal_workbench_body(
        &mut self,
        session_id: Option<SessionId>,
        tree: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let tools = self.effective_right_dock_tools();
        let layout = self.right_dock_layout();
        let drawer = self.bottom_drawer_view(window, cx);

        let center_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .track_focus(&self.terminal_slot_focus)
                    .debug_selector(|| "workspace.terminal_slot".to_owned())
                    .child(tree),
            )
            .children(drawer);

        let available_w = (self.viewport_width - self.workbench_left_inline_width()).max(px(0.0));

        match layout {
            RightDockLayout::Hidden => div()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .size_full()
                .child(center_column),
            RightDockLayout::NarrowFull => {
                let active = self
                    .right_dock
                    .active()
                    .filter(|t| tools.contains(t))
                    .or_else(|| tools.last().copied())
                    .unwrap_or(DockTool::Ai);
                let panel = self.render_right_dock_tool(active, session_id, window, cx);
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .debug_selector(|| "right_dock.narrow".to_owned())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .children(panel),
                    )
            }
            RightDockLayout::SingleTabbed => {
                let active = self
                    .right_dock
                    .active()
                    .filter(|t| tools.contains(t))
                    .or_else(|| tools.last().copied())
                    .unwrap_or(DockTool::Ai);
                let solo_files = active == DockTool::Files && tools.len() == 1;
                let panel = self.render_right_dock_tool(active, session_id, window, cx);
                let width = if solo_files {
                    self.files_area_width()
                } else {
                    self.side_panel_width()
                };
                let divider: AnyElement = if solo_files {
                    self.files_dock_divider(cx).into_any_element()
                } else {
                    self.right_dock_vertical_divider(
                        RightDockDragTarget::PrimaryWidth,
                        "side_panel.divider",
                        width,
                        cx,
                    )
                    .into_any_element()
                };
                let mut row = div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .debug_selector(move || {
                        if solo_files {
                            "files.split".to_owned()
                        } else {
                            "side_panel.split".to_owned()
                        }
                    })
                    .child(center_column)
                    .child(divider)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(width)
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .debug_selector(|| "right_dock.primary".to_owned())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .children(panel),
                            ),
                    );
                if solo_files && self.files_dock_drag.is_some() {
                    row = row.child(self.files_dock_drag_canvas(cx));
                }
                if self.right_dock_drag.is_some() {
                    row = row.child(self.right_dock_drag_canvas(cx));
                }
                row
            }
            RightDockLayout::Stacked => {
                let first = tools[0];
                let second = tools.get(1).copied().unwrap_or(first);
                let top_panel = self.render_right_dock_tool(first, session_id, window, cx);
                let bottom_panel = self.render_right_dock_tool(second, session_id, window, cx);
                let width = self.side_panel_width();
                let top_grow = self.right_dock.stacked_ratio.clamp(
                    RightDockState::MIN_STACKED_RATIO,
                    RightDockState::MAX_STACKED_RATIO,
                );
                let bottom_grow = (1.0 - top_grow).max(0.1);
                let mut row = div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .debug_selector(|| "side_panel.split".to_owned())
                    .child(center_column)
                    .child(self.right_dock_vertical_divider(
                        RightDockDragTarget::PrimaryWidth,
                        "side_panel.divider",
                        width,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(width)
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .debug_selector(|| "right_dock.stacked".to_owned())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_basis(px(0.0))
                                    .min_h_0()
                                    .overflow_hidden()
                                    .debug_selector(|| "right_dock.primary".to_owned())
                                    .map(|mut el| {
                                        el.style().flex_grow = Some(top_grow);
                                        el
                                    })
                                    .children(top_panel),
                            )
                            .child(self.right_dock_horizontal_divider(cx))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_basis(px(0.0))
                                    .min_h_0()
                                    .overflow_hidden()
                                    .debug_selector(|| "right_dock.secondary".to_owned())
                                    .map(|mut el| {
                                        el.style().flex_grow = Some(bottom_grow);
                                        el
                                    })
                                    .children(bottom_panel),
                            ),
                    );
                if self.right_dock_drag.is_some() {
                    row = row.child(self.right_dock_drag_canvas(cx));
                }
                row
            }
            RightDockLayout::SideBySide => {
                let first = tools[0];
                let second = tools.get(1).copied().unwrap_or(first);
                let primary_panel = self.render_right_dock_tool(first, session_id, window, cx);
                let secondary_panel = self.render_right_dock_tool(second, session_id, window, cx);
                let (primary_w, secondary_w) =
                    self.right_dock.side_by_side_widths(available_w, metrics);
                let mut row = div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .debug_selector(|| "right_dock.side_by_side".to_owned())
                    .child(center_column)
                    .child(self.right_dock_vertical_divider(
                        RightDockDragTarget::PrimaryWidth,
                        "side_panel.divider",
                        primary_w,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(primary_w)
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .debug_selector(|| "right_dock.primary".to_owned())
                            .children(primary_panel),
                    )
                    .child(self.right_dock_vertical_divider(
                        RightDockDragTarget::SecondaryWidth,
                        "right_dock.divider.secondary",
                        secondary_w,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(secondary_w)
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .debug_selector(|| "right_dock.secondary".to_owned())
                            .children(secondary_panel),
                    );
                if self.right_dock_drag.is_some() {
                    row = row.child(self.right_dock_drag_canvas(cx));
                }
                row
            }
        }
    }

    fn right_dock_vertical_divider(
        &self,
        target: RightDockDragTarget,
        selector: &'static str,
        rendered_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let active = self
            .right_dock_drag
            .is_some_and(|drag| drag.target == target);
        div()
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .relative()
            .flex()
            .flex_none()
            .w(metrics.scale(DOCK_DIVIDER_BAND))
            .h_full()
            .cursor_col_resize()
            .when(active, |d| d.bg(theme::swatch(palette::SURFACE_HOVER)))
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 && target == RightDockDragTarget::PrimaryWidth {
                        this.side_panel_width = None;
                        this.right_dock.primary_width = RightDockState::DEFAULT_PRIMARY_WIDTH;
                        this.right_dock_drag = None;
                        this.persist_preferences();
                        cx.notify();
                        return;
                    }
                    let origin_value = match target {
                        RightDockDragTarget::PrimaryWidth | RightDockDragTarget::SecondaryWidth => {
                            f32::from(rendered_width)
                        }
                        RightDockDragTarget::StackedSplit => this.right_dock.stacked_ratio,
                    };
                    this.right_dock_drag = Some(RightDockDrag {
                        target,
                        origin_pos: f32::from(event.position.x),
                        origin_value,
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left((metrics.scale(DOCK_DIVIDER_BAND) - px(DOCK_DIVIDER_LINE)) / 2.0)
                    .w(px(DOCK_DIVIDER_LINE))
                    .bg(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    })),
            )
    }

    fn right_dock_horizontal_divider(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let active = self
            .right_dock_drag
            .is_some_and(|drag| drag.target == RightDockDragTarget::StackedSplit);
        div()
            .id("right_dock.divider.stacked")
            .debug_selector(|| "right_dock.divider.stacked".to_owned())
            .relative()
            .flex()
            .flex_none()
            .w_full()
            .h(metrics.scale(DOCK_DIVIDER_BAND))
            .cursor_row_resize()
            .when(active, |d| d.bg(theme::swatch(palette::SURFACE_HOVER)))
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.right_dock_drag = Some(RightDockDrag {
                        target: RightDockDragTarget::StackedSplit,
                        origin_pos: f32::from(event.position.y),
                        origin_value: this.right_dock.stacked_ratio,
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top((metrics.scale(DOCK_DIVIDER_BAND) - px(DOCK_DIVIDER_LINE)) / 2.0)
                    .h(px(DOCK_DIVIDER_LINE))
                    .bg(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    })),
            )
    }

    fn right_dock_drag_canvas(&self, cx: &mut Context<Self>) -> Div {
        let view_move = cx.entity().downgrade();
        let view_up = cx.entity().downgrade();
        div().absolute().inset_0().child(
            gpui::canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let height = f32::from(bounds.size.height).max(1.0);
                    let view_move = view_move.clone();
                    let view_up = view_up.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, app| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let _ = view_move.update(app, |this, cx| {
                            this.right_dock_drag_to(event.position.x, event.position.y, height, cx);
                        });
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, app| {
                        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                            return;
                        }
                        let _ = view_up.update(app, |this, cx| {
                            if this.right_dock_drag.take().is_some() {
                                this.persist_preferences();
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .size_full(),
        )
    }

    fn right_dock_drag_to(
        &mut self,
        pointer_x: Pixels,
        pointer_y: Pixels,
        container_height: f32,
        cx: &mut Context<Self>,
    ) {
        const SCALE_UNIT: f32 = 1.0;
        let Some(drag) = self.right_dock_drag else {
            return;
        };
        let scale = f32::from(self.metrics().scale(SCALE_UNIT)).max(0.5);
        match drag.target {
            RightDockDragTarget::PrimaryWidth => {
                let (min_panel, max_panel) = self.side_panel_bounds();
                let delta = drag.origin_pos - f32::from(pointer_x);
                let next_scaled = (drag.origin_value + delta).clamp(min_panel, max_panel);
                let next_logical = (next_scaled / scale).round();
                self.right_dock.primary_width = next_logical;
                self.side_panel_width = Some(next_logical);
                cx.notify();
            }
            RightDockDragTarget::SecondaryWidth => {
                let min_w = RightDockState::PANEL_MIN_WIDTH * scale;
                let max_w = RightDockState::PANEL_MAX_WIDTH * scale;
                let delta = drag.origin_pos - f32::from(pointer_x);
                let next_scaled = (drag.origin_value + delta).clamp(min_w, max_w);
                self.right_dock.secondary_width = (next_scaled / scale).round();
                cx.notify();
            }
            RightDockDragTarget::StackedSplit => {
                let delta = f32::from(pointer_y) - drag.origin_pos;
                let next_ratio = drag.origin_value + delta / container_height.max(120.0);
                self.right_dock.set_stacked_ratio(next_ratio);
                cx.notify();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Unified Fixed Terminal Bottom Status Bar (R4)
    // -----------------------------------------------------------------------

    /// Renders the single unified bottom status bar anchored to the terminal workspace (R4).
    ///
    /// Always reflects the currently focused pane (`self.bar_session()`), never jumps when
    /// Unified bottom status bar across all terminal split panes (R4).
    ///
    /// Keeps the bar intentionally minimal: session identity on the left, subtle live
    /// telemetry readout (when enabled) plus the core workspace toggles (`Files`,
    /// `AI/Notes`, `Monitor`, and `More`) on the right. Secondary terminal tools live
    /// inside the `More` menu and context menu so the bottom bar stays calm and uncluttered.
    pub(super) fn unified_terminal_bottom_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.focus_mode || self.desktop_fullscreen.is_some() {
            return None;
        }
        let id = self.bar_session()?;
        let parts = self.session_bar_parts(cx)?;
        let metrics = self.metrics();
        let available_w = f32::from(self.viewport_width - self.workbench_left_inline_width());
        let scale = f32::from(metrics.scale(SCALE_UNIT)).max(0.5);
        let logical_w = available_w / scale;

        let pane_handle = self.pane_for(id).cloned();

        // Compute how many trailing right controls fit cleanly at narrow widths so
        // `session.more` offers any folded controls cleanly without clipping.
        let total_controls = parts.controls.len();
        let max_visible_controls = if logical_w < 460.0 {
            0
        } else if logical_w < 540.0 {
            total_controls.min(1)
        } else {
            total_controls
        };
        let hidden = total_controls.saturating_sub(max_visible_controls);
        self.unified_bar_hidden.set(hidden);
        if let Some(pane) = pane_handle.as_ref() {
            pane.read(cx).set_bar_hidden_controls(hidden);
        }

        let log_badge = pane_handle
            .as_ref()
            .and_then(|pane| pane.read(cx).log_badge(metrics));
        let telemetry_pill = self.monitor_telemetry_pill(id, logical_w, cx);
        let tunnels_pill = self.active_tunnels_bottom_bar_pill(cx);
        let drawer_toggle = self.workbench_drawer_toggle_button(cx);

        let mut right_row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "terminal.bar.tools".to_owned())
            .children(telemetry_pill)
            .children(tunnels_pill)
            .children(log_badge);
        for control in parts.controls.into_iter().take(max_visible_controls) {
            right_row = right_row.child(control);
        }
        right_row = right_row.child(drawer_toggle);
        for pinned in parts.pinned {
            right_row = right_row.child(pinned);
        }

        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .w_full()
                .min_h(metrics.hit_target().max(metrics.scale(SHELL_BAR_HEIGHT)))
                .px(metrics.space(spacing::TIGHT))
                .gap(metrics.space(spacing::TIGHT))
                .bg(theme::swatch(palette::CHROME))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "terminal.bar".to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .debug_selector(|| "terminal.bar.left".to_owned())
                        .child(parts.left),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "terminal.bar.middle".to_owned()),
                )
                .child(right_row),
        )
    }

    /// Clickable active-tunnels status pill on the terminal bottom bar, shown whenever
    /// at least one port forward is active (R8).
    fn active_tunnels_bottom_bar_pill(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let active_count = self.forwards.active_rules().len();
        if active_count == 0 {
            return None;
        }
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let label = if active_count == 1 {
            wb.tunnels_pill_single.to_owned()
        } else {
            copy::fill(
                wb.tunnels_pill_plural,
                &[("count", &active_count.to_string())],
            )
        };
        let active_drawer = self.bottom_drawer_drawn()
            && self.bottom_drawer.tab == crate::app::workbench::BottomDrawerTab::Forwards;

        Some(
            div()
                .id("tunnels.pill")
                .debug_selector(|| "tunnels.pill".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HALF))
                .min_h(metrics.hit_target())
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_medium())
                .border_1()
                .border_color(theme::swatch(if active_drawer {
                    palette::ACCENT
                } else {
                    palette::BORDER
                }))
                .bg(theme::swatch(palette::ACCENT_TINT))
                .text_size(metrics.caption_size())
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                .cursor_pointer()
                .tooltip(components::tooltip(wb.tunnels_pill_tooltip))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_bottom_drawer_tab(
                        crate::app::workbench::BottomDrawerTab::Forwards,
                        cx,
                    );
                }))
                .child(icons::icon(
                    Icon::Forward,
                    metrics.small_icon_size(),
                    theme::swatch(palette::ACCENT_ON_TINT),
                ))
                .child(SharedString::from(label)),
        )
    }

    /// Explicit bottom-drawer toggle button on the unified terminal bottom bar with
    /// live active transfer + port-forward count badge (R2).
    fn workbench_drawer_toggle_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let open = self.bottom_drawer_drawn();
        let active_transfers = self
            .transfers
            .transfers()
            .iter()
            .filter(|t| t.is_active())
            .count();
        let active_forwards = self.forwards.active_rules().len();
        let active_count = active_transfers + active_forwards;
        let base_tip = if active_count > 0 {
            copy::fill(
                wb.drawer_toggle_badge_tip,
                &[("count", &active_count.to_string())],
            )
        } else {
            wb.drawer_toggle_tooltip.to_owned()
        };
        let tip = match self.keymap.label("drawer.toggle") {
            Some(shortcut) => format!("{base_tip} ({shortcut})"),
            None => base_tip,
        };
        let icon = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronUp
        };
        let ink = theme::swatch(if open {
            palette::ACCENT_ON_TINT
        } else {
            palette::TEXT_SECONDARY
        });

        div()
            .id("workbench.drawer.toggle")
            .debug_selector(|| "workbench.drawer.toggle".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .min_w(metrics.hit_target())
            .h(metrics.hit_target())
            .px(metrics.space(if active_count > 0 {
                spacing::HAIRLINE
            } else {
                spacing::HALF
            }))
            .gap(metrics.space(spacing::HALF))
            .rounded(metrics.radius_medium())
            .cursor_pointer()
            .when(open, |btn| btn.bg(theme::swatch(palette::ACCENT_TINT)))
            .when(!open, |btn| {
                btn.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            })
            .tooltip(components::tooltip(SharedString::from(tip)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_bottom_drawer(cx);
            }))
            .child(icons::icon(icon, metrics.small_icon_size(), ink))
            .when(active_count > 0, |btn| {
                btn.child(
                    div()
                        .flex_none()
                        .px(metrics.space(spacing::HALF))
                        .rounded_full()
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .text_size(metrics.caption_size())
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                        .debug_selector(|| "workbench.drawer.toggle.badge".to_owned())
                        .child(SharedString::from(active_count.to_string())),
                )
            })
    }

    /// Topbar button for toggling the unified left workbench sidebar in terminal views (R2).
    pub(super) fn workbench_sidebar_topbar_button(&self, cx: &mut Context<Self>) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let active = self.workbench_left_effective_mode() == WorkbenchLeftMode::Expanded
            || self.workbench_left_overlay_drawn();
        let tip = match self.keymap.label("sidebar.toggle") {
            Some(shortcut) => format!("{} ({shortcut})", wb.sidebar_toggle_tooltip),
            None => wb.sidebar_toggle_tooltip.to_owned(),
        };
        div().flex().flex_none().items_center().child(
            self.bar_icon("workbench.sidebar.toggle", Icon::Sidebar, tip, active)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_workbench_left(cx);
                })),
        )
    }

    // -----------------------------------------------------------------------
    // Pure-Keyboard Workbench Region Focus Cycling (R3)
    // -----------------------------------------------------------------------

    /// Returns the currently visible terminal workbench regions in reading order:
    /// Left Sidebar -> Center Terminal -> Right Dock visible slot(s) -> Bottom Drawer (R3).
    pub(super) fn workbench_visible_regions(&self, window: &Window) -> Vec<WorkbenchRegion> {
        if !self.shows_terminal(self.workspace.destination())
            || self.focus_mode
            || self.desktop_fullscreen.is_some()
        {
            return Vec::new();
        }
        let mut regions = Vec::with_capacity(5);
        if self.workbench_left_effective_mode() == WorkbenchLeftMode::Expanded
            || self.workbench_left_overlay_drawn()
        {
            regions.push(WorkbenchRegion::LeftSidebar);
        }
        let dock_layout = self.right_dock_layout();
        if dock_layout != RightDockLayout::NarrowFull {
            regions.push(WorkbenchRegion::CenterTerminal);
        }
        let dock_tools = self.effective_right_dock_tools();
        match dock_layout {
            RightDockLayout::Hidden => {}
            RightDockLayout::SideBySide | RightDockLayout::Stacked => {
                for tool in dock_tools.into_iter().take(2) {
                    let region = WorkbenchRegion::RightDock(tool);
                    if !regions.contains(&region) {
                        regions.push(region);
                    }
                }
            }
            RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull => {
                let active = self
                    .right_dock
                    .active()
                    .filter(|t| dock_tools.contains(t))
                    .or_else(|| dock_tools.last().copied());
                if let Some(tool) = active {
                    regions.push(WorkbenchRegion::RightDock(tool));
                }
            }
        }
        if dock_layout != RightDockLayout::NarrowFull
            && self.bottom_drawer_rendered_height(window) > px(0.0)
        {
            regions.push(WorkbenchRegion::BottomDrawer);
        }
        regions
    }

    /// Whether keyboard focus currently resides within `region`.
    fn workbench_region_contains_focus(
        &self,
        region: WorkbenchRegion,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        match region {
            WorkbenchRegion::LeftSidebar => {
                self.workbench_left_focus.contains_focused(window, cx)
                    || self
                        .workbench_quick_search
                        .read(cx)
                        .focus_handle()
                        .is_focused(window)
            }
            WorkbenchRegion::CenterTerminal => {
                self.terminal_slot_focus.contains_focused(window, cx)
                    || self
                        .active_work_focus(cx)
                        .is_some_and(|handle| handle.contains_focused(window, cx))
                    || self
                        .panes
                        .iter()
                        .any(|open| open.focus.contains_focused(window, cx))
            }
            WorkbenchRegion::RightDock(DockTool::Files) => {
                self.files_container_focus.contains_focused(window, cx)
                    || self.files_remote_focus.is_focused(window)
                    || self.files_local_focus.is_focused(window)
                    || self.files_transfer_focus.is_focused(window)
                    || self.active.is_some_and(|id| {
                        self.files_search_inputs
                            .get(&id)
                            .is_some_and(|field| field.read(cx).focus_handle().is_focused(window))
                    })
            }
            WorkbenchRegion::RightDock(DockTool::Ai) => {
                self.destination_focus(Destination::Ai)
                    .contains_focused(window, cx)
                    || self
                        .ai_panel
                        .prompt
                        .as_ref()
                        .is_some_and(|area| area.read(cx).focus_handle().is_focused(window))
            }
            WorkbenchRegion::RightDock(DockTool::Notes) => {
                self.destination_focus(Destination::Notes)
                    .contains_focused(window, cx)
                    || self
                        .notes_panel
                        .focus
                        .as_ref()
                        .is_some_and(|focus| focus.is_focused(window))
                    || self.notes_panel.editor.as_ref().is_some_and(|editor| {
                        editor.title.read(cx).focus_handle().is_focused(window)
                            || editor.tags.read(cx).focus_handle().is_focused(window)
                            || editor.body.read(cx).focus_handle().is_focused(window)
                    })
            }
            WorkbenchRegion::RightDock(DockTool::Monitor) => self
                .destination_focus(Destination::Monitor)
                .contains_focused(window, cx),
            WorkbenchRegion::BottomDrawer => {
                self.bottom_drawer_focus.contains_focused(window, cx)
                    || self.transfer_inspection.center_focus.is_focused(window)
                    || (self.bottom_drawer.tab == BottomDrawerTab::History
                        && self.command_history_modal.as_ref().is_some_and(|modal| {
                            modal.search.read(cx).focus_handle().is_focused(window)
                        }))
                    || (self.bottom_drawer.tab == BottomDrawerTab::Forwards
                        && (self
                            .forward_label
                            .read(cx)
                            .focus_handle()
                            .is_focused(window)
                            || self
                                .forward_search
                                .read(cx)
                                .focus_handle()
                                .is_focused(window)))
            }
        }
    }

    /// Resolves the concrete mounted `FocusHandle` to receive focus when stepping into `region`.
    fn workbench_region_focus_target(
        &self,
        region: WorkbenchRegion,
        cx: &gpui::App,
    ) -> gpui::FocusHandle {
        match region {
            WorkbenchRegion::LeftSidebar => {
                self.workbench_quick_search.read(cx).focus_handle().clone()
            }
            WorkbenchRegion::CenterTerminal => self
                .active_work_focus(cx)
                .unwrap_or_else(|| self.terminal_slot_focus.clone()),
            WorkbenchRegion::RightDock(DockTool::Files) => {
                if let Some(id) = self.active.filter(|id| self.files.is_open(*id)) {
                    let wide = self.files_side_by_side();
                    let shown = self.files.shown(id).unwrap_or(super::FileSource::Remote);
                    let preferred = if wide || shown == super::FileSource::Remote {
                        super::FileSource::Remote
                    } else {
                        super::FileSource::Local
                    };
                    if preferred == super::FileSource::Remote
                        && self.files.search(id).is_some()
                        && let Some(input) = self.files_search_inputs.get(&id)
                    {
                        return input.read(cx).focus_handle().clone();
                    }
                    if self.files.browser_in(id, preferred).is_some() {
                        return self.files_panel_focus(preferred).clone();
                    }
                    let other = match preferred {
                        super::FileSource::Remote => super::FileSource::Local,
                        super::FileSource::Local => super::FileSource::Remote,
                    };
                    if self.files.browser_in(id, other).is_some() {
                        return self.files_panel_focus(other).clone();
                    }
                }
                self.files_container_focus.clone()
            }
            WorkbenchRegion::RightDock(DockTool::Ai) => self
                .ai_panel
                .prompt
                .as_ref()
                .map(|area| area.read(cx).focus_handle().clone())
                .unwrap_or_else(|| self.destination_focus(Destination::Ai).clone()),
            WorkbenchRegion::RightDock(DockTool::Notes) => {
                if let Some(editor) = self.notes_panel.editor.as_ref() {
                    editor.title.read(cx).focus_handle().clone()
                } else if let Some(focus) = self.notes_panel.focus.as_ref() {
                    focus.clone()
                } else {
                    self.destination_focus(Destination::Notes).clone()
                }
            }
            WorkbenchRegion::RightDock(DockTool::Monitor) => {
                self.destination_focus(Destination::Monitor).clone()
            }
            WorkbenchRegion::BottomDrawer => match self.bottom_drawer.tab {
                BottomDrawerTab::Transfers => {
                    if self.workspace.state(Destination::Transfers)
                        == crate::app::workspace::SectionState::Populated
                    {
                        self.transfer_inspection.center_focus.clone()
                    } else {
                        self.bottom_drawer_focus.clone()
                    }
                }
                BottomDrawerTab::Forwards => {
                    if self.forwards.editor().is_some() {
                        self.forward_label.read(cx).focus_handle().clone()
                    } else if !self.forwards.book().rules().is_empty() {
                        self.forward_search.read(cx).focus_handle().clone()
                    } else {
                        self.bottom_drawer_focus.clone()
                    }
                }
                BottomDrawerTab::Blocks => self.bottom_drawer_focus.clone(),
                BottomDrawerTab::History => self
                    .command_history_modal
                    .as_ref()
                    .map(|modal| modal.search.read(cx).focus_handle().clone())
                    .unwrap_or_else(|| self.bottom_drawer_focus.clone()),
                BottomDrawerTab::Files => self
                    .active
                    .filter(|id| self.files.is_open(*id))
                    .map(|id| {
                        let source = self.files.shown(id).unwrap_or(super::FileSource::Remote);
                        self.files_panel_focus(source).clone()
                    })
                    .unwrap_or_else(|| self.bottom_drawer_focus.clone()),
            },
        }
    }

    /// Cycles keyboard focus forward (`F6`) or backward (`Shift+F6`) across currently
    /// visible terminal workbench regions without closing any open panel (R3).
    ///
    /// Invoked only after [`Self::mcp_region_step`] returns `false`, preserving top
    /// priority and unchanged safety semantics for pending MCP approval banners.
    pub(super) fn workbench_region_step(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.key_capture.is_some() || self.palette.is_some() || self.has_blocking_modal(cx) {
            return false;
        }
        let visible = self.workbench_visible_regions(window);
        let current = visible
            .iter()
            .copied()
            .find(|region| self.workbench_region_contains_focus(*region, window, cx));
        let Some(target_region) = step_workbench_region(&visible, current, forward) else {
            return false;
        };
        if let WorkbenchRegion::RightDock(tool) = target_region {
            self.right_dock.focus(tool);
            self.sync_session_side_panel_from_dock();
        }
        self.pane_focus_pending = None;
        self.focus_quick_hosts_pending = false;
        self.focus_ai_prompt_pending = false;
        self.notes_panel.list_focus_pending = false;
        let handle = self.workbench_region_focus_target(target_region, cx);
        window.focus(&handle);
        cx.notify();
        true
    }

    /// Visible terminal workbench regions in F6 cycling order, for tests.
    #[cfg(test)]
    pub fn workbench_visible_regions_for_test(&self, window: &Window) -> Vec<WorkbenchRegion> {
        self.workbench_visible_regions(window)
    }

    /// Which visible terminal workbench region currently holds keyboard focus, for tests.
    #[cfg(test)]
    pub fn workbench_focused_region_for_test(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<WorkbenchRegion> {
        self.workbench_visible_regions(window)
            .into_iter()
            .find(|region| self.workbench_region_contains_focus(*region, window, cx))
    }

    /// Bottom drawer container focus handle, for tests.
    #[cfg(test)]
    pub fn bottom_drawer_focus_for_test(&self) -> gpui::FocusHandle {
        self.bottom_drawer_focus.clone()
    }

    /// Files right-dock container focus handle, for tests.
    #[cfg(test)]
    pub fn files_container_focus_for_test(&self) -> gpui::FocusHandle {
        self.files_container_focus.clone()
    }
}

/// Icon representing a saved connection's protocol in the Quick Host Tree (R3).
fn quick_tree_protocol_icon(protocol: ProtocolKind) -> Icon {
    match protocol {
        ProtocolKind::Ssh => Icon::Server,
        ProtocolKind::Rdp | ProtocolKind::Vnc => Icon::Monitor,
        ProtocolKind::Serial | ProtocolKind::Telnet => Icon::Terminal,
    }
}

/// Renders one flat virtualized row of the Terminal Quick Host Tree inside `uniform_list` (R3).
fn quick_tree_row_element(
    row: &QuickTreeRow,
    selected_nav: usize,
    row_height: Pixels,
    metrics: theme::Metrics,
    wb: &'static crate::app::copy::workbench_ux::WorkbenchUxStrings,
    split_tip: &'static str,
    weak: &gpui::WeakEntity<ShelluneView>,
) -> AnyElement {
    match row {
        QuickTreeRow::DirectConnect {
            target,
            display,
            nav_index,
        } => {
            let selected = *nav_index == selected_nav;
            let connect_target = target.clone();
            let split_target = target.clone();
            let connect_view = weak.clone();
            let split_view = weak.clone();
            let title = copy::fill(wb.sidebar_direct_connect, &[("target", display.as_str())]);
            div()
                .id("quick.direct")
                .debug_selector(|| "quick.direct".to_owned())
                .group("quick-host-row")
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .h(row_height)
                .gap(metrics.space(spacing::HAIRLINE))
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .bg(if selected {
                    theme::swatch(palette::ACCENT_TINT)
                } else {
                    theme::swatch(palette::SURFACE_HOVER)
                })
                .border_1()
                .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.35))
                .cursor_pointer()
                .hover(|s| s.bg(theme::swatch(palette::ACCENT_TINT)))
                .on_click(move |event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() != 1 {
                        return;
                    }
                    let target = connect_target.clone();
                    let _ = connect_view.update(cx, |this, cx| {
                        this.workbench_left.close_overlay();
                        this.connect_quick_target_in(&target, None, window, cx);
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(icons::icon(
                            Icon::Plug,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(title)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(wb.sidebar_direct_connect_hint),
                                ),
                        ),
                )
                .child(
                    components::icon_only_button(Icon::SplitRight, metrics)
                        .id("quick.direct.split")
                        .debug_selector(|| "quick.direct.split".to_owned())
                        .size(metrics.hit_target())
                        .tooltip(components::tooltip(split_tip))
                        .on_click(move |event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() != 1 {
                                return;
                            }
                            let target = split_target.clone();
                            let _ = split_view.update(cx, |this, cx| {
                                this.workbench_left.close_overlay();
                                this.connect_quick_target_in(
                                    &target,
                                    Some(SplitAxis::LeftRight),
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .into_any_element()
        }
        QuickTreeRow::SectionHeader { label } => div()
            .flex()
            .flex_none()
            .items_end()
            .h(row_height)
            .px(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::HAIRLINE))
            .text_size(metrics.caption_size())
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(*label)
            .into_any_element(),
        QuickTreeRow::Empty { label } => div()
            .flex()
            .flex_none()
            .items_center()
            .h(row_height)
            .px(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(|| "workbench.quick_hosts.empty".to_owned())
            .child(*label)
            .into_any_element(),
        QuickTreeRow::GroupHeader {
            group_index,
            key,
            label,
            count,
            collapsed,
            nav_index,
        } => {
            let selected = *nav_index == selected_nav;
            let group_idx = *group_index;
            let toggle_key = key.clone();
            let toggle_view = weak.clone();
            let chevron = if *collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            };
            div()
                .id(SharedString::from(format!(
                    "workbench.quick_hosts.group.{group_idx}"
                )))
                .debug_selector(move || format!("workbench.quick_hosts.group.{group_idx}"))
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .h(row_height)
                .gap(metrics.space(spacing::HAIRLINE))
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .cursor_pointer()
                .when(selected, |row| {
                    row.bg(theme::swatch(palette::SURFACE_SELECTED))
                })
                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                .on_click(move |event: &gpui::ClickEvent, _window, cx| {
                    if event.click_count() != 1 {
                        return;
                    }
                    let key = toggle_key.clone();
                    let _ = toggle_view.update(cx, |this, cx| {
                        this.toggle_quick_tree_group(&key, cx);
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(icons::icon(
                            chevron,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(SharedString::from(label.clone())),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(count.to_string())),
                )
                .into_any_element()
        }
        QuickTreeRow::Shell {
            idx,
            name,
            nav_index,
        } => {
            let selected = *nav_index == selected_nav;
            let shell_idx = *idx;
            let open_view = weak.clone();
            let split_view = weak.clone();
            div()
                .id(SharedString::from(format!("quick.shell.{shell_idx}")))
                .debug_selector(move || format!("quick.shell.{shell_idx}"))
                .group("quick-host-row")
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .h(row_height)
                .gap(metrics.space(spacing::HAIRLINE))
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .cursor_pointer()
                .when(selected, |row| {
                    row.bg(theme::swatch(palette::SURFACE_SELECTED))
                })
                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                .on_click(move |event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() != 1 {
                        return;
                    }
                    let _ = open_view.update(cx, |this, cx| {
                        this.workbench_left.close_overlay();
                        this.open_shell_by_index(shell_idx, window, cx);
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(icons::icon(
                            Icon::Terminal,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_SECONDARY),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(name.clone())),
                        ),
                )
                .child(
                    components::icon_only_button(Icon::SplitRight, metrics)
                        .id(SharedString::from(format!("quick.shell.split.{shell_idx}")))
                        .debug_selector(move || format!("quick.shell.split.{shell_idx}"))
                        .size(metrics.hit_target())
                        .when(!selected, |btn| {
                            btn.opacity(0.0)
                                .group_hover("quick-host-row", |s| s.opacity(1.0))
                        })
                        .tooltip(components::tooltip(split_tip))
                        .on_click(move |event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() != 1 {
                                return;
                            }
                            let _ = split_view.update(cx, |this, cx| {
                                this.workbench_left.close_overlay();
                                this.open_shell_in_split(
                                    shell_idx,
                                    SplitAxis::LeftRight,
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .into_any_element()
        }
        QuickTreeRow::Connection {
            prefix,
            index,
            id,
            protocol,
            name,
            target,
            group,
            connected,
            favorite,
            nav_index,
        } => {
            let selected = *nav_index == selected_nav;
            let prefix = *prefix;
            let row_idx = *index;
            let host_id = *id;
            let protocol = *protocol;
            let connected = *connected;
            let favorite = *favorite;
            let open_view = weak.clone();
            let split_view = weak.clone();
            let subtitle = match group {
                Some(group) if !group.is_empty() && prefix != "host" => {
                    format!("{group} · {target}")
                }
                _ => target.clone(),
            };
            div()
                .id(SharedString::from(format!("quick.{prefix}.{row_idx}")))
                .debug_selector(move || format!("quick.{prefix}.{row_idx}"))
                .group("quick-host-row")
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .h(row_height)
                .gap(metrics.space(spacing::HAIRLINE))
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .cursor_pointer()
                .when(selected, |row| {
                    row.bg(theme::swatch(palette::SURFACE_SELECTED))
                })
                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                .on_click(move |event: &gpui::ClickEvent, window, cx| {
                    if event.click_count() != 1 {
                        return;
                    }
                    let _ = open_view.update(cx, |this, cx| {
                        this.workbench_left.close_overlay();
                        this.connect_saved_host_from_quick_tree(host_id, None, window, cx);
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(icons::icon(
                            quick_tree_protocol_icon(protocol),
                            metrics.small_icon_size(),
                            theme::swatch(if connected {
                                palette::POSITIVE
                            } else {
                                palette::TEXT_MUTED
                            }),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(metrics.space(spacing::HAIRLINE))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(metrics.caption_size())
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(SharedString::from(name.clone())),
                                        )
                                        .when(protocol != ProtocolKind::Ssh, |row| {
                                            row.child(
                                                components::tag(
                                                    SharedString::from(protocol.label()),
                                                    metrics,
                                                )
                                                .flex_none(),
                                            )
                                        })
                                        .when(favorite && prefix != "favorite", |row| {
                                            row.child(icons::icon(
                                                Icon::StarFilled,
                                                metrics.small_icon_size(),
                                                theme::swatch(palette::ACCENT),
                                            ))
                                        })
                                        .when(connected, |row| {
                                            row.child(components::status_dot(
                                                Tone::Positive,
                                                metrics,
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(subtitle)),
                                ),
                        ),
                )
                .child(
                    components::icon_only_button(Icon::SplitRight, metrics)
                        .id(SharedString::from(format!(
                            "quick.{prefix}.split.{row_idx}"
                        )))
                        .debug_selector(move || format!("quick.{prefix}.split.{row_idx}"))
                        .size(metrics.hit_target())
                        .when(!selected, |btn| {
                            btn.opacity(0.0)
                                .group_hover("quick-host-row", |s| s.opacity(1.0))
                        })
                        .tooltip(components::tooltip(split_tip))
                        .on_click(move |event: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() != 1 {
                                return;
                            }
                            let _ = split_view.update(cx, |this, cx| {
                                this.workbench_left.close_overlay();
                                this.connect_saved_host_from_quick_tree(
                                    host_id,
                                    Some(SplitAxis::LeftRight),
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
                .into_any_element()
        }
    }
}
