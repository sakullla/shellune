//! IDE-style unified workbench layout state (R2, R3):
//!
//! - [`WorkbenchLeftState`]: unified collapsible left sidebar (`Expanded` / `Rail` / `Hidden`)
//!   with responsive auto-collapse and overlay drawer fallback on narrow windows.
//! - [`RightDockState`]: concurrent multi-panel right dock lifting the hard SFTP vs
//!   AI/Notes/Monitor exclusion, supporting up to 2 open tools side-by-side or stacked on
//!   wide screens and collapsing gracefully into a single tabbed column on narrow screens.
//! - [`BottomDrawerState`]: non-blocking collapsible bottom drawer beneath the terminal
//!   workspace hosting Transfers, Forwards, Command Blocks, and Command History.

use gpui::Pixels;
use shellune_storage::{
    DEFAULT_BOTTOM_DRAWER_HEIGHT, MAX_BOTTOM_DRAWER_HEIGHT, MIN_BOTTOM_DRAWER_HEIGHT,
};

use crate::app::theme::Metrics;

/// Display mode of the unified left workbench sidebar (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkbenchLeftMode {
    /// Full navigation + contextual Quick Host Tree / Settings categories (~240px).
    Expanded,
    /// Compact icon-only rail (~48px).
    Rail,
    /// Completely hidden (0px).
    Hidden,
}

impl WorkbenchLeftMode {
    /// Stable preference identifier persisted in `preferences.json`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Expanded => "expanded",
            Self::Rail => "rail",
            Self::Hidden => "hidden",
        }
    }

    /// Parses a stored preference string into a [`WorkbenchLeftMode`].
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim() {
            "expanded" => Some(Self::Expanded),
            "rail" => Some(Self::Rail),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }

    /// Whether this mode maps to legacy `sidebar_collapsed == true`.
    #[must_use]
    pub const fn is_collapsed(self) -> bool {
        !matches!(self, Self::Expanded)
    }
}

/// Unified left workbench sidebar state (R2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchLeftState {
    /// Explicit user mode override for non-terminal workspaces (Home / Settings).
    pub mode: Option<WorkbenchLeftMode>,
    /// Independent opt-in toggle for the Terminal Quick Host Tree sidebar.
    ///
    /// Always defaults to `false` so opening a terminal shows a clean full-width
    /// terminal with nothing on the left, unaffected by Home's sidebar state.
    pub terminal_open: bool,
    /// Transient overlay drawer flag when the user expands the sidebar on a narrow window.
    pub overlay_open: bool,
}

impl WorkbenchLeftState {
    /// Width of the expanded unified left sidebar before scaling.
    pub const EXPANDED_WIDTH: f32 = 240.0;
    /// Width of the compact icon rail before scaling.
    pub const RAIL_WIDTH: f32 = 48.0;
    /// Viewport width below which the left sidebar auto-collapses to protect content width.
    pub const AUTO_COLLAPSE_BELOW: f32 = 900.0;

    /// Loads state from persisted preferences (`workbench_left_mode` and legacy `sidebar_collapsed`).
    #[must_use]
    pub fn from_preferences(
        workbench_left_mode: Option<&str>,
        sidebar_collapsed: Option<bool>,
    ) -> Self {
        let mode = workbench_left_mode
            .and_then(WorkbenchLeftMode::from_id)
            .or_else(|| {
                sidebar_collapsed.map(|collapsed| {
                    if collapsed {
                        WorkbenchLeftMode::Rail
                    } else {
                        WorkbenchLeftMode::Expanded
                    }
                })
            });
        Self {
            mode,
            terminal_open: false,
            overlay_open: false,
        }
    }

    /// Whether the viewport is narrow enough to auto-collapse the left sidebar.
    #[must_use]
    pub fn is_narrow(viewport_w: Pixels, metrics: Metrics) -> bool {
        viewport_w < metrics.scale(Self::AUTO_COLLAPSE_BELOW)
    }

    /// Resolves the inline display mode for the current frame.
    ///
    /// - Focus Mode and Desktop Fullscreen always hide all workbench chrome (`Hidden`).
    /// - Full-screen AI / Notes / Monitor workspaces default to `Rail` so their own
    ///   list + detail panes keep maximum horizontal room.
    /// - Terminal views default to `Hidden` unless the user explicitly opened the sidebar;
    ///   on narrow viewports (`< 900px` scaled) the inline sidebar stays `Hidden` and
    ///   expanding opens the non-crushing overlay drawer instead.
    /// - Home and Settings default to `Expanded` on wide screens and `Rail` on narrow screens.
    #[must_use]
    pub fn effective_inline_mode(
        &self,
        viewport_w: Pixels,
        metrics: Metrics,
        is_terminal: bool,
        is_fullscreen_tool: bool,
        focus_mode: bool,
        desktop_fullscreen: bool,
    ) -> WorkbenchLeftMode {
        if focus_mode || desktop_fullscreen {
            return WorkbenchLeftMode::Hidden;
        }
        let narrow = Self::is_narrow(viewport_w, metrics);
        if is_terminal {
            if narrow {
                return WorkbenchLeftMode::Hidden;
            }
            return if self.terminal_open {
                WorkbenchLeftMode::Expanded
            } else {
                WorkbenchLeftMode::Hidden
            };
        }
        if is_fullscreen_tool {
            // Non-terminal fullscreen workspaces (AI, Notes, Monitor) always keep the
            // 48px navigation rail visible so a persisted terminal `Hidden` mode never
            // strands the user without workspace navigation (R2).
            return WorkbenchLeftMode::Rail;
        }
        if narrow {
            // Home and Settings always auto-collapse to the 48px rail below 900px
            // regardless of a persisted `Expanded` preference; toggling opens the
            // non-crushing floating overlay drawer instead (R2).
            return WorkbenchLeftMode::Rail;
        }
        match self.mode {
            Some(WorkbenchLeftMode::Expanded) | None => WorkbenchLeftMode::Expanded,
            Some(WorkbenchLeftMode::Rail | WorkbenchLeftMode::Hidden) => WorkbenchLeftMode::Rail,
        }
    }

    /// Whether the left sidebar should render as a floating overlay drawer in the current frame.
    #[must_use]
    pub fn overlay_drawn(
        &self,
        viewport_w: Pixels,
        metrics: Metrics,
        is_fullscreen_tool: bool,
        focus_mode: bool,
        desktop_fullscreen: bool,
    ) -> bool {
        !focus_mode
            && !desktop_fullscreen
            && !is_fullscreen_tool
            && Self::is_narrow(viewport_w, metrics)
            && self.overlay_open
    }

    /// Inline logical width reserved by the left sidebar (before scaling).
    #[must_use]
    pub const fn width_for_mode(mode: WorkbenchLeftMode) -> f32 {
        match mode {
            WorkbenchLeftMode::Expanded => Self::EXPANDED_WIDTH,
            WorkbenchLeftMode::Rail => Self::RAIL_WIDTH,
            WorkbenchLeftMode::Hidden => 0.0,
        }
    }

    /// Toggles the left sidebar from a keyboard shortcut or toolbar button.
    pub fn toggle(
        &mut self,
        viewport_w: Pixels,
        metrics: Metrics,
        is_terminal: bool,
        is_fullscreen_tool: bool,
    ) {
        let narrow = Self::is_narrow(viewport_w, metrics);
        if narrow && !is_fullscreen_tool {
            self.overlay_open = !self.overlay_open;
            return;
        }
        if is_terminal {
            self.overlay_open = false;
            self.terminal_open = !self.terminal_open;
            return;
        }
        self.overlay_open = false;
        let current = self.effective_inline_mode(
            viewport_w,
            metrics,
            false,
            is_fullscreen_tool,
            false,
            false,
        );
        self.mode = Some(match current {
            WorkbenchLeftMode::Expanded => WorkbenchLeftMode::Rail,
            WorkbenchLeftMode::Rail | WorkbenchLeftMode::Hidden => WorkbenchLeftMode::Expanded,
        });
    }

    /// Explicitly sets the left sidebar mode.
    pub fn set_mode(&mut self, mode: WorkbenchLeftMode) {
        self.mode = Some(mode);
        if mode != WorkbenchLeftMode::Expanded {
            self.overlay_open = false;
            self.terminal_open = false;
        }
    }

    /// Closes the terminal Quick Host Tree sidebar so newly opened terminals always
    /// start clean with nothing on the left.
    pub fn close_terminal_sidebar(&mut self) {
        self.terminal_open = false;
        self.overlay_open = false;
    }

    /// Closes the transient narrow-window overlay drawer.
    pub fn close_overlay(&mut self) -> bool {
        if self.overlay_open {
            self.overlay_open = false;
            true
        } else {
            false
        }
    }
}

/// Tools that can be docked concurrently in the right workbench dock (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DockTool {
    /// SFTP / local file browser.
    Files,
    /// Built-in AI assistant panel.
    Ai,
    /// Runbook notes panel.
    Notes,
    /// Live system monitor panel.
    Monitor,
}

impl DockTool {
    /// Stable selector suffix for a right-dock tool.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Ai => "ai",
            Self::Notes => "notes",
            Self::Monitor => "monitor",
        }
    }
}

/// Responsive layout mode chosen by [`RightDockState`] for the current viewport width (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightDockLayout {
    /// No tools are open.
    Hidden,
    /// Two tools open side-by-side (`Terminal | Primary | Secondary`).
    SideBySide,
    /// Two tools stacked vertically in one right dock column (`Terminal | (Primary / Secondary)`).
    Stacked,
    /// One right dock column beside the terminal (with compact switcher tabs if 2 tools are open).
    SingleTabbed,
    /// Narrow viewport or focused files mode: active tool takes the full content width.
    NarrowFull,
}

/// User-selected layout preference when 2 tools are open in the right dock (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RightDockModePreference {
    /// Automatically choose SideBySide, Stacked, or SingleTabbed from viewport bounds.
    #[default]
    Auto,
    /// Prefer two columns side-by-side when viewport width permits.
    SideBySide,
    /// Prefer two panels stacked vertically when viewport width and height permit.
    Stacked,
    /// Prefer one tabbed column beside the terminal to maximize terminal width.
    SingleTabbed,
}

/// Concurrent multi-panel right dock state (R3).
///
/// Lifts the hard SFTP vs AI/Notes/Monitor exclusion and holds up to 2 open tools
/// simultaneously, preserving active tool focus and split proportions across viewport resizes.
#[derive(Clone, Debug, PartialEq)]
pub struct RightDockState {
    /// Up to 2 open tools in dock order (`slots[0]` = primary, `slots[1]` = secondary).
    slots: Vec<DockTool>,
    /// Currently focused/active tool (used for single-tabbed / narrow fallback).
    active: Option<DockTool>,
    /// Logical width of the primary right dock column (before scaling).
    pub primary_width: f32,
    /// Logical width of the secondary right dock column in side-by-side mode (before scaling).
    pub secondary_width: f32,
    /// Height ratio of the top slot in `Stacked` mode (`0.25..=0.75`).
    pub stacked_ratio: f32,
    /// Optional user layout preference when 2 tools are open.
    pub preferred_layout: RightDockModePreference,
    /// Temporarily hides the full-width dock overlay on narrow (`< 760px`) windows so the
    /// user can return to the terminal without closing or losing the open dock slots (R3).
    pub narrow_hidden: bool,
}

impl Default for RightDockState {
    fn default() -> Self {
        Self::new()
    }
}

impl RightDockState {
    /// Minimum available width (before scaling) to show 2 right-dock panels side-by-side.
    pub const WIDE_SIDE_BY_SIDE_MIN: f32 = 1180.0;
    /// Minimum available width (before scaling) to stack 2 right-dock panels vertically
    /// while preserving usable terminal width.
    pub const STACKED_MIN: f32 = 920.0;
    /// Minimum viewport height (before scaling) to stack 2 right-dock panels vertically
    /// without cramping either panel's header, content, or composer.
    pub const STACKED_MIN_HEIGHT: f32 = 680.0;
    /// Minimum available width (before scaling) to dock a single right panel beside the terminal.
    pub const SINGLE_DOCK_MIN: f32 = 760.0;
    /// Minimum horizontal room kept for the terminal pane in docked layouts (before scaling).
    pub const TERMINAL_MIN_WIDTH: f32 = 420.0;
    /// Minimum logical width of a docked panel column (before scaling).
    pub const PANEL_MIN_WIDTH: f32 = 260.0;
    /// Maximum logical width of a docked panel column (before scaling).
    pub const PANEL_MAX_WIDTH: f32 = 720.0;
    /// Default primary panel width (before scaling).
    pub const DEFAULT_PRIMARY_WIDTH: f32 = 360.0;
    /// Default secondary panel width in side-by-side mode (before scaling).
    pub const DEFAULT_SECONDARY_WIDTH: f32 = 340.0;
    /// Minimum and maximum top-slot ratio in `Stacked` mode.
    pub const MIN_STACKED_RATIO: f32 = 0.25;
    pub const MAX_STACKED_RATIO: f32 = 0.75;

    /// Creates an empty right dock with default proportions.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: Vec::with_capacity(2),
            active: None,
            primary_width: Self::DEFAULT_PRIMARY_WIDTH,
            secondary_width: Self::DEFAULT_SECONDARY_WIDTH,
            stacked_ratio: 0.5,
            preferred_layout: RightDockModePreference::Auto,
            narrow_hidden: false,
        }
    }

    /// Returns the currently open tools (0, 1, or 2 elements).
    #[must_use]
    pub fn slots(&self) -> &[DockTool] {
        &self.slots
    }

    /// Whether no dock tools are open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Whether `tool` is currently open in the right dock.
    #[must_use]
    pub fn contains(&self, tool: DockTool) -> bool {
        self.slots.contains(&tool)
    }

    /// Currently active/focused tool in the dock.
    #[must_use]
    pub fn active(&self) -> Option<DockTool> {
        self.active
            .filter(|tool| self.slots.contains(tool))
            .or_else(|| self.slots.last().copied())
    }

    /// Opens `tool` in the right dock without closing an existing compatible tool (up to 2 slots).
    ///
    /// If `tool` is already open, makes it the active tool. If 2 different tools are already
    /// open, replaces the non-active slot so the most recently used partner stays visible,
    /// returning the replaced tool so callers can notify the user.
    pub fn open(&mut self, tool: DockTool) -> Option<DockTool> {
        self.narrow_hidden = false;
        if self.slots.contains(&tool) {
            self.active = Some(tool);
            return None;
        }
        let replaced = if self.slots.len() < 2 {
            self.slots.push(tool);
            None
        } else if let Some(active) = self.active() {
            let replace_idx = self
                .slots
                .iter()
                .position(|existing| *existing != active)
                .unwrap_or(1);
            let old = self.slots[replace_idx];
            self.slots[replace_idx] = tool;
            Some(old)
        } else {
            let old = self.slots[1];
            self.slots[1] = tool;
            Some(old)
        };
        self.active = Some(tool);
        replaced
    }

    /// Whether the current viewport supports cycling between at least 2 multi-tool dock layouts.
    #[must_use]
    pub fn can_toggle_layout(
        &self,
        available_w: Pixels,
        available_h: Pixels,
        metrics: Metrics,
    ) -> bool {
        if self.slots.len() < 2 {
            return false;
        }
        let wide_min = metrics.scale(Self::WIDE_SIDE_BY_SIDE_MIN);
        let stacked_min = metrics.scale(Self::STACKED_MIN);
        let stacked_min_h = metrics.scale(Self::STACKED_MIN_HEIGHT);
        available_w >= wide_min || (available_w >= stacked_min && available_h >= stacked_min_h)
    }

    /// Cycles the multi-tool right-dock arrangement through the modes supported at the
    /// current viewport size (`SideBySide` -> `Stacked` -> `SingleTabbed` -> `SideBySide`,
    /// omitting modes the viewport cannot fit).
    pub fn cycle_layout(
        &mut self,
        available_w: Pixels,
        available_h: Pixels,
        metrics: Metrics,
    ) -> RightDockLayout {
        let wide_min = metrics.scale(Self::WIDE_SIDE_BY_SIDE_MIN);
        let stacked_min = metrics.scale(Self::STACKED_MIN);
        let stacked_min_h = metrics.scale(Self::STACKED_MIN_HEIGHT);
        let can_side = available_w >= wide_min;
        let can_stacked = available_w >= stacked_min && available_h >= stacked_min_h;
        let current = self.layout_for_size(available_w, available_h, metrics, false, true);
        let next = match current {
            RightDockLayout::SideBySide => {
                if can_stacked {
                    RightDockModePreference::Stacked
                } else {
                    RightDockModePreference::SingleTabbed
                }
            }
            RightDockLayout::Stacked => RightDockModePreference::SingleTabbed,
            RightDockLayout::SingleTabbed => {
                if can_side {
                    RightDockModePreference::SideBySide
                } else if can_stacked {
                    RightDockModePreference::Stacked
                } else {
                    RightDockModePreference::SingleTabbed
                }
            }
            RightDockLayout::Hidden | RightDockLayout::NarrowFull => RightDockModePreference::Auto,
        };
        self.preferred_layout = next;
        self.layout_for_size(available_w, available_h, metrics, false, true)
    }

    /// Replaces `from` with `to` in-place (used when switching between AI and Notes inside
    /// the shared AI/Notes header tab bar).
    pub fn replace_slot(&mut self, from: DockTool, to: DockTool) {
        self.narrow_hidden = false;
        if from == to {
            self.open(to);
            return;
        }
        if self.slots.contains(&to) {
            // Both were already open: just focus `to`.
            self.active = Some(to);
            return;
        }
        if let Some(idx) = self.slots.iter().position(|existing| *existing == from) {
            self.slots[idx] = to;
            self.active = Some(to);
        } else {
            self.open(to);
        }
    }

    /// Selects `tool` as active if it is currently open.
    pub fn focus(&mut self, tool: DockTool) {
        if self.slots.contains(&tool) {
            self.narrow_hidden = false;
            self.active = Some(tool);
        }
    }

    /// Closes `tool` from the right dock, keeping any other open tool intact.
    pub fn close(&mut self, tool: DockTool) -> bool {
        let Some(idx) = self.slots.iter().position(|existing| *existing == tool) else {
            return false;
        };
        self.slots.remove(idx);
        if self.active == Some(tool) {
            self.active = self.slots.last().copied();
        }
        true
    }

    /// Closes all tools except those matching `keep`.
    pub fn retain(&mut self, mut keep: impl FnMut(DockTool) -> bool) {
        self.slots.retain(|tool| keep(*tool));
        if self.active.is_some_and(|tool| !self.slots.contains(&tool)) {
            self.active = self.slots.last().copied();
        }
    }

    /// Clamps and updates `stacked_ratio`.
    pub fn set_stacked_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() {
            self.stacked_ratio = ratio.clamp(Self::MIN_STACKED_RATIO, Self::MAX_STACKED_RATIO);
        }
    }

    /// Resolves the responsive layout for the open tools at `available_w` assuming
    /// sufficient vertical room for stacking.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn layout_for(
        &self,
        available_w: Pixels,
        metrics: Metrics,
        files_focused: bool,
        files_dock_capable: bool,
    ) -> RightDockLayout {
        self.layout_for_size(
            available_w,
            metrics.scale(Self::STACKED_MIN_HEIGHT),
            metrics,
            files_focused,
            files_dock_capable,
        )
    }

    /// Resolves the responsive layout for the open tools at `(available_w, available_h)`.
    #[must_use]
    pub fn layout_for_size(
        &self,
        available_w: Pixels,
        available_h: Pixels,
        metrics: Metrics,
        files_focused: bool,
        files_dock_capable: bool,
    ) -> RightDockLayout {
        if self.slots.is_empty() {
            return RightDockLayout::Hidden;
        }
        let resolved = if self.slots.len() == 1 && self.slots[0] == DockTool::Files {
            // When Files is the sole open tool and explicitly focused (full-width mode) or
            // the window is narrower than the SFTP dock threshold, preserve full-width Files.
            if files_focused || !files_dock_capable {
                RightDockLayout::NarrowFull
            } else {
                RightDockLayout::SingleTabbed
            }
        } else if files_focused && self.active() == Some(DockTool::Files) {
            RightDockLayout::NarrowFull
        } else {
            let wide_min = metrics.scale(Self::WIDE_SIDE_BY_SIDE_MIN);
            let stacked_min = metrics.scale(Self::STACKED_MIN);
            let stacked_min_h = metrics.scale(Self::STACKED_MIN_HEIGHT);
            let single_min = metrics.scale(Self::SINGLE_DOCK_MIN);

            if self.slots.len() >= 2 {
                let can_side = available_w >= wide_min;
                let can_stacked = available_w >= stacked_min && available_h >= stacked_min_h;
                if available_w < single_min {
                    RightDockLayout::NarrowFull
                } else {
                    match self.preferred_layout {
                        RightDockModePreference::SingleTabbed => RightDockLayout::SingleTabbed,
                        RightDockModePreference::Stacked if can_stacked => RightDockLayout::Stacked,
                        RightDockModePreference::SideBySide if can_side => {
                            RightDockLayout::SideBySide
                        }
                        RightDockModePreference::Auto
                        | RightDockModePreference::SideBySide
                        | RightDockModePreference::Stacked => {
                            if can_side {
                                RightDockLayout::SideBySide
                            } else if can_stacked {
                                RightDockLayout::Stacked
                            } else {
                                RightDockLayout::SingleTabbed
                            }
                        }
                    }
                }
            } else if available_w >= single_min {
                RightDockLayout::SingleTabbed
            } else {
                RightDockLayout::NarrowFull
            }
        };
        if resolved == RightDockLayout::NarrowFull && self.narrow_hidden {
            RightDockLayout::Hidden
        } else {
            resolved
        }
    }

    /// Whether `tool` is actually visible on screen under `layout`.
    #[cfg(test)]
    #[must_use]
    pub fn is_visible(&self, tool: DockTool, layout: RightDockLayout) -> bool {
        match layout {
            RightDockLayout::Hidden => false,
            RightDockLayout::SideBySide | RightDockLayout::Stacked => self.contains(tool),
            RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull => {
                self.active() == Some(tool)
            }
        }
    }

    /// Computes clamped pixel widths `(primary_w, secondary_w)` for `SideBySide` mode so
    /// the terminal keeps at least `TERMINAL_MIN_WIDTH`.
    #[must_use]
    pub fn side_by_side_widths(&self, available_w: Pixels, metrics: Metrics) -> (Pixels, Pixels) {
        let avail = f32::from(available_w);
        let min_term = f32::from(metrics.scale(Self::TERMINAL_MIN_WIDTH));
        let min_panel = f32::from(metrics.scale(Self::PANEL_MIN_WIDTH));
        let max_total = (avail - min_term).max(min_panel * 2.0);
        let desired_primary = f32::from(metrics.scale(self.primary_width)).max(min_panel);
        let desired_secondary = f32::from(metrics.scale(self.secondary_width)).max(min_panel);
        let total = desired_primary + desired_secondary;
        if total <= max_total {
            (gpui::px(desired_primary), gpui::px(desired_secondary))
        } else {
            let ratio = (max_total / total).clamp(0.1, 1.0);
            let p = (desired_primary * ratio).max(min_panel * 0.85);
            let s = (max_total - p).max(min_panel * 0.85);
            (gpui::px(p.round()), gpui::px(s.round()))
        }
    }
}

/// Tabs hosted inside the non-blocking collapsible bottom drawer (R3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BottomDrawerTab {
    /// Active and recent SFTP/SCP/in-band file transfers.
    #[default]
    Transfers,
    /// SSH local/remote/dynamic port forwarding rules and live tunnels.
    Forwards,
    /// Active terminal pane's shell-integrated command blocks.
    Blocks,
    /// Device-local cross-session command history with quick AI/Snippet/Note actions.
    History,
    /// Bottom-docked SFTP file browser paired beneath the active terminal (R6).
    Files,
}

impl BottomDrawerTab {
    /// Stable preference identifier stored in `preferences.json`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Transfers => "transfers",
            Self::Forwards => "forwards",
            Self::Blocks => "blocks",
            Self::History => "history",
            Self::Files => "files",
        }
    }

    /// Parses a stored preference string into a [`BottomDrawerTab`].
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim() {
            "transfers" => Some(Self::Transfers),
            "forwards" => Some(Self::Forwards),
            "blocks" => Some(Self::Blocks),
            "history" => Some(Self::History),
            "files" => Some(Self::Files),
            _ => None,
        }
    }
}

/// Non-blocking collapsible bottom drawer state (R3).
#[derive(Clone, Debug, PartialEq)]
pub struct BottomDrawerState {
    /// Whether the bottom drawer is currently expanded.
    pub open: bool,
    /// Currently selected tab inside the drawer.
    pub tab: BottomDrawerTab,
    /// User-chosen logical height before clamping to viewport bounds.
    pub height: f32,
    /// Whether the drawer is temporarily expanded to its maximum safe height.
    pub maximized: bool,
}

impl Default for BottomDrawerState {
    fn default() -> Self {
        Self::new()
    }
}

impl BottomDrawerState {
    /// Minimum vertical height reserved for the central terminal above the drawer.
    pub const TERMINAL_MIN_HEIGHT: f32 = 140.0;
    /// Logical height of the draggable top resize handle.
    pub const HANDLE_HEIGHT: f32 = 6.0;

    /// Creates a collapsed drawer with default height and tab.
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            tab: BottomDrawerTab::Transfers,
            height: DEFAULT_BOTTOM_DRAWER_HEIGHT,
            maximized: false,
        }
    }

    /// Loads drawer state from persisted preferences.
    #[must_use]
    pub fn from_preferences(open: Option<bool>, height: Option<f32>, tab: Option<&str>) -> Self {
        let clamped_height = match height {
            Some(v) if v.is_finite() => v.clamp(MIN_BOTTOM_DRAWER_HEIGHT, MAX_BOTTOM_DRAWER_HEIGHT),
            _ => DEFAULT_BOTTOM_DRAWER_HEIGHT,
        };
        Self {
            open: open.unwrap_or(false),
            tab: tab
                .and_then(BottomDrawerTab::from_id)
                .unwrap_or(BottomDrawerTab::Transfers),
            height: clamped_height,
            maximized: false,
        }
    }

    /// Opens the drawer on `tab`.
    pub fn open_tab(&mut self, tab: BottomDrawerTab) {
        self.tab = tab;
        self.open = true;
    }

    /// Collapses the drawer without affecting running transfers or forwards.
    pub fn close(&mut self) -> bool {
        if self.open {
            self.open = false;
            self.maximized = false;
            true
        } else {
            false
        }
    }

    /// Sets and clamps the preferred drawer height.
    pub fn set_height(&mut self, logical_height: f32) {
        if logical_height.is_finite() {
            self.height = logical_height.clamp(MIN_BOTTOM_DRAWER_HEIGHT, MAX_BOTTOM_DRAWER_HEIGHT);
            self.maximized = false;
        }
    }

    /// Toggles maximized height mode (still respecting [`Self::TERMINAL_MIN_HEIGHT`]).
    pub fn toggle_maximized(&mut self) {
        if self.open {
            self.maximized = !self.maximized;
        }
    }

    /// Computes the clamped drawer height in logical pixels so the central terminal
    /// always retains at least [`Self::TERMINAL_MIN_HEIGHT`] visible rows.
    #[must_use]
    pub fn clamped_height(&self, workspace_height: f32) -> f32 {
        let max_safe = (workspace_height - Self::TERMINAL_MIN_HEIGHT).max(0.0);
        if max_safe <= 0.0 {
            return 0.0;
        }
        let max_allowed = max_safe.min(MAX_BOTTOM_DRAWER_HEIGHT);
        if self.maximized {
            return max_safe;
        }
        let min_allowed = MIN_BOTTOM_DRAWER_HEIGHT.min(max_allowed);
        self.height.clamp(min_allowed, max_allowed)
    }
}

/// Focusable top-level region of the terminal workbench (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkbenchRegion {
    /// Unified collapsible left sidebar (when Expanded or shown as a narrow overlay).
    LeftSidebar,
    /// Central terminal / desktop workspace slot.
    CenterTerminal,
    /// One visibly mounted tool slot in the right workbench dock.
    RightDock(DockTool),
    /// Collapsible bottom workbench drawer (when expanded with positive rendered height).
    BottomDrawer,
}

/// Computes the next or previous workbench region in `visible` relative to `current`.
///
/// Returns `None` when fewer than two regions are visible so the keystroke propagates
/// untouched to the focused surface (for example, `F6` inside a terminal program).
#[must_use]
pub fn step_workbench_region(
    visible: &[WorkbenchRegion],
    current: Option<WorkbenchRegion>,
    forward: bool,
) -> Option<WorkbenchRegion> {
    if visible.len() < 2 {
        return None;
    }
    let next_idx = match current.and_then(|c| visible.iter().position(|r| *r == c)) {
        Some(idx) if forward => (idx + 1) % visible.len(),
        Some(idx) => (idx + visible.len() - 1) % visible.len(),
        None if forward => 0,
        None => visible.len() - 1,
    };
    Some(visible[next_idx])
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;
    use crate::app::theme::{EffectiveDensity, Zoom};

    #[test]
    fn left_sidebar_adapts_across_pages_narrow_windows_and_focus_mode() {
        let metrics = Metrics::with_density(Zoom::Regular, EffectiveDensity::Regular);
        let mut left = WorkbenchLeftState::default();

        // Default on wide Home is Expanded; on narrow Home auto-collapses to Rail.
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, false, false, false, false),
            WorkbenchLeftMode::Expanded
        );
        assert_eq!(
            left.effective_inline_mode(px(720.0), metrics, false, false, false, false),
            WorkbenchLeftMode::Rail
        );

        // Default on Terminal is Hidden; toggling on wide expands inline.
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, true, false, false, false),
            WorkbenchLeftMode::Hidden
        );
        left.toggle(px(1440.0), metrics, true, false);
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, true, false, false, false),
            WorkbenchLeftMode::Expanded
        );

        // Focus Mode and Desktop Fullscreen hide all left chrome unconditionally.
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, true, false, true, false),
            WorkbenchLeftMode::Hidden
        );
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, true, false, false, true),
            WorkbenchLeftMode::Hidden
        );

        // On narrow Terminal (< 900px), inline stays Hidden and toggle opens overlay drawer.
        assert_eq!(
            left.effective_inline_mode(px(720.0), metrics, true, false, false, false),
            WorkbenchLeftMode::Hidden
        );
        assert!(!left.overlay_drawn(px(720.0), metrics, false, false, false));
        left.toggle(px(720.0), metrics, true, false);
        assert!(left.overlay_drawn(px(720.0), metrics, false, false, false));
        // Focus mode suppresses overlay too.
        assert!(!left.overlay_drawn(px(720.0), metrics, false, true, false));
        left.close_overlay();

        // Persisted `Hidden` from a terminal never strands non-terminal workspaces without nav.
        left.set_mode(WorkbenchLeftMode::Hidden);
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, false, false, false, false),
            WorkbenchLeftMode::Rail
        );
        assert_eq!(
            left.effective_inline_mode(px(1440.0), metrics, false, true, false, false),
            WorkbenchLeftMode::Rail
        );

        // Persisted legacy `sidebar_collapsed = Some(false)` (Home expanded) must NEVER
        // leak into Terminal views — terminals always default to Hidden (nothing on the left).
        let legacy_home_expanded = WorkbenchLeftState::from_preferences(None, Some(false));
        assert_eq!(
            legacy_home_expanded.effective_inline_mode(
                px(1440.0),
                metrics,
                true,
                false,
                false,
                false
            ),
            WorkbenchLeftMode::Hidden
        );
        assert_eq!(
            legacy_home_expanded.effective_inline_mode(
                px(1440.0),
                metrics,
                false,
                false,
                false,
                false
            ),
            WorkbenchLeftMode::Expanded
        );

        // Persisted `Expanded` still auto-collapses to Rail on Home/Settings below 900px,
        // and toggling opens the non-crushing overlay instead of cramming 240px inline.
        left.set_mode(WorkbenchLeftMode::Expanded);
        assert_eq!(
            left.effective_inline_mode(px(720.0), metrics, false, false, false, false),
            WorkbenchLeftMode::Rail
        );
        left.toggle(px(720.0), metrics, false, false);
        assert!(left.overlay_drawn(px(720.0), metrics, false, false, false));
        assert_eq!(
            left.effective_inline_mode(px(720.0), metrics, false, false, false, false),
            WorkbenchLeftMode::Rail
        );
    }

    #[test]
    fn right_dock_allows_two_concurrent_tools_and_degrades_responsively() {
        let metrics = Metrics::with_density(Zoom::Regular, EffectiveDensity::Regular);
        let mut dock = RightDockState::new();
        assert_eq!(
            dock.layout_for(px(1920.0), metrics, false, true),
            RightDockLayout::Hidden
        );

        // Opening Files and AI together keeps both open (exclusion lifted).
        assert_eq!(dock.open(DockTool::Files), None);
        assert_eq!(dock.open(DockTool::Ai), None);
        assert_eq!(dock.slots(), &[DockTool::Files, DockTool::Ai]);
        assert_eq!(dock.active(), Some(DockTool::Ai));

        // Wide screen -> SideBySide (both visible), with explicit layout cycling.
        let wide = dock.layout_for(px(1920.0), metrics, false, true);
        assert_eq!(wide, RightDockLayout::SideBySide);
        assert!(dock.is_visible(DockTool::Files, wide));
        assert!(dock.is_visible(DockTool::Ai, wide));
        assert!(dock.can_toggle_layout(px(1920.0), px(900.0), metrics));
        assert_eq!(
            dock.cycle_layout(px(1920.0), px(900.0), metrics),
            RightDockLayout::Stacked
        );
        assert_eq!(
            dock.cycle_layout(px(1920.0), px(900.0), metrics),
            RightDockLayout::SingleTabbed
        );
        assert_eq!(
            dock.cycle_layout(px(1920.0), px(900.0), metrics),
            RightDockLayout::SideBySide
        );
        dock.preferred_layout = RightDockModePreference::Auto;

        // Medium-wide & laptop height (>= 680px) -> Stacked (both visible vertically).
        let stacked = dock.layout_for_size(px(1020.0), px(720.0), metrics, false, true);
        assert_eq!(stacked, RightDockLayout::Stacked);
        assert!(dock.is_visible(DockTool::Files, stacked));
        assert!(dock.is_visible(DockTool::Ai, stacked));

        // Medium-wide but very short (< 680px) -> SingleTabbed so neither stacked panel
        // gets vertically crushed or clips its bottom controls.
        let short_medium = dock.layout_for_size(px(1122.0), px(640.0), metrics, false, true);
        assert_eq!(short_medium, RightDockLayout::SingleTabbed);
        assert!(dock.is_visible(DockTool::Ai, short_medium));
        assert!(dock.contains(DockTool::Files));

        // Narrower -> SingleTabbed (active tool visible, partner preserved in slots).
        let tabbed = dock.layout_for(px(820.0), metrics, false, true);
        assert_eq!(tabbed, RightDockLayout::SingleTabbed);
        assert!(dock.is_visible(DockTool::Ai, tabbed));
        assert!(!dock.is_visible(DockTool::Files, tabbed));
        assert!(dock.contains(DockTool::Files));

        // Very narrow -> NarrowFull.
        let narrow = dock.layout_for(px(680.0), metrics, false, false);
        assert_eq!(narrow, RightDockLayout::NarrowFull);

        // Back-to-terminal on NarrowFull hides the narrow overlay while preserving both slots.
        dock.narrow_hidden = true;
        assert_eq!(
            dock.layout_for(px(680.0), metrics, false, false),
            RightDockLayout::Hidden
        );
        assert_eq!(dock.slots(), &[DockTool::Files, DockTool::Ai]);
        // Widening the window still shows the preserved slots normally.
        assert_eq!(
            dock.layout_for(px(1920.0), metrics, false, true),
            RightDockLayout::SideBySide
        );
        // Re-focusing or opening a tool clears narrow_hidden.
        dock.focus(DockTool::Ai);
        assert_eq!(
            dock.layout_for(px(680.0), metrics, false, false),
            RightDockLayout::NarrowFull
        );

        // Opening a 3rd tool replaces the inactive slot while keeping active partner
        // and reports the replaced tool for user feedback.
        assert_eq!(dock.open(DockTool::Monitor), Some(DockTool::Files));
        assert_eq!(dock.slots().len(), 2);
        assert!(dock.contains(DockTool::Ai));
        assert!(dock.contains(DockTool::Monitor));
        assert_eq!(dock.active(), Some(DockTool::Monitor));

        // Closing one leaves the other active.
        assert!(dock.close(DockTool::Monitor));
        assert_eq!(dock.slots(), &[DockTool::Ai]);
        assert_eq!(dock.active(), Some(DockTool::Ai));
    }

    #[test]
    fn bottom_drawer_respects_terminal_row_floor_and_persists_state() {
        let mut drawer =
            BottomDrawerState::from_preferences(Some(true), Some(300.0), Some("history"));
        assert!(drawer.open);
        assert_eq!(drawer.tab, BottomDrawerTab::History);
        assert_eq!(drawer.height, 300.0);

        // Normal 720px workspace: 300px fits with 420px left for terminal (>= 140px floor).
        assert_eq!(drawer.clamped_height(720.0), 300.0);

        // Cramped 320px workspace: clamped to 180px so terminal keeps >= 140px.
        assert_eq!(drawer.clamped_height(320.0), 180.0);

        // Maximized drawer still preserves TERMINAL_MIN_HEIGHT floor.
        drawer.toggle_maximized();
        assert_eq!(drawer.clamped_height(600.0), 460.0);

        // Closing clears maximized without losing selected tab.
        assert!(drawer.close());
        assert!(!drawer.open);
        assert!(!drawer.maximized);
        assert_eq!(drawer.tab, BottomDrawerTab::History);

        // Files tab roundtrips through preference IDs cleanly (R6).
        assert_eq!(
            BottomDrawerTab::from_id(BottomDrawerTab::Files.id()),
            Some(BottomDrawerTab::Files)
        );
        drawer.open_tab(BottomDrawerTab::Files);
        assert!(drawer.open);
        assert_eq!(drawer.tab, BottomDrawerTab::Files);
    }

    #[test]
    fn workbench_region_step_cycles_forward_backward_and_ignores_single_region() {
        let single = [WorkbenchRegion::CenterTerminal];
        assert_eq!(
            step_workbench_region(&single, Some(WorkbenchRegion::CenterTerminal), true),
            None
        );
        assert_eq!(step_workbench_region(&single, None, false), None);

        let all = [
            WorkbenchRegion::LeftSidebar,
            WorkbenchRegion::CenterTerminal,
            WorkbenchRegion::RightDock(DockTool::Files),
            WorkbenchRegion::RightDock(DockTool::Ai),
            WorkbenchRegion::BottomDrawer,
        ];
        // Unfocused starts at first (forward) or last (backward).
        assert_eq!(
            step_workbench_region(&all, None, true),
            Some(WorkbenchRegion::LeftSidebar)
        );
        assert_eq!(
            step_workbench_region(&all, None, false),
            Some(WorkbenchRegion::BottomDrawer)
        );

        // Forward full wrap-around.
        let mut cursor = Some(WorkbenchRegion::CenterTerminal);
        let mut visited_fwd = Vec::new();
        for _ in 0..all.len() {
            cursor = step_workbench_region(&all, cursor, true);
            visited_fwd.push(cursor.unwrap());
        }
        assert_eq!(
            visited_fwd,
            vec![
                WorkbenchRegion::RightDock(DockTool::Files),
                WorkbenchRegion::RightDock(DockTool::Ai),
                WorkbenchRegion::BottomDrawer,
                WorkbenchRegion::LeftSidebar,
                WorkbenchRegion::CenterTerminal,
            ]
        );

        // Backward full wrap-around.
        let mut visited_back = Vec::new();
        for _ in 0..all.len() {
            cursor = step_workbench_region(&all, cursor, false);
            visited_back.push(cursor.unwrap());
        }
        assert_eq!(
            visited_back,
            vec![
                WorkbenchRegion::LeftSidebar,
                WorkbenchRegion::BottomDrawer,
                WorkbenchRegion::RightDock(DockTool::Ai),
                WorkbenchRegion::RightDock(DockTool::Files),
                WorkbenchRegion::CenterTerminal,
            ]
        );
    }
}
