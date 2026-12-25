//! The settings page: a calm single-level grouped category sidebar on the left and a
//! focused single-category canvas on the right (R12, R13).
//!
//! Narrow windows (`< 780px`) collapse the sidebar into a single-row horizontally
//! scrollable category pill bar paired with a compact global search button — never
//! double-stacked pickers. Cross-category search (`Cmd/Ctrl+F`) jumps directly to any
//! setting, highlights it, and focuses its live control.

use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, SharedString, Stateful,
    Window, div, px,
};

use super::ShelluneView;
use crate::app::components;
use crate::app::copy::{self, Locale, UxStrings};
use crate::app::hosts::{ConnectionField, connection_problem_text};
use crate::app::icons::{self, Icon};
use crate::app::keymap;
use crate::app::nav::Destination;
use crate::app::terminal::{self, FontPickerOption, TerminalFontKind};
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{
    self, EffectiveDensity, Elevated, Elevation, Metrics, Motion, Tone, UiDensity, Zoom, palette,
    spacing,
};
use crate::app::workspace::{AttentionKind, NotifyKind};

mod search;
use search::SettingsSearch;

/// Width below which the sidebar collapses into the compact top category bar (R13).
const TWO_COLUMN_WIDTH: f32 = 780.0;

/// Width of the single-level grouped navigation sidebar, before zoom scaling.
const NAV_WIDTH: f32 = 224.0;

/// Maximum reading width of the right-hand settings column on standard viewports, before scaling.
const SECTIONS_MAX_WIDTH: f32 = 780.0;

/// Maximum total width of the centered Settings workspace container on standard viewports, before scaling.
const PAGE_MAX_WIDTH: f32 = 1080.0;

/// Viewport width above which Settings containers begin expanding smoothly for wide monitors (R1).
const WIDE_EXPAND_START_WIDTH: f32 = 1280.0;

/// Share of extra viewport width beyond [`WIDE_EXPAND_START_WIDTH`] allocated to Settings content (R1).
const WIDE_EXPAND_RATIO: f32 = 0.72;

/// Upper cap on the right-hand Settings column on ultra-wide monitors so lines stay comfortable.
const SECTIONS_WIDE_MAX_WIDTH: f32 = 1520.0;

/// Upper cap on the total Settings workspace container on ultra-wide monitors.
const PAGE_WIDE_MAX_WIDTH: f32 = 1840.0;

/// Computes smooth, viewport-aware `(page_max_width, sections_max_width)` for Settings (R1).
///
/// Standard and narrow viewports (`<= 1280px`) keep the classic focused reading widths;
/// wide viewports (`>= 1600px`, 1080p desktop, QHD/4K) expand smoothly to reclaim side
/// gutters without letting prose columns grow unbounded.
#[must_use]
fn settings_container_widths(viewport_w: f32, metrics: Metrics) -> (gpui::Pixels, gpui::Pixels) {
    let base_page = f32::from(metrics.scale(PAGE_MAX_WIDTH));
    let base_sections = f32::from(metrics.scale(SECTIONS_MAX_WIDTH));
    let extra = (viewport_w - WIDE_EXPAND_START_WIDTH).max(0.0) * WIDE_EXPAND_RATIO;
    let page_max = (base_page + extra).min(PAGE_WIDE_MAX_WIDTH.max(base_page));
    let sections_max = (base_sections + extra).min(SECTIONS_WIDE_MAX_WIDTH.max(base_sections));
    (px(page_max), px(sections_max))
}

/// Minimum viewport height to pin the Terminal live preview above the scrolling controls.
/// Below this height (e.g. 720×480), the preview scrolls at the top of the Terminal page so
/// controls always retain comfortable vertical room.
const TERMINAL_STICKY_PREVIEW_MIN_HEIGHT: f32 = 540.0;

/// Least width of a settings row's label column before the control wraps underneath.
const ROW_LABEL_MIN_WIDTH: f32 = 200.0;

/// Least width of a shortcut row's name column before its keys wrap underneath.
const KEYS_NAME_MIN_WIDTH: f32 = 180.0;

/// Maximum width of the hosts file path before truncation.
const PATH_MAX_WIDTH: f32 = 360.0;

/// Width of the value cell inside unified settings steppers ("14 px", "1.25×").
const STEPPER_VALUE_WIDTH: f32 = 60.0;

/// Width of one stepper +/- button so Font Size and Line Height match pixel-for-pixel.
const STEPPER_BUTTON_WIDTH: f32 = 34.0;

/// Width of each numeric input in the terminal history suggestion length bounds row.
const HISTORY_BOUNDS_FIELD_WIDTH: f32 = 132.0;

/// Minimum width of the monitor polling interval stepper value cell ("3s", "30s").
const MONITOR_INTERVAL_VALUE_MIN_WIDTH: f32 = 34.0;

/// What the terminal preview shows of a face's ligatures (R9, R12).
const LIGATURE_SAMPLE: &str = "-> != => ===";

/// Mixed ASCII + CJK sample shown inside the live terminal preview (R12).
const CJK_PREVIEW_SAMPLE: &str = "中文排版 · 0O 1lI · 状态正常";

/// Short sample rendered inside each Primary font dropdown row (R12).
const FONT_SAMPLE_PRIMARY: &str = "Aa 0O ->";

/// Short sample rendered inside each CJK font dropdown row (R12).
const FONT_SAMPLE_CJK: &str = "中文 Aa";

/// Width of one number input on the Connection page.
const NUMBER_FIELD_WIDTH: f32 = 84.0;

/// Width of the scrollback line-limit input field.
const SCROLLBACK_FIELD_WIDTH: f32 = 116.0;

/// Maximum width of a validation refusal under a Connection number field.
const NUMBER_PROBLEM_WIDTH: f32 = 220.0;

/// Overscan around the visible scroll viewport for Terminal sub-blocks, in pixels.
const TERMINAL_BLOCK_OVERSCAN: f32 = 280.0;

/// Overscan around the visible scroll viewport for Keyboard Shortcuts rows, in pixels.
const KEYS_ROW_OVERSCAN: f32 = 260.0;

/// Estimated unscaled height of one standard Keyboard Shortcuts row before first measurement.
const KEYS_ROW_DEFAULT_HEIGHT: f32 = 60.0;

/// Estimated unscaled offset of the first Keyboard Shortcuts row inside the settings
/// scroll area, used until the rows' real origin has been measured.
const KEYS_ROWS_DEFAULT_ORIGIN: f32 = 100.0;

/// A Keyboard Shortcuts row height change smaller than this, in pixels, is layout
/// rounding: it neither replaces the measured height nor moves the scroll offset.
const KEYS_ROW_REMEASURE_SLACK: f32 = 0.5;

/// Overscan around the visible scroll viewport for Installed Font Picker rows, in pixels.
const FONT_PICKER_ROW_OVERSCAN: f32 = 120.0;

/// Estimated unscaled height of one font option row inside the font picker dropdown.
const FONT_PICKER_ROW_DEFAULT_HEIGHT: f32 = 30.0;

/// Estimated unscaled height of one section header row inside the font picker dropdown.
const FONT_PICKER_HEADER_DEFAULT_HEIGHT: f32 = 26.0;

/// Corner radius of the cursor in the terminal preview.
const PREVIEW_CURSOR_RADIUS: f32 = 1.0;

/// Width of a beam and height of an underline cursor in the terminal preview.
const PREVIEW_CURSOR_STROKE: f32 = 2.0;

/// Gap between selected text and the cursor in the terminal preview.
const PREVIEW_CURSOR_GAP: f32 = 2.0;

/// Horizontal padding around selected text in the terminal preview.
const PREVIEW_SELECTION_PADDING: f32 = 3.0;

/// Corner radius of selected text in the terminal preview.
const PREVIEW_SELECTION_RADIUS: f32 = 2.0;

/// Size of the decorative mini window dots in the live terminal preview chrome.
const PREVIEW_WINDOW_DOT_SIZE: f32 = 7.0;

/// Height of the miniature terminal swatch strip inside each color scheme card (R13).
const SCHEME_SWATCH_HEIGHT: f32 = 36.0;

/// Prompt glyph text size inside a color scheme swatch strip.
const SCHEME_TAG_TEXT: f32 = 11.0;

/// Diameter of each ANSI color dot inside a color scheme swatch strip.
const SCHEME_DOT_SIZE: f32 = 7.0;

/// Gap between ANSI color dots inside a color scheme swatch strip.
const SCHEME_DOT_GAP: f32 = 4.0;

/// Minimum width of a base scheme tile (Follow app / Dark / Light).
const SCHEME_TILE_COMPACT_MIN_WIDTH: f32 = 148.0;

/// Minimum width of a built-in theme tile in the responsive gallery (R13).
const SCHEME_TILE_MIN_WIDTH: f32 = 164.0;

/// Target width of a built-in theme tile in the responsive gallery (R13).
const SCHEME_TILE_WIDTH: f32 = 172.0;

/// Minimum width of each font picker trigger column before wrapping vertically.
const FONT_COLUMN_MIN_WIDTH: f32 = 240.0;

/// Maximum height of the independently scrolling installed-font candidate list (R12).
const FONT_PICKER_LIST_MAX_HEIGHT: f32 = 240.0;

/// Logical sidebar group in the reorganized 4-group Settings rail (R9, R13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavGroup {
    General,
    Connections,
    AiMcp,
    System,
}

impl NavGroup {
    const ALL: [Self; 4] = [Self::General, Self::Connections, Self::AiMcp, Self::System];

    fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Connections => "connections",
            Self::AiMcp => "ai-mcp",
            Self::System => "system",
        }
    }

    fn label(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::General => ux.settings_group_general,
            Self::Connections => ux.settings_group_connections,
            Self::AiMcp => ux.settings_group_ai_mcp,
            Self::System => ux.settings_group_system,
        }
    }

    fn categories(self) -> &'static [Category] {
        match self {
            Self::General => &[
                Category::Appearance,
                Category::Terminal,
                Category::Keys,
                Category::Notices,
            ],
            Self::Connections => &[Category::Connection, Category::Monitor],
            Self::AiMcp => &[
                Category::Workspace,
                Category::McpServer,
                Category::ExternalMcp,
            ],
            Self::System => &[
                Category::Security,
                Category::Data,
                Category::Sync,
                Category::About,
            ],
        }
    }
}

/// Which terminal font combobox dropdown is currently open (R12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalFontPickerTarget {
    Primary,
    Cjk,
}

impl TerminalFontPickerTarget {
    const fn kind(self) -> TerminalFontKind {
        match self {
            Self::Primary => TerminalFontKind::Primary,
            Self::Cjk => TerminalFontKind::Cjk,
        }
    }
}

/// Cached filtered font catalog so scrolling the font picker does not re-normalize and
/// re-filter hundreds of installed system fonts on every frame.
struct CachedFontCatalog {
    target: TerminalFontPickerTarget,
    query: String,
    installed_rev: u64,
    catalog: std::rc::Rc<terminal::FontPickerCatalog>,
}

/// Measured row heights for virtualizing the installed-font picker dropdown list.
struct FontPickerVirtualState {
    key: Option<(
        TerminalFontPickerTarget,
        String,
        u64,
        theme::Zoom,
        EffectiveDensity,
    )>,
    option_height: gpui::Pixels,
    header_height: gpui::Pixels,
    #[cfg(test)]
    last_hydrated_rows: usize,
}

impl FontPickerVirtualState {
    fn new() -> Self {
        Self {
            key: None,
            option_height: px(FONT_PICKER_ROW_DEFAULT_HEIGHT),
            header_height: px(FONT_PICKER_HEADER_DEFAULT_HEIGHT),
            #[cfg(test)]
            last_hydrated_rows: 0,
        }
    }
}

/// State of the searchable installed-font combobox pickers in Terminal settings (R12).
pub(super) struct TerminalFontPickerState {
    pub open_target: Option<TerminalFontPickerTarget>,
    pub search_field: Entity<TextField>,
    pub last_query: String,
    pub highlighted_index: usize,
    pub scroll: gpui::ScrollHandle,
    pub primary_trigger_focus: FocusHandle,
    pub cjk_trigger_focus: FocusHandle,
    catalog_cache: std::cell::RefCell<Option<CachedFontCatalog>>,
    virtual_state: std::rc::Rc<std::cell::RefCell<FontPickerVirtualState>>,
}

impl TerminalFontPickerState {
    pub(super) fn new(ux: &UxStrings, cx: &mut Context<ShelluneView>) -> Self {
        let search_field = cx.new(|cx| {
            let mut field = TextField::new(ux.settings_font_search_placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        Self {
            open_target: None,
            search_field,
            last_query: String::new(),
            highlighted_index: 0,
            scroll: gpui::ScrollHandle::new(),
            primary_trigger_focus: cx.focus_handle().tab_stop(true),
            cjk_trigger_focus: cx.focus_handle().tab_stop(true),
            catalog_cache: std::cell::RefCell::new(None),
            virtual_state: std::rc::Rc::new(std::cell::RefCell::new(FontPickerVirtualState::new())),
        }
    }

    fn filtered_catalog(
        &self,
        installed: &[String],
        installed_rev: u64,
        query: &str,
        target: TerminalFontPickerTarget,
    ) -> std::rc::Rc<terminal::FontPickerCatalog> {
        if let Some(cached) = self.catalog_cache.borrow().as_ref()
            && cached.target == target
            && cached.installed_rev == installed_rev
            && cached.query == query
        {
            return cached.catalog.clone();
        }
        let catalog = std::rc::Rc::new(terminal::filter_font_candidates(
            installed,
            query,
            target.kind(),
        ));
        *self.catalog_cache.borrow_mut() = Some(CachedFontCatalog {
            target,
            query: query.to_owned(),
            installed_rev,
            catalog: catalog.clone(),
        });
        catalog
    }

    pub(super) fn is_open(&self) -> bool {
        self.open_target.is_some()
    }

    pub(super) fn close(&mut self) {
        self.open_target = None;
        self.highlighted_index = 0;
    }

    pub(super) fn trigger_focus(&self, target: TerminalFontPickerTarget) -> &FocusHandle {
        match target {
            TerminalFontPickerTarget::Primary => &self.primary_trigger_focus,
            TerminalFontPickerTarget::Cjk => &self.cjk_trigger_focus,
        }
    }

    pub(super) fn any_focused(&self, window: &Window, cx: &App) -> bool {
        self.search_field.read(cx).focus_handle().is_focused(window)
            || self.primary_trigger_focus.is_focused(window)
            || self.cjk_trigger_focus.is_focused(window)
    }
}

/// One first-level category of the Settings sidebar (R9, R13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Category {
    /// Theme presets, light/dark mode, language, density, text size, motion, and OS icons.
    Appearance,
    /// Palette, fonts, typography, cursor, scrollback, highlights, history, completion, and session logs.
    Terminal,
    /// The action catalogue and active keyboard shortcuts.
    Keys,
    /// Background reminders and desktop notifications.
    Notices,
    /// SSH security profile, reconnect, keepalive defaults, and global triggers.
    Connection,
    /// System Monitor module toggles (all 5 tabs), polling interval, and telemetry pill.
    Monitor,
    /// Built-in AI Assistant providers, tool permissions, rules, terminal linkage, and Runbook toggles.
    Workspace,
    /// Local loopback MCP Server exposing Shellune to external IDEs/agents.
    McpServer,
    /// External stdio / Streamable HTTP MCP Client servers consumed by built-in AI.
    ExternalMcp,
    /// Vault keys and passwords, SSH host trust, and lock policy.
    Security,
    /// Hosts file path, SSH config import, and backup export/import.
    Data,
    /// WebDAV sync configuration and status.
    Sync,
    /// Version identity and updates.
    About,
}

/// One settings item reachable by cross-category search and deep links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    Theme,
    Language,
    UiDensity,
    TextSize,
    Motion,
    OsIcons,
    Scheme,
    TerminalPadding,
    FontFamily,
    FontSize,
    LineHeight,
    FontLigatures,
    Cursor,
    Scrollback,
    Clipboard,
    DefaultShell,
    Highlight,
    /// Shell integration for new local shells (R1).
    ShellIntegration,
    /// The editor command for clicked file paths (R6).
    ExternalEditor,
    /// Cross-session command history recording and browser (R9).
    CommandHistory,
    /// Inline ghost history suggestions and length bounds (R9).
    InlineHistorySuggestions,
    /// Async local/SFTP path completion popups and ghost suffixes (R9).
    PathCompletion,
    /// Session log recording format and local storage folder (R9).
    SessionLogs,
    /// The global triggers (R3).
    Triggers,
    Policy,
    /// System Monitor master switch, all 5 module toggles, interval, and telemetry pill (R9).
    Monitor,
    KeysAndPassword,
    HostTrust,
    Lock,
    BellNotice,
    FinishedNotice,
    DesktopNotify,
    Shortcuts,
    HostsFile,
    Import,
    ExportBackup,
    ImportBackup,
    Sync,
    Modules,
    AiProviders,
    AiRules,
    /// How the assistant works with terminals: the failure hint and redaction (R2, R5).
    TerminalLinkage,
    /// What the built-in assistant and MCP clients may do without asking (R4).
    ToolPermissions,
    McpServer,
    /// External MCP Client servers consumed by built-in AI (R9).
    ExternalMcp,
    Version,
    Update,
}

/// The items of every category, in display order.
const APPEARANCE: [Item; 6] = [
    Item::Theme,
    Item::Language,
    Item::UiDensity,
    Item::TextSize,
    Item::Motion,
    Item::OsIcons,
];
const TERMINAL: [Item; 17] = [
    Item::Scheme,
    Item::TerminalPadding,
    Item::FontSize,
    Item::FontFamily,
    Item::LineHeight,
    Item::FontLigatures,
    Item::Cursor,
    Item::Scrollback,
    Item::Clipboard,
    Item::Highlight,
    Item::DefaultShell,
    Item::ShellIntegration,
    Item::ExternalEditor,
    Item::CommandHistory,
    Item::InlineHistorySuggestions,
    Item::PathCompletion,
    Item::SessionLogs,
];
const CONNECTION: [Item; 2] = [Item::Policy, Item::Triggers];
const MONITOR: [Item; 1] = [Item::Monitor];
const AI_PAGES: [Item; 4] = [
    Item::AiProviders,
    Item::ToolPermissions,
    Item::AiRules,
    Item::TerminalLinkage,
];
const WORKSPACE: [Item; 5] = [
    Item::Modules,
    Item::AiProviders,
    Item::ToolPermissions,
    Item::AiRules,
    Item::TerminalLinkage,
];
const MCP_SERVER: [Item; 1] = [Item::McpServer];
const EXTERNAL_MCP: [Item; 1] = [Item::ExternalMcp];

impl Item {
    /// The icon drawn in the tab of an AI Assistant sub-page.
    fn ai_icon(self) -> Icon {
        match self {
            Self::AiProviders => Icon::Plug,
            Self::ToolPermissions => Icon::Lock,
            Self::AiRules => Icon::Pencil,
            Self::TerminalLinkage => Icon::Terminal,
            _ => Icon::Layers,
        }
    }
}
const KEYS: [Item; 1] = [Item::Shortcuts];
const NOTICES: [Item; 3] = [Item::BellNotice, Item::FinishedNotice, Item::DesktopNotify];
const SECURITY: [Item; 3] = [Item::KeysAndPassword, Item::HostTrust, Item::Lock];
const DATA: [Item; 4] = [
    Item::HostsFile,
    Item::Import,
    Item::ExportBackup,
    Item::ImportBackup,
];
const SYNC: [Item; 1] = [Item::Sync];
const ABOUT: [Item; 2] = [Item::Version, Item::Update];

impl Category {
    /// Every category, in sidebar order matching [`NavGroup::ALL`].
    pub(super) const ALL: [Self; 13] = [
        Self::Appearance,
        Self::Terminal,
        Self::Keys,
        Self::Notices,
        Self::Connection,
        Self::Monitor,
        Self::Workspace,
        Self::McpServer,
        Self::ExternalMcp,
        Self::Security,
        Self::Data,
        Self::Sync,
        Self::About,
    ];

    /// Stable identifier, used by selectors and capture scenarios.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Terminal => "terminal",
            Self::Keys => "keys",
            Self::Notices => "notices",
            Self::Connection => "connection",
            Self::Monitor => "monitor",
            Self::Workspace => "workspace",
            Self::McpServer => "mcp-server",
            Self::ExternalMcp => "external-mcp",
            Self::Security => "security",
            Self::Data => "data",
            Self::Sync => "sync",
            Self::About => "about",
        }
    }

    /// The icon drawn beside the category name and in the category page header.
    pub(super) fn icon(self) -> Icon {
        match self {
            Self::Appearance => Icon::Sun,
            Self::Terminal => Icon::Terminal,
            Self::Keys => Icon::Key,
            Self::Notices => Icon::Clock,
            Self::Connection => Icon::Plug,
            Self::Monitor => Icon::Monitor,
            Self::Workspace => Icon::Sparkle,
            Self::McpServer => Icon::Server,
            Self::ExternalMcp => Icon::Globe,
            Self::Security => Icon::Lock,
            Self::Data => Icon::Folder,
            Self::Sync => Icon::Refresh,
            Self::About => Icon::Download,
        }
    }

    /// Index of this category among the remembered item positions.
    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or_default()
    }

    /// The category's items in display order.
    pub(super) fn items(self) -> &'static [Item] {
        match self {
            Self::Appearance => &APPEARANCE,
            Self::Terminal => &TERMINAL,
            Self::Keys => &KEYS,
            Self::Notices => &NOTICES,
            Self::Connection => &CONNECTION,
            Self::Monitor => &MONITOR,
            Self::Workspace => &WORKSPACE,
            Self::McpServer => &MCP_SERVER,
            Self::ExternalMcp => &EXTERNAL_MCP,
            Self::Security => &SECURITY,
            Self::Data => &DATA,
            Self::Sync => &SYNC,
            Self::About => &ABOUT,
        }
    }

    /// The category's name in one language.
    pub(super) fn label(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::Appearance => ux.settings_appearance,
            Self::Terminal => ux.settings_terminal,
            Self::Keys => ux.settings_keys,
            Self::Notices => ux.settings_notices,
            Self::Connection => ux.settings_connection,
            Self::Monitor => ux.settings_monitor,
            Self::Workspace => ux.settings_ai_assistant,
            Self::McpServer => ux.settings_mcp_server,
            Self::ExternalMcp => ux.settings_ext_mcp,
            Self::Security => copy::security_for(locale).settings_category,
            Self::Data => ux.settings_data,
            Self::Sync => copy::sync_for(locale).settings_title,
            Self::About => copy::update_for(locale).settings_title,
        }
    }

    /// Concise 1-line subtitle displayed under the category page header (R13).
    pub(super) fn subtitle(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::Appearance => ux.settings_sub_appearance,
            Self::Terminal => ux.settings_sub_terminal,
            Self::Keys => ux.settings_sub_keys,
            Self::Notices => ux.settings_sub_notices,
            Self::Connection => ux.settings_sub_connection,
            Self::Monitor => ux.settings_sub_monitor,
            Self::Workspace => ux.settings_sub_workspace,
            Self::McpServer => ux.settings_sub_mcp_server,
            Self::ExternalMcp => ux.settings_sub_ext_mcp,
            Self::Security => ux.settings_sub_security,
            Self::Data => ux.settings_sub_data,
            Self::Sync => ux.settings_sub_sync,
            Self::About => ux.settings_sub_about,
        }
    }
}

impl Item {
    /// The category this item belongs to.
    pub(super) fn category(self) -> Category {
        match self {
            Self::Theme
            | Self::Language
            | Self::UiDensity
            | Self::TextSize
            | Self::Motion
            | Self::OsIcons => Category::Appearance,
            Self::Scheme
            | Self::TerminalPadding
            | Self::FontFamily
            | Self::FontSize
            | Self::LineHeight
            | Self::FontLigatures
            | Self::Cursor
            | Self::Scrollback
            | Self::Clipboard
            | Self::DefaultShell
            | Self::Highlight
            | Self::ShellIntegration
            | Self::ExternalEditor
            | Self::CommandHistory
            | Self::InlineHistorySuggestions
            | Self::PathCompletion
            | Self::SessionLogs => Category::Terminal,
            Self::Policy | Self::Triggers => Category::Connection,
            Self::Monitor => Category::Monitor,
            Self::Modules
            | Self::AiProviders
            | Self::AiRules
            | Self::ToolPermissions
            | Self::TerminalLinkage => Category::Workspace,
            Self::McpServer => Category::McpServer,
            Self::ExternalMcp => Category::ExternalMcp,
            Self::Shortcuts => Category::Keys,
            Self::BellNotice | Self::FinishedNotice | Self::DesktopNotify => Category::Notices,
            Self::KeysAndPassword | Self::HostTrust | Self::Lock => Category::Security,
            Self::HostsFile | Self::Import | Self::ExportBackup | Self::ImportBackup => {
                Category::Data
            }
            Self::Sync => Category::Sync,
            Self::Version | Self::Update => Category::About,
        }
    }

    /// Whether the item renders its own structured block instead of a single row in a shared card.
    pub(super) fn own_page(self) -> bool {
        matches!(
            self,
            Self::Shortcuts
                | Self::Policy
                | Self::Monitor
                | Self::Sync
                | Self::Modules
                | Self::AiProviders
                | Self::AiRules
                | Self::ToolPermissions
                | Self::TerminalLinkage
                | Self::McpServer
                | Self::ExternalMcp
                | Self::Update
                | Self::KeysAndPassword
                | Self::HostTrust
                | Self::Lock
                | Self::Triggers
        )
    }

    /// Stable identifier, used by page/card/search selectors.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Language => "language",
            Self::UiDensity => "ui-density",
            Self::TextSize => "text-size",
            Self::Motion => "motion",
            Self::OsIcons => "os-icons",
            Self::Scheme => "scheme",
            Self::TerminalPadding => "terminal-padding",
            Self::FontFamily => "font-family",
            Self::FontSize => "font-size",
            Self::LineHeight => "line-height",
            Self::FontLigatures => "font-ligatures",
            Self::Cursor => "cursor",
            Self::Scrollback => "scrollback",
            Self::Clipboard => "clipboard",
            Self::DefaultShell => "default-shell",
            Self::Highlight => "highlight",
            Self::ShellIntegration => "shell-integration",
            Self::ExternalEditor => "external-editor",
            Self::CommandHistory => "command-history",
            Self::InlineHistorySuggestions => "inline-history-suggestions",
            Self::PathCompletion => "path-completion",
            Self::SessionLogs => "session-logs",
            Self::Triggers => "triggers",
            Self::Policy => "policy",
            Self::Monitor => "monitor",
            Self::KeysAndPassword => "keys-and-passwords",
            Self::HostTrust => "host-trust",
            Self::Lock => "lock",
            Self::BellNotice => "bell-notice",
            Self::FinishedNotice => "finished-notice",
            Self::DesktopNotify => "desktop-notify",
            Self::Shortcuts => "keys",
            Self::HostsFile => "hosts-file",
            Self::Import => "import",
            Self::ExportBackup => "backup-export",
            Self::ImportBackup => "backup-import",
            Self::Sync => "sync",
            Self::Modules => "modules",
            Self::AiProviders => "ai-providers",
            Self::AiRules => "ai-rules",
            Self::ToolPermissions => "tool-permissions",
            Self::TerminalLinkage => "terminal-linkage",
            Self::McpServer => "mcp-server",
            Self::ExternalMcp => "external-mcp",
            Self::Version => "version",
            Self::Update => "update",
        }
    }

    /// The item's name in one language.
    pub(super) fn label(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        match self {
            Self::Theme => ux.settings_theme,
            Self::Language => ux.settings_language,
            Self::UiDensity => copy::workbench_ux::workbench_ux_for(locale).density_label,
            Self::TextSize => ux.settings_text_size,
            Self::Motion => ux.settings_motion,
            Self::OsIcons => ux.settings_os_icons,
            Self::Scheme => ux.settings_scheme,
            Self::TerminalPadding => {
                copy::workbench_ux::workbench_ux_for(locale).terminal_padding_label
            }
            Self::FontFamily => ux.settings_terminal_font,
            Self::FontSize => ux.settings_font_size,
            Self::LineHeight => ux.settings_line_height,
            Self::FontLigatures => ux.settings_terminal_ligatures,
            Self::Cursor => ux.settings_cursor,
            Self::Scrollback => ux.settings_scrollback,
            Self::Clipboard => ux.settings_clipboard,
            Self::DefaultShell => ux.settings_default_shell,
            Self::Highlight => ux.settings_highlight,
            Self::ShellIntegration => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale).settings_shell_integration
            }
            Self::ExternalEditor => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale).settings_external_editor
            }
            Self::CommandHistory => ops.settings_command_history_title,
            Self::InlineHistorySuggestions => ops.settings_inline_history_suggestions_title,
            Self::PathCompletion => ops.settings_path_completion_title,
            Self::SessionLogs => ux.settings_session_logs,
            Self::Triggers => copy::automation_for(locale).triggers_title,
            Self::Policy => ux.settings_connection_policy,
            Self::Monitor => ux.settings_monitor,
            Self::KeysAndPassword => copy::security_for(locale).settings_item,
            Self::HostTrust => copy::security_for(locale).trust_settings_item,
            Self::Lock => copy::security_for(locale).lock_settings_item,
            Self::BellNotice => ux.settings_bell_notice,
            Self::FinishedNotice => ux.settings_finished_notice,
            Self::DesktopNotify => ux.settings_desktop_notify,
            Self::Shortcuts => ux.settings_keys,
            Self::HostsFile => ux.settings_hosts_file,
            Self::Import => locale.strings().import_open,
            Self::ExportBackup => copy::backup_for(locale).settings_export,
            Self::ImportBackup => copy::backup_for(locale).settings_import,
            Self::Sync => copy::sync_for(locale).settings_title,
            Self::Modules => copy::ai_for(locale).settings_modules,
            Self::AiProviders => {
                if locale == Locale::Chinese {
                    "模型与连接"
                } else {
                    "Models & connections"
                }
            }
            Self::AiRules => {
                if locale == Locale::Chinese {
                    "规则与快捷指令"
                } else {
                    "Rules & shortcuts"
                }
            }
            Self::ToolPermissions => copy::tool_policy_ux::tool_policy_for(locale).settings_item,
            Self::TerminalLinkage => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale).settings_linkage_item
            }
            Self::McpServer => ux.settings_mcp_server,
            Self::ExternalMcp => ux.settings_ext_mcp,
            Self::Version => ux.settings_version,
            Self::Update => copy::update_for(locale).page_title,
        }
    }

    /// The descriptive sentence under the item's name, when it has one.
    pub(super) fn hint(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        match self {
            Self::Theme => ux.settings_theme_hint,
            Self::Language => ux.settings_language_hint,
            Self::UiDensity => copy::workbench_ux::workbench_ux_for(locale).density_hint,
            Self::TextSize => ux.settings_text_size_hint,
            Self::Motion => ux.settings_motion_hint,
            Self::OsIcons => ux.settings_os_icons_hint,
            Self::Scheme => ux.settings_scheme_hint,
            Self::TerminalPadding => {
                copy::workbench_ux::workbench_ux_for(locale).terminal_padding_hint
            }
            Self::FontFamily => ux.settings_terminal_font_hint,
            Self::FontSize => ux.settings_font_size_hint,
            Self::LineHeight => ux.settings_line_height_hint,
            Self::FontLigatures => ux.settings_terminal_ligatures_hint,
            Self::Cursor => ux.settings_cursor_hint,
            Self::Scrollback => ux.settings_scrollback_hint,
            Self::Clipboard => ux.settings_clipboard_hint,
            Self::DefaultShell => ux.settings_default_shell_hint,
            Self::Highlight => ux.settings_highlight_hint,
            Self::ShellIntegration => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale)
                    .settings_shell_integration_hint
            }
            Self::ExternalEditor => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale)
                    .settings_external_editor_hint
            }
            Self::CommandHistory => ops.settings_command_history_desc,
            Self::InlineHistorySuggestions => ops.settings_inline_history_suggestions_desc,
            Self::PathCompletion => ops.settings_path_completion_desc,
            Self::SessionLogs => ux.settings_session_logs_hint,
            Self::Triggers => copy::automation_for(locale).triggers_hint_global,
            Self::Policy => ux.settings_connection_hint,
            Self::Monitor => copy::monitor_ux::monitor_ux_for(locale).settings_module_hint,
            Self::KeysAndPassword => copy::security_for(locale).settings_hint,
            Self::HostTrust => copy::security_for(locale).trust_settings_hint,
            Self::Lock => copy::security_for(locale).lock_settings_hint,
            Self::BellNotice => ux.settings_bell_notice_hint,
            Self::FinishedNotice => ux.settings_finished_notice_hint,
            Self::DesktopNotify => ux.settings_desktop_notify_hint,
            Self::Shortcuts => ux.settings_keys_hint,
            Self::HostsFile => "",
            Self::Import => ux.settings_import_hint,
            Self::ExportBackup => copy::backup_for(locale).settings_export_hint,
            Self::ImportBackup => copy::backup_for(locale).settings_import_hint,
            Self::Sync => copy::sync_for(locale).settings_hint,
            Self::Modules => copy::ai_for(locale).settings_modules_hint,
            Self::AiProviders => copy::ai_for(locale).settings_providers_hint,
            Self::AiRules => {
                if locale == Locale::Chinese {
                    "为全部对话或指定主机设置规则，管理可复用的斜杠指令。"
                } else {
                    "Set global or per-host instructions and manage reusable slash commands."
                }
            }
            Self::ToolPermissions => copy::tool_policy_ux::tool_policy_for(locale).settings_hint,
            Self::TerminalLinkage => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale).settings_linkage_hint
            }
            Self::McpServer => copy::mcp_for(locale).settings_item_hint,
            Self::ExternalMcp => copy::workbench_ux::workbench_ux_for(locale).ext_mcp_subtitle,
            Self::Version => "",
            Self::Update => copy::update_for(locale).page_hint,
        }
    }
}

/// Navigation state of the Settings workspace: active category, remembered item per category,
/// search highlight target, shortcut scope filter, and narrow category-bar scroll state.
pub(super) struct SettingsNav {
    search: Option<SettingsSearch>,
    control_focus: Option<(&'static str, gpui::FocusHandle)>,
    consume_search_enter_release: bool,
    category: Category,
    item: [usize; Category::ALL.len()],
    /// Specific item highlighted after a search result or deep-link jump (R13).
    highlighted_item: Option<Item>,
    scope: Option<keymap::Context>,
    /// Whether the category sidebar currently owns keyboard navigation.
    nav_focus: bool,
    /// Horizontal scroll handle for the narrow single-row category pill bar.
    category_scroll: gpui::ScrollHandle,
    /// Tracks the last `(category, viewport_width)` revealed in the narrow category bar.
    category_revealed: std::rc::Rc<std::cell::Cell<Option<(Category, gpui::Pixels)>>>,
}

impl SettingsNav {
    /// Fresh Settings navigation state starting at Appearance.
    pub(super) fn new() -> Self {
        Self {
            search: None,
            control_focus: None,
            consume_search_enter_release: false,
            category: Category::Appearance,
            item: [0; Category::ALL.len()],
            highlighted_item: None,
            scope: None,
            nav_focus: false,
            category_scroll: gpui::ScrollHandle::new(),
            category_revealed: std::rc::Rc::new(std::cell::Cell::new(None)),
        }
    }

    /// Selects a specific item and its owning category.
    pub(super) fn select_item(&mut self, item: Item) {
        let category = item.category();
        let index = category
            .items()
            .iter()
            .position(|candidate| *candidate == item)
            .unwrap_or(0);
        self.category = category;
        self.set_item(category, index);
        self.highlighted_item = Some(item);
    }

    /// The item index remembered for `category`.
    fn item_of(&self, category: Category) -> usize {
        self.item[category.index()].min(category.items().len().saturating_sub(1))
    }

    /// Remembers an item index inside `category`.
    fn set_item(&mut self, category: Category, index: usize) {
        self.item[category.index()] = index.min(category.items().len().saturating_sub(1));
    }

    /// The currently active item inside the active category.
    pub(super) fn current(&self) -> Item {
        self.category.items()[self.item_of(self.category)]
    }

    /// Whether `item` is currently rendered live in the focused single-category Settings page.
    pub(super) fn shows_item(&self, item: Item) -> bool {
        self.category == item.category() && (!AI_PAGES.contains(&item) || self.ai_page() == item)
    }

    fn ai_page(&self) -> Item {
        let selected = self.current();
        if AI_PAGES.contains(&selected) {
            selected
        } else {
            Item::AiProviders
        }
    }

    /// Leaves category-column keyboard mode when focus enters an inner page control.
    pub(super) fn clear_nav_focus(&mut self) {
        self.nav_focus = false;
    }
}

/// Cached result of resolving the terminal font configuration against `installed_fonts`,
/// preventing repeated full scans of the system font list on every scroll frame.
#[derive(Clone)]
pub(super) struct CachedPreviewFont {
    primary_pref: Option<String>,
    cjk_pref: Option<String>,
    ligatures: bool,
    installed_rev: u64,
    resolved: terminal::ResolvedTerminalFont,
    gpui_font: gpui::Font,
}

/// Layout signature that invalidates measured Terminal sub-block heights.
#[derive(Clone, PartialEq, Eq)]
struct TerminalVirtualKey {
    viewport_width: gpui::Pixels,
    zoom: theme::Zoom,
    effective_density: EffectiveDensity,
    terminal_padding: terminal::TerminalPadding,
    locale: Locale,
    preview_in_scroll: bool,
    primary_missing: bool,
    cjk_missing: bool,
    preview_font_px_tenths: u16,
    line_height_hundredths: u16,
    custom_shells_len: usize,
    shell_profile_open: bool,
    font_picker_open: bool,
    inline_history_suggestions_enabled: bool,
}

/// Measured content-space bounds `(top_y, height)` for the six vertical blocks of
/// `Category::Terminal`: `[Preview (when unpinned), Appearance, Typography, Cursor/Buffer, Behavior, History & Logs]`.
pub(super) struct TerminalVirtualState {
    key: Option<TerminalVirtualKey>,
    blocks: [Option<(gpui::Pixels, gpui::Pixels)>; 6],
    #[cfg(test)]
    last_hydrated_blocks: usize,
}

impl TerminalVirtualState {
    pub(super) fn new() -> Self {
        Self {
            key: None,
            blocks: [None; 6],
            #[cfg(test)]
            last_hydrated_blocks: 0,
        }
    }

    fn sync_key(&mut self, key: TerminalVirtualKey) {
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.blocks = [None; 6];
        }
    }
}

/// Layout signature that invalidates measured Keyboard Shortcuts row heights.
#[derive(Clone, PartialEq, Eq)]
struct KeysVirtualKey {
    viewport_width: gpui::Pixels,
    zoom: theme::Zoom,
    effective_density: EffectiveDensity,
    locale: Locale,
    scope: Option<keymap::Context>,
    query: String,
    row_count: usize,
    custom_count: usize,
    warning_mask: u128,
}

/// Measured row heights and container anchor for virtualizing Keyboard Shortcuts rows
/// inside `settings.scroll`.
pub(super) struct KeysVirtualState {
    key: Option<KeysVirtualKey>,
    /// Content-space Y of the shortcut rows container inside `settings.scroll`.
    origin_y: Option<gpui::Pixels>,
    /// Exact measured height of each hydrated row, or `None` when not yet measured.
    heights: Vec<Option<gpui::Pixels>>,
    /// Estimated or learned height of one standard (non-warning) row.
    default_height: gpui::Pixels,
    /// Whether `default_height` has been refined from an actual measured standard row.
    default_measured: bool,
    #[cfg(test)]
    last_hydrated_rows: usize,
}

impl KeysVirtualState {
    pub(super) fn new() -> Self {
        Self {
            key: None,
            origin_y: None,
            heights: Vec::new(),
            default_height: px(KEYS_ROW_DEFAULT_HEIGHT),
            default_measured: false,
            #[cfg(test)]
            last_hydrated_rows: 0,
        }
    }

    fn sync_key(&mut self, key: KeysVirtualKey, fallback_height: gpui::Pixels) {
        let layout_metrics_changed = self.key.as_ref().is_none_or(|prev| {
            prev.viewport_width != key.viewport_width
                || prev.zoom != key.zoom
                || prev.locale != key.locale
        });
        if self.key.as_ref() != Some(&key) {
            let row_count = key.row_count;
            self.key = Some(key);
            self.heights = vec![None; row_count];
            if layout_metrics_changed {
                self.origin_y = None;
                self.default_height = fallback_height;
                self.default_measured = false;
            }
        }
    }

    fn row_height(&self, index: usize) -> gpui::Pixels {
        self.heights
            .get(index)
            .copied()
            .flatten()
            .unwrap_or(self.default_height)
    }
}

/// Maps a Terminal settings item to its sub-block index (`1..=5`; `0` is the preview).
fn terminal_block_for_item(item: Item) -> Option<usize> {
    match item {
        Item::Scheme | Item::TerminalPadding => Some(1),
        Item::FontSize | Item::FontFamily | Item::LineHeight | Item::FontLigatures => Some(2),
        Item::Cursor | Item::Scrollback => Some(3),
        Item::Clipboard
        | Item::Highlight
        | Item::DefaultShell
        | Item::ShellIntegration
        | Item::ExternalEditor => Some(4),
        Item::CommandHistory
        | Item::InlineHistorySuggestions
        | Item::PathCompletion
        | Item::SessionLogs => Some(5),
        _ => None,
    }
}

/// Maps a settings target focus id to the Terminal sub-block that owns it.
fn terminal_block_for_control_focus(id: &str) -> Option<usize> {
    if id.starts_with("settings.scheme") || id.starts_with("settings.terminal.padding") {
        Some(1)
    } else if id.starts_with("settings.font")
        || id.starts_with("settings.line_height")
        || id.starts_with("settings.terminal.font")
        || id.starts_with("settings.terminal.cjk_font")
        || id.starts_with("settings.terminal.ligatures")
    {
        Some(2)
    } else if id.starts_with("settings.cursor") || id.starts_with("settings.scrollback") {
        Some(3)
    } else if id.starts_with("settings.clipboard")
        || id.starts_with("settings.highlight")
        || id.starts_with("settings.shell")
        || id.starts_with("settings.external_editor")
    {
        Some(4)
    } else if id.starts_with("settings.command_history")
        || id.starts_with("settings.inline_history_suggestions")
        || id.starts_with("settings.path_completion")
        || id.starts_with("settings.history_bounds")
        || id.starts_with("settings.session_logs")
    {
        Some(5)
    } else {
        None
    }
}

impl ShelluneView {
    /// Whether Settings shows the single-row top category bar because the unified left
    /// workbench sidebar is collapsed (`Rail`/`Hidden`) or the viewport is narrow (R2, R13).
    fn settings_folded(&self) -> bool {
        self.workbench_left_effective_mode() != crate::app::workbench::WorkbenchLeftMode::Expanded
            || self.viewport_width < self.metrics().scale(TWO_COLUMN_WIDTH)
    }

    /// Whether the Terminal live preview stays pinned above the scrolling controls (R12).
    fn settings_terminal_preview_pinned(&self) -> bool {
        self.viewport_height >= self.metrics().scale(TERMINAL_STICKY_PREVIEW_MIN_HEIGHT)
    }

    /// The redesigned Settings workspace: grouped single-level category rail on the left,
    /// focused single-category canvas on the right, and a single-row bar on narrow screens (R13).
    pub(super) fn settings_page(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let folded = self.settings_folded();
        if self.settings_pending_reveal.get() {
            self.apply_settings_reveal();
        }
        let active = self.settings_nav.category;
        let pin_terminal_preview =
            active == Category::Terminal && self.settings_terminal_preview_pinned();

        let sections = div()
            .id("settings.scroll")
            .debug_selector(|| "settings.scroll".to_owned())
            .track_scroll(&self.settings_scroll)
            .capture_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                if this.settings_nav.nav_focus {
                    this.settings_nav.nav_focus = false;
                    cx.notify();
                }
            }))
            .on_scroll_wheel(cx.listener(|this, _event, _window, cx| {
                if this.settings_pending_reveal.replace(false) {
                    this.settings_pending_reveal_item.set(None);
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .pt(metrics.space(spacing::BASE))
            .pb(metrics.space(spacing::LOOSE + spacing::BASE))
            .pr(metrics.space(spacing::TIGHT))
            .child(self.settings_section(active, !pin_terminal_preview, cx));

        let scroll_area = div()
            .flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .child(sections)
            .child(crate::app::scrollbar::bar(
                "settings.scrollbar",
                self.settings_scroll.clone(),
            ));

        let (page_max_w, sections_max_w) =
            settings_container_widths(f32::from(self.viewport_width), metrics);

        let right_pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_w(sections_max_w)
            .pt(metrics.scale(if folded {
                spacing::SNUG
            } else {
                spacing::LOOSE
            }))
            .child(self.settings_page_header(active))
            .when(pin_terminal_preview, |column| {
                column.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .pt(metrics.space(spacing::BASE))
                        .pb(metrics.space(spacing::TIGHT))
                        .pr(metrics.space(spacing::TIGHT))
                        .child(self.settings_terminal_preview()),
                )
            })
            .child(scroll_area);

        let body = if folded {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(self.settings_narrow_bar(cx))
                .child(right_pane)
        } else {
            // Settings categories live in the single unified left workbench sidebar (R2),
            // eliminating double-sidebar stacking while preserving the full settings canvas.
            div()
                .flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(right_pane)
        };

        let page = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_w(page_max_w)
            .mx_auto()
            .px(metrics.scale(if folded {
                spacing::BASE
            } else {
                spacing::LOOSE
            }))
            .debug_selector(|| "settings".to_owned())
            .child(body)
            .children(self.settings_search_results(cx));

        div()
            .id("content.scroll")
            .debug_selector(|| "content".to_owned())
            .track_focus(self.destination_focus(Destination::Settings))
            .capture_key_down(cx.listener(Self::settings_search_key))
            .capture_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, window, cx| {
                if event.keystroke.key == "enter"
                    && std::mem::take(&mut this.settings_nav.consume_search_enter_release)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.settings_page_key(event, window, cx);
            }))
            .capture_any_mouse_down(cx.listener(|this, _event, _window, _cx| {
                this.settings_pending_reveal.set(false);
                this.settings_pending_reveal_item.set(None);
            }))
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(palette::CANVAS))
            .child(page)
    }

    /// Whether off-screen virtualization for heavy Settings views (Terminal sub-blocks,
    /// Installed Font Picker rows, and Keyboard Shortcuts rows) is active on this frame.
    fn settings_virtualization_enabled(&self) -> bool {
        #[cfg(test)]
        {
            self.settings_virtualize_in_test
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    /// Enables or disables settings scroll virtualization inside GPUI tests.
    #[cfg(test)]
    pub fn set_settings_virtualize_for_test(&mut self, enabled: bool) {
        self.settings_virtualize_in_test = enabled;
    }

    /// Number of Keyboard Shortcuts rows hydrated on the most recent virtualized frame.
    #[cfg(test)]
    #[must_use]
    pub fn settings_keys_hydrated_rows_for_test(&self) -> usize {
        self.settings_keys_virtual.borrow().last_hydrated_rows
    }

    /// Number of Terminal sub-blocks hydrated on the most recent frame.
    #[cfg(test)]
    #[must_use]
    pub fn settings_terminal_hydrated_blocks_for_test(&self) -> usize {
        self.settings_terminal_virtual.borrow().last_hydrated_blocks
    }

    /// Number of Font Picker rows hydrated on the most recent virtualized frame.
    #[cfg(test)]
    #[must_use]
    pub fn settings_font_picker_hydrated_rows_for_test(&self) -> usize {
        self.terminal_font_picker
            .virtual_state
            .borrow()
            .last_hydrated_rows
    }

    /// The category currently shown in the Settings canvas.
    #[cfg(test)]
    pub(super) fn settings_category_in_view(&self) -> Category {
        self.settings_nav.category
    }

    /// The id of the active category, for tests.
    #[cfg(test)]
    pub fn settings_category_in_view_id(&self) -> &'static str {
        self.settings_category_in_view().id()
    }

    /// Scrolls the active category back to the top.
    pub(super) fn settings_reveal(&self, _category: Category) {
        self.settings_pending_reveal.set(false);
        self.settings_pending_reveal_item.set(None);
        self.settings_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
    }

    /// Scrolls the active category so a specific item is brought clearly into view.
    pub(super) fn settings_reveal_item(&self, category: Category, item: Item) {
        if category.items().first().copied() == Some(item) {
            self.settings_pending_reveal.set(false);
            self.settings_pending_reveal_item.set(None);
            self.settings_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
        } else {
            self.settings_pending_reveal.set(true);
            self.settings_pending_reveal_item.set(Some(item));
            self.apply_settings_reveal();
        }
    }

    /// Applies the pending item scroll reveal inside the focused single-category scroll area.
    fn apply_settings_reveal(&self) {
        if let Some(item) = self.settings_pending_reveal_item.get() {
            let content_y = self.settings_item_offsets.borrow().get(&item).copied();
            if let Some(y) = content_y {
                let pad = if AI_PAGES.contains(&item) {
                    self.metrics().compact_control_height() * 2.0
                        + self.metrics().scale(spacing::LOOSE)
                } else {
                    self.metrics().scale(spacing::BASE)
                };
                let target = (y - pad).max(px(0.0));
                self.settings_scroll
                    .set_offset(gpui::point(px(0.0), -target));
                return;
            }
        }
        self.settings_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
    }

    /// Zero-height anchor recording an item's content-space Y inside `settings.scroll`.
    /// When a cross-category jump is waiting on this item's first layout measurement,
    /// schedules a deferred notify so the scroll snaps immediately into view on the next frame.
    fn settings_item_anchor(&self, item: Item, cx: &Context<Self>) -> gpui::AnyElement {
        let scroll = self.settings_scroll.clone();
        let offsets = self.settings_item_offsets.clone();
        let is_pending_target = self.settings_pending_reveal.get()
            && self.settings_pending_reveal_item.get() == Some(item);
        let pad = self.metrics().scale(spacing::BASE);
        let view = cx.entity().downgrade();
        gpui::canvas(
            move |bounds, _window, cx| {
                let scroll_bounds = scroll.bounds();
                if scroll_bounds.size.height > px(0.0) {
                    const ITEM_OFFSET_EPSILON: f32 = 0.5;
                    let content_y = bounds.origin.y - scroll_bounds.origin.y - scroll.offset().y;
                    let unchanged = offsets
                        .borrow()
                        .get(&item)
                        .is_some_and(|prev| (*prev - content_y).abs() < px(ITEM_OFFSET_EPSILON));
                    if !unchanged {
                        offsets.borrow_mut().insert(item, content_y);
                        if is_pending_target {
                            let target = (content_y - pad).max(px(0.0));
                            scroll.set_offset(gpui::point(px(0.0), -target));
                            if let Some(view) = view.upgrade() {
                                cx.defer(move |cx| {
                                    view.update(cx, |_, cx| cx.notify());
                                });
                            }
                        }
                    }
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .h(px(0.0))
        .w(px(0.0))
        .into_any_element()
    }

    /// Unified category page header: icon tile, title, and concise 1-line subtitle (R13).
    fn settings_page_header(&self, category: Category) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_w_0()
            .pb(metrics.space(spacing::SNUG))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "settings.crumb".to_owned())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(metrics.large_control_height())
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .child(icons::icon(
                        category.icon(),
                        metrics.icon_size(),
                        theme::swatch(palette::ACCENT_ON_TINT),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(metrics.heading_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(|| "header.title".to_owned())
                            .child(category.label(locale)),
                    )
                    .child(self.settings_hint_line(
                        "settings.subtitle".to_owned(),
                        category.subtitle(locale),
                    )),
            )
    }

    /// The tab bar of the AI & Workspace page: one pill per sub-page on a quiet track,
    /// the selected one raised with its icon in the accent (ADR-9).
    fn settings_ai_tabs(&self, category: Category, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let active = self.settings_nav.ai_page();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let mut track = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .p(metrics.space(spacing::HALF))
            .rounded(metrics.radius_large())
            .bg(theme::swatch(palette::SEGMENT_TRACK))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .debug_selector(|| "settings.ai.navigation".to_owned());
        for page in AI_PAGES {
            if self.settings_item_hidden(page) {
                continue;
            }
            let idx = category
                .items()
                .iter()
                .position(|candidate| *candidate == page)
                .expect("workspace page");
            let selected = active == page;
            let key = format!("settings.ai.nav.{}", page.id());
            let icon_color = if selected {
                palette::ACCENT
            } else {
                palette::TEXT_MUTED
            };
            track = track.child(
                div()
                    .id(SharedString::from(key.clone()))
                    .debug_selector(move || key.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .h(metrics.control_height())
                    .px(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_medium())
                    .cursor_pointer()
                    .text_size(metrics.label_size())
                    .when(selected, |tab| {
                        tab.bg(theme::swatch(palette::CARD))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |tab| {
                        tab.text_color(theme::swatch(palette::TEXT_MUTED))
                            .border_1()
                            .border_color(theme::clear())
                            .hover(move |style| {
                                style
                                    .bg(hover)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            })
                    })
                    .child(icons::icon(
                        page.ai_icon(),
                        metrics.small_icon_size(),
                        theme::swatch(icon_color),
                    ))
                    .child(page.label(locale))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remember_ai_provider_editor_focus(window, cx);
                        this.settings_select_item(category, idx, cx);
                    })),
            );
        }
        track
    }

    /// The head of one AI & Workspace sub-page: its name, the one line that says what
    /// it is for, and the page's own actions at the right (ADR-9).
    pub(super) fn ai_page_header(&self, item: Item, actions: Option<Div>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let hint = item.hint(locale);
        const SETTINGS_INTRO_MIN_WIDTH: f32 = 220.0;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(SETTINGS_INTRO_MIN_WIDTH))
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(metrics.title_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(item.label(locale)),
                    )
                    .when(!hint.is_empty(), |column| {
                        column.child(
                            self.settings_hint_line(format!("settings.intro.{}", item.id()), hint),
                        )
                    }),
            )
            .children(actions)
    }

    /// An AI sub-page that brings no head of its own: its name and the one line that
    /// says what it is for, above the page's own body.
    fn ai_page_with_head(&self, item: Item, body: Div) -> Div {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(self.metrics().scale(spacing::SNUG))
            .child(self.ai_page_header(item, None))
            .child(body)
    }

    /// Reusable section heading above a Settings group card for T10 and T11 sub-pages (R13).
    pub(super) fn settings_section_header(
        &self,
        title: impl Into<SharedString>,
        subtitle: Option<&str>,
    ) -> Div {
        components::settings_section_heading(title, subtitle, self.metrics())
    }

    /// Reusable titled hairline-divided Settings group card for T10 and T11 sub-pages (R13).
    pub(super) fn settings_group_card(
        &self,
        id: &'static str,
        title: Option<&str>,
        subtitle: Option<&str>,
        rows: Vec<Div>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .when_some(title, |col, heading| {
                col.child(
                    self.settings_section_header(SharedString::from(heading.to_owned()), subtitle),
                )
            })
            .child(self.settings_card(id, rows))
    }

    /// Reusable clean flat-hairline surface card for structured Settings panels (T11) (R13).
    #[allow(dead_code)]
    pub(super) fn settings_surface_card(&self, id: &'static str) -> Div {
        components::settings_surface_card(self.metrics())
            .debug_selector(move || format!("settings.card.{id}"))
    }

    /// Wraps a simple item row with its scroll anchor, hairline divider, and search highlight.
    fn settings_item_row_slot(
        &self,
        item: Item,
        has_divider: bool,
        highlighted: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let page = format!("settings.page.{}", item.id());
        let card_id = format!("settings.card.{}", item.id());
        let highlight_wash = theme::faded(theme::swatch(palette::ACCENT_TINT), 0.55);
        div()
            .relative()
            .flex()
            .w_full()
            .min_w_0()
            .debug_selector(move || page.clone())
            .when(highlighted, |row| row.bg(highlight_wash))
            .when(has_divider, |row| {
                row.border_b_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
            })
            .child(self.settings_item_anchor(item, cx))
            .child(
                components::accent_mark(highlighted, metrics)
                    .h_auto()
                    .my(metrics.space(spacing::SNUG)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || card_id.clone())
                    .child(self.settings_item_row(item, cx)),
            )
    }

    /// Renders the focused content body for the active `category`.
    fn settings_section(
        &self,
        category: Category,
        include_terminal_preview: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let highlighted = self.settings_nav.highlighted_item;
        let mut section = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::LOOSE))
            .debug_selector({
                let selector = format!("settings.section.{}", category.id());
                move || selector.clone()
            });

        if category == Category::Terminal {
            let can_virtualize_terminal =
                self.settings_virtualization_enabled() && self.settings_nav.search.is_none();
            let (resolved, _) = self.settings_preview_font_cached();
            let preview_font_px = self.workspace.local_font_size().clamp(11.0, 20.0);
            let term_key = TerminalVirtualKey {
                viewport_width: self.viewport_width,
                zoom: self.workspace.zoom(),
                effective_density: self.workspace.effective_density(),
                terminal_padding: self.terminal_padding,
                locale,
                preview_in_scroll: include_terminal_preview,
                primary_missing: resolved.primary_missing,
                cjk_missing: resolved.cjk_missing,
                preview_font_px_tenths: (preview_font_px * 10.0).round() as u16,
                line_height_hundredths: (self.terminal_line_height * 100.0).round() as u16,
                custom_shells_len: self.workspace.custom_shells().len(),
                shell_profile_open: self.shell_profile.is_some(),
                font_picker_open: self.terminal_font_picker.is_open(),
                inline_history_suggestions_enabled: self.inline_history_suggestions_enabled(),
            };
            self.settings_terminal_virtual
                .borrow_mut()
                .sync_key(term_key);
            if include_terminal_preview {
                let preview_placeholder = can_virtualize_terminal
                    .then(|| self.settings_terminal_block_placeholder_height(0))
                    .flatten();
                #[cfg(test)]
                {
                    self.settings_terminal_virtual
                        .borrow_mut()
                        .last_hydrated_blocks = usize::from(preview_placeholder.is_none());
                }
                let preview_block = if let Some(height) = preview_placeholder {
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .h(height)
                        .debug_selector(|| "settings.terminal.preview.placeholder".to_owned())
                } else {
                    self.settings_terminal_preview()
                };
                let scroll = self.settings_scroll.clone();
                let virtual_state = self.settings_terminal_virtual.clone();
                section = section
                    .child(preview_block)
                    .child(self.settings_terminal_groups(highlighted, can_virtualize_terminal, cx))
                    .on_children_prepainted(move |children_bounds, _window, _cx| {
                        let scroll_bounds = scroll.bounds();
                        if scroll_bounds.size.height <= px(0.0) {
                            return;
                        }
                        if let Some(preview_bounds) = children_bounds.first()
                            && preview_bounds.size.height > px(0.0)
                        {
                            let top_y = preview_bounds.origin.y
                                - scroll_bounds.origin.y
                                - scroll.offset().y;
                            virtual_state.borrow_mut().blocks[0] =
                                Some((top_y, preview_bounds.size.height));
                        }
                    });
            } else {
                #[cfg(test)]
                {
                    self.settings_terminal_virtual
                        .borrow_mut()
                        .last_hydrated_blocks = 0;
                }
                section = section.child(self.settings_terminal_groups(
                    highlighted,
                    can_virtualize_terminal,
                    cx,
                ));
            }
            return section;
        }

        let simple: Vec<Item> = category
            .items()
            .iter()
            .copied()
            .filter(|item| !item.own_page())
            .collect();
        if !simple.is_empty() {
            let count = simple.len();
            let mut card = components::settings_surface_card(metrics)
                .p(px(0.0))
                .gap(px(0.0))
                .overflow_hidden()
                .debug_selector({
                    let selector = format!("settings.group.{}", category.id());
                    move || selector.clone()
                });
            for (index, item) in simple.into_iter().enumerate() {
                card = card.child(self.settings_item_row_slot(
                    item,
                    index + 1 < count,
                    highlighted == Some(item),
                    cx,
                ));
            }
            section = section.child(card);
        }

        for &item in category.items() {
            if item == Item::AiProviders {
                section = section.child(self.settings_ai_tabs(category, cx));
            }
            if !item.own_page()
                || self.settings_item_hidden(item)
                || !self.settings_nav.shows_item(item)
            {
                continue;
            }
            let is_highlighted = highlighted == Some(item);
            let selector = format!("settings.page.{}", item.id());
            let named = !AI_PAGES.contains(&item) && !Self::single_named_item(category, locale);
            let hint = item.hint(locale);
            section =
                section.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .debug_selector(move || selector.clone())
                        .child(self.settings_item_anchor(item, cx))
                        .when(named, |block| {
                            block.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(metrics.space(spacing::TIGHT))
                                    .child(components::accent_mark(is_highlighted, metrics))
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
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::swatch(if is_highlighted {
                                                        palette::ACCENT_ON_TINT
                                                    } else {
                                                        palette::TEXT_PRIMARY
                                                    }))
                                                    .child(item.label(locale)),
                                            )
                                            .when(!hint.is_empty(), |col| {
                                                col.child(self.settings_hint_line(
                                                    format!("settings.intro.{}", item.id()),
                                                    hint,
                                                ))
                                            }),
                                    ),
                            )
                        })
                        // An AI sub-page draws its own head (name, one line, its own
                        // actions), so the generic intro would say it twice.
                        .when(
                            !AI_PAGES.contains(&item) && !named && !hint.is_empty(),
                            |block| {
                                block.child(self.settings_hint_line(
                                    format!("settings.intro.{}", item.id()),
                                    hint,
                                ))
                            },
                        )
                        .child(self.settings_item_body(item, cx)),
                );
        }
        section
    }

    /// Returns the currently selected Settings category for the unified left workbench sidebar (R2).
    pub(super) fn settings_active_category(&self) -> Category {
        self.settings_nav.category
    }

    /// Quiet grouped single-level category rail hosted in the unified left workbench sidebar (R2, R13).
    pub(super) fn settings_navigation(&self, active: Category, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ringed = self.settings_nav_ringed();

        let mut groups = div()
            .id("settings.nav.scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .gap(metrics.space(spacing::BASE));

        for group in NavGroup::ALL {
            let group_selector = format!("settings.nav.group.{}", group.id());
            let mut section = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .debug_selector(move || group_selector.clone())
                .child(
                    div()
                        .px(metrics.space(spacing::SNUG))
                        .pb(metrics.space(spacing::HAIRLINE))
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(group.label(locale)),
                );

            for &category in group.categories() {
                let chosen = category == active;
                let selector = format!("settings.category.{}", category.id());
                section = section.child(
                    components::nav_item(
                        Some(category.icon()),
                        category.label(locale),
                        chosen,
                        chosen && ringed,
                        metrics,
                    )
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.remember_ai_provider_editor_focus(window, cx);
                        this.settings_select_category(category, cx);
                        window.focus(this.destination_focus(Destination::Settings));
                    })),
                );
            }
            groups = groups.child(section);
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(NAV_WIDTH))
            .min_w_0()
            .min_h_0()
            .h_full()
            .pt(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .pr(metrics.space(spacing::BASE))
            .border_r_1()
            .border_color(theme::swatch(palette::BORDER))
            .gap(metrics.space(spacing::BASE))
            .debug_selector(|| "settings.nav".to_owned())
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .child(self.settings_search_button(cx)),
            )
            .child(groups)
            .when(self.settings_nav.nav_focus, |column| {
                column.child(self.settings_nav_hint())
            })
    }

    /// Keyboard hint shown while the category sidebar holds keyboard navigation.
    fn settings_nav_hint(&self) -> Div {
        let metrics = self.metrics();
        div()
            .flex_none()
            .pt(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(|| "settings.nav.hint".to_owned())
            .child(copy::ux().settings_nav_hint)
    }

    /// Whether the active sidebar category draws the keyboard focus ring.
    fn settings_nav_ringed(&self) -> bool {
        self.settings_nav.nav_focus
    }

    /// Whether a category has one item carrying the exact same name as the category.
    fn single_named_item(category: Category, locale: Locale) -> bool {
        matches!(category.items(), [only] if only.label(locale) == category.label(locale))
    }

    /// Compact narrow-viewport top bar (`< 780px`): a single horizontally scrollable row of
    /// first-level category pills paired with a compact search button — zero double-stacked pickers (R13).
    fn settings_narrow_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let active = self.settings_nav.category;
        let active_index = active.index();
        let reveal = (active, self.viewport_width);
        let revealed = self.settings_nav.category_revealed.clone();
        let category_scroll = self.settings_nav.category_scroll.clone();
        let reveal_chosen = gpui::canvas(
            move |_bounds, window, _cx| {
                if revealed.get() != Some(reveal) {
                    revealed.set(Some(reveal));
                    category_scroll.scroll_to_item(active_index);
                    window.on_next_frame(|window, _cx| window.refresh());
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .size_0();

        let mut strip = div()
            .id("settings.picker.category")
            .track_scroll(&self.settings_nav.category_scroll)
            .flex()
            .flex_nowrap()
            .items_center()
            .w_full()
            .min_w_0()
            .pb(metrics.space(spacing::NARROW))
            .overflow_x_scroll()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "settings.picker.category".to_owned());

        for candidate in Category::ALL {
            let selected = candidate == active;
            let selector = format!("settings.category.{}", candidate.id());
            let label = candidate.label(locale);
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
            let ink = theme::swatch(if selected {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_SECONDARY
            });
            strip = strip.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(if selected {
                        theme::swatch(palette::ACCENT)
                    } else {
                        theme::clear()
                    })
                    .when(selected, |pill| {
                        pill.bg(theme::swatch(palette::ACCENT_TINT))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!selected, |pill| {
                        pill.hover(move |s| s.bg(hover_fill).text_color(hover_ink))
                    })
                    .text_size(metrics.caption_size())
                    .text_color(ink)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.remember_ai_provider_editor_focus(_window, cx);
                        this.settings_select_category(candidate, cx);
                    }))
                    .child(icons::icon(
                        candidate.icon(),
                        metrics.small_icon_size(),
                        ink,
                    ))
                    .child(label),
            );
        }

        let scroll_strip = div()
            .relative()
            .flex_1()
            .min_w_0()
            .child(strip.child(reveal_chosen))
            .child(crate::app::scrollbar::horizontal_bar(
                "settings.picker.category.hbar",
                self.settings_nav.category_scroll.clone(),
            ));

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .pt(metrics.space(spacing::SNUG))
            .pb(metrics.space(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_nowrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(scroll_strip)
                    .child(
                        div()
                            .flex_none()
                            .child(self.settings_search_button_compact(cx)),
                    ),
            )
            .when(self.settings_nav.nav_focus, |column| {
                column.child(self.settings_nav_hint())
            })
    }
}

impl ShelluneView {
    /// The controls of one item, all of them inside one card.
    fn settings_item_body(&self, item: Item, cx: &mut Context<Self>) -> Div {
        match item {
            Item::Shortcuts => self.settings_keys_page(cx),
            Item::Policy => self.settings_connection_page(cx),
            Item::Monitor => self.settings_monitor_page(cx),
            // The global triggers: a list of their own (R3).
            Item::Triggers => self.triggers_section(super::automation::Scope::Global, cx),
            Item::KeysAndPassword => self.security_page(cx),
            Item::HostTrust => self.trust_page(cx),
            Item::Lock => self.biometrics_page(cx),
            Item::Sync => self.sync_settings_page(cx),
            Item::Modules => self.settings_modules_page(cx),
            Item::AiProviders => self.settings_ai_providers_page(cx),
            Item::AiRules => self.ai_page_with_head(item, self.settings_ai_rules_page(cx)),
            Item::ToolPermissions => {
                self.ai_page_with_head(item, self.settings_tool_permissions_page(cx))
            }
            Item::TerminalLinkage => {
                self.ai_page_with_head(item, self.settings_terminal_linkage_page(cx))
            }
            Item::McpServer => self.settings_mcp_server_page(cx),
            Item::ExternalMcp => self.settings_ext_mcp_clients_page(cx),
            Item::Update => self.update_settings_page(cx),
            _ => self.settings_item_row(item, cx),
        }
    }

    /// The labelled row of a setting that is one control.
    fn settings_item_row(&self, item: Item, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        match item {
            item if item.own_page() => self.settings_item_body(item, cx),
            Item::HostsFile => self.settings_row(
                "hosts-file",
                copy::ux().settings_hosts_file,
                "",
                components::copy_on_click(
                    div()
                        .max_w(metrics.scale(PATH_MAX_WIDTH))
                        .truncate()
                        .font_family(terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.paths".to_owned()),
                    self.store.path().display().to_string(),
                )
                .id("settings.paths.focus")
                .when_some(
                    self.settings_target_focus("settings.paths"),
                    |control, focus| {
                        control
                            .track_focus(&focus)
                            .focus(super::files_focus_ring)
                            .on_key_down(cx.listener(
                                |view, event: &gpui::KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        && !event.keystroke.modifiers.modified()
                                    {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            view.store.path().display().to_string(),
                                        ));
                                        window.dispatch_action(
                                            Box::new(crate::app::actions::ShowCopied),
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                    },
                )
                .child(SharedString::from(super::home_relative(
                    &self.store.path().display().to_string(),
                ))),
            ),
            Item::Version => self.settings_version_row(),
            _ => self.settings_control_row(item, cx),
        }
    }

    /// One item whose control is a choice: the tracks, the font stepper, the two
    /// reminders and the import button, each doing what it did before the page was split
    /// (R16).
    fn settings_control_row(&self, item: Item, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let label = item.label(self.workspace.locale());
        match item {
            Item::Theme => self.settings_stacked_row(
                "theme",
                label,
                ux.settings_theme_hint,
                self.settings_theme_appearance_block(cx),
            ),
            Item::Language => self.settings_row(
                "language",
                label,
                ux.settings_language_hint,
                self.settings_language_control(cx),
            ),
            Item::UiDensity => self.settings_row(
                "ui-density",
                label,
                item.hint(self.workspace.locale()),
                self.settings_density_control(cx),
            ),
            Item::TextSize => self.settings_row(
                "text-size",
                label,
                ux.settings_text_size_hint,
                self.settings_zoom_control(cx),
            ),
            Item::Motion => self.settings_row(
                "motion",
                label,
                ux.settings_motion_hint,
                self.settings_motion_control(cx),
            ),
            Item::Scheme => self.settings_stacked_row(
                "scheme",
                label,
                ux.settings_scheme_hint,
                self.settings_scheme_control(cx),
            ),
            Item::TerminalPadding => self.settings_row(
                "terminal-padding",
                label,
                item.hint(self.workspace.locale()),
                self.settings_terminal_padding_control(cx),
            ),
            Item::FontFamily => self.settings_stacked_row(
                "font-family",
                label,
                ux.settings_terminal_font_hint,
                self.settings_terminal_font_control(cx),
            ),
            Item::FontSize => self.settings_row(
                "font-size",
                label,
                ux.settings_font_size_hint,
                self.settings_font_control(cx),
            ),
            Item::LineHeight => self.settings_row(
                "line-height",
                label,
                ux.settings_line_height_hint,
                self.settings_line_height_control(cx),
            ),
            Item::FontLigatures => self.settings_row(
                "font-ligatures",
                label,
                ux.settings_terminal_ligatures_hint,
                self.settings_terminal_ligatures_switch(cx),
            ),
            Item::Cursor => self.settings_stacked_row(
                "cursor",
                label,
                ux.settings_cursor_hint,
                self.settings_cursor_control(cx),
            ),
            Item::Scrollback => self.settings_stacked_row(
                "scrollback",
                label,
                ux.settings_scrollback_hint,
                self.settings_scrollback_control(cx),
            ),
            Item::Clipboard => self.settings_stacked_row(
                "clipboard",
                label,
                ux.settings_clipboard_hint,
                self.settings_clipboard_control(cx),
            ),
            // The default shell, and under it the shells configured on this device
            // that it can be (R6).
            Item::DefaultShell => div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .child(self.settings_row(
                    "default-shell",
                    label,
                    ux.settings_default_shell_hint,
                    self.settings_shell_control(cx),
                ))
                .child(self.shell_profiles_block(cx)),
            Item::OsIcons => self.settings_row(
                "os-icons",
                label,
                ux.settings_os_icons_hint,
                div().child(self.switch_control(
                    "settings.os_icons",
                    self.os_icons(),
                    cx,
                    |view, on, cx| view.set_os_icons(on, cx),
                )),
            ),
            Item::Highlight => {
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                let count = self.custom_highlight_rules.len();
                let manage_label = if count > 0 {
                    format!("{} ({count})", ops.highlights_menu_entry)
                } else {
                    ops.highlights_menu_entry.to_owned()
                };
                self.settings_row(
                    "highlight",
                    label,
                    ux.settings_highlight_hint,
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(self.metrics().scale(spacing::TIGHT))
                        .child(
                            components::compact_button(
                                manage_label,
                                components::Variant::Secondary,
                                self.metrics(),
                            )
                            .id("settings.highlight.manage")
                            .debug_selector(|| "settings.highlight.manage".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.open_custom_highlights_modal(
                                        shellune_core::HighlightScope::Global,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(self.switch_control(
                            "settings.highlight",
                            self.highlight_output(),
                            cx,
                            |view, on, cx| view.set_highlight_output(on, cx),
                        )),
                )
            }
            Item::ShellIntegration => self.settings_row(
                "shell-integration",
                label,
                copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale())
                    .settings_shell_integration_hint,
                div().child(self.switch_control(
                    "settings.shell_integration",
                    self.shell_integration_enabled(),
                    cx,
                    |view, on, cx| view.set_shell_integration(on, cx),
                )),
            ),
            Item::ExternalEditor => self.settings_stacked_row(
                "external-editor",
                label,
                copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale())
                    .settings_external_editor_hint,
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.external_editor.input".to_owned())
                    .child(self.external_editor_field.clone()),
            ),
            Item::CommandHistory => {
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                self.settings_row(
                    "command-history",
                    ops.settings_command_history_title,
                    ops.settings_command_history_desc,
                    div().child(self.switch_control(
                        "settings.command_history",
                        self.command_history_enabled(),
                        cx,
                        |view, on, cx| view.set_command_history_enabled(on, cx),
                    )),
                )
            }
            Item::InlineHistorySuggestions => {
                let metrics = self.metrics();
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .child(self.settings_row(
                        "inline-history-suggestions",
                        ops.settings_inline_history_suggestions_title,
                        ops.settings_inline_history_suggestions_desc,
                        div().child(self.switch_control(
                            "settings.inline_history_suggestions",
                            self.inline_history_suggestions_enabled(),
                            cx,
                            |view, on, cx| view.set_inline_history_suggestions_enabled(on, cx),
                        )),
                    ))
                    .children(self.inline_history_suggestions_enabled().then(|| {
                        self.settings_stacked_row(
                            "history-bounds",
                            ops.settings_history_bounds_title,
                            ops.settings_history_bounds_desc,
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(metrics.space(spacing::HALF))
                                .child(
                                    div()
                                        .flex()
                                        .items_end()
                                        .flex_wrap()
                                        .gap(metrics.space(spacing::TIGHT))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .w(metrics.scale(HISTORY_BOUNDS_FIELD_WIDTH))
                                                .gap(metrics.space(spacing::HAIRLINE))
                                                .child(components::form_label(
                                                    ops.settings_history_min_label,
                                                    metrics,
                                                ))
                                                .child(
                                                    div()
                                                        .debug_selector(|| {
                                                            "settings.history_bounds.min".to_owned()
                                                        })
                                                        .child(
                                                            self.history_bounds_min_field.clone(),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .w(metrics.scale(HISTORY_BOUNDS_FIELD_WIDTH))
                                                .gap(metrics.space(spacing::HAIRLINE))
                                                .child(components::form_label(
                                                    ops.settings_history_max_label,
                                                    metrics,
                                                ))
                                                .child(
                                                    div()
                                                        .debug_selector(|| {
                                                            "settings.history_bounds.max".to_owned()
                                                        })
                                                        .child(
                                                            self.history_bounds_max_field.clone(),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            components::compact_button(
                                                self.strings().forward_save,
                                                components::Variant::Secondary,
                                                metrics,
                                            )
                                            .id("settings.history_bounds.save")
                                            .debug_selector(|| {
                                                "settings.history_bounds.save".to_owned()
                                            })
                                            .h(metrics.control_height())
                                            .on_click(
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.commit_history_bounds_fields(cx);
                                                }),
                                            ),
                                        ),
                                )
                                .children(self.history_bounds_error.as_ref().map(|err| {
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(Tone::Danger.text())
                                        .debug_selector(|| {
                                            "settings.history_bounds.error".to_owned()
                                        })
                                        .child(SharedString::from(err.clone()))
                                })),
                        )
                    }))
            }
            Item::PathCompletion => {
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                self.settings_row(
                    "path-completion",
                    ops.settings_path_completion_title,
                    ops.settings_path_completion_desc,
                    div().child(self.switch_control(
                        "settings.path_completion",
                        self.path_completion_enabled(),
                        cx,
                        |view, on, cx| view.set_path_completion_enabled(on, cx),
                    )),
                )
            }
            Item::SessionLogs => {
                let metrics = self.metrics();
                let locale = self.workspace.locale();
                let log_strings = copy::session_logs_for(locale);
                let (log_dir, raw_format) = self.session_logs_prefs_cached();
                let dir_display = super::home_relative(&log_dir.display().to_string());
                self.settings_stacked_row(
                    "session-logs",
                    label,
                    ux.settings_session_logs_hint,
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::SNUG))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(metrics.space(spacing::TIGHT))
                                .w_full()
                                .min_w_0()
                                .child(components::form_label(
                                    ux.settings_session_logs_format,
                                    metrics,
                                ))
                                .child(self.segments(
                                    "settings.session_logs.format",
                                    vec![
                                        (log_strings.plain.to_owned(), !raw_format),
                                        (log_strings.raw.to_owned(), raw_format),
                                    ],
                                    cx,
                                    |view, index, cx| view.set_session_logs_raw(index == 1, cx),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(metrics.space(spacing::TIGHT))
                                .w_full()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w(metrics.scale(ROW_LABEL_MIN_WIDTH))
                                        .gap(metrics.space(spacing::HAIRLINE))
                                        .child(components::form_label(
                                            ux.settings_session_logs_folder,
                                            metrics,
                                        ))
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(terminal::monospace_family())
                                                .text_size(metrics.caption_size())
                                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                                .debug_selector(|| {
                                                    "settings.session_logs.dir".to_owned()
                                                })
                                                .child(SharedString::from(dir_display)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(metrics.space(spacing::TIGHT))
                                        .child(
                                            components::compact_button(
                                                log_strings.folder,
                                                components::Variant::Secondary,
                                                metrics,
                                            )
                                            .id("settings.session_logs.choose")
                                            .debug_selector(|| {
                                                "settings.session_logs.choose".to_owned()
                                            })
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.choose_session_logs_folder(cx);
                                                }),
                                            ),
                                        )
                                        .child(
                                            components::compact_button(
                                                ux.settings_session_logs_open,
                                                components::Variant::Ghost,
                                                metrics,
                                            )
                                            .id("settings.session_logs.open")
                                            .debug_selector(|| {
                                                "settings.session_logs.open".to_owned()
                                            })
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.open_session_logs(None, cx);
                                                }),
                                            ),
                                        ),
                                ),
                        ),
                )
            }
            Item::BellNotice => self.settings_row(
                "bell-notice",
                label,
                ux.settings_bell_notice_hint,
                self.settings_notice_control(AttentionKind::Bell, cx),
            ),
            Item::FinishedNotice => self.settings_row(
                "finished-notice",
                label,
                ux.settings_finished_notice_hint,
                self.settings_notice_control(AttentionKind::CommandFinished, cx),
            ),
            Item::DesktopNotify => self.settings_stacked_row(
                "desktop-notify",
                label,
                ux.settings_desktop_notify_hint,
                self.settings_desktop_notify_control(cx),
            ),
            Item::Import => self.settings_row(
                "import",
                label,
                ux.settings_import_hint,
                components::icon_label_button(
                    crate::app::icons::Icon::Import,
                    self.strings().import_open,
                    components::Variant::Secondary,
                    self.metrics(),
                )
                .id("settings.import")
                .when_some(
                    self.settings_target_focus("settings.import"),
                    |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                )
                .debug_selector(|| "settings.import".to_owned())
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.select(Destination::Hosts, window, cx);
                    this.open_import(cx);
                })),
            ),
            // The backup rows open their dialogs over the settings page: the file they
            // write or read is chosen with the system's own dialog (R5, R6).
            Item::ExportBackup => self.settings_row(
                "backup-export",
                label,
                item.hint(self.workspace.locale()),
                components::icon_label_button(
                    crate::app::icons::Icon::Transfer,
                    copy::backup_for(self.workspace.locale()).export_open,
                    components::Variant::Secondary,
                    self.metrics(),
                )
                .id("settings.backup.export")
                .when_some(
                    self.settings_target_focus("settings.backup.export"),
                    |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                )
                .debug_selector(|| "settings.backup.export".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_backup_export(cx);
                })),
            ),
            Item::ImportBackup => self.settings_row(
                "backup-import",
                label,
                item.hint(self.workspace.locale()),
                components::icon_label_button(
                    crate::app::icons::Icon::FolderOpen,
                    copy::backup_for(self.workspace.locale()).import_open,
                    components::Variant::Secondary,
                    self.metrics(),
                )
                .id("settings.backup.import")
                .when_some(
                    self.settings_target_focus("settings.backup.import"),
                    |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                )
                .debug_selector(|| "settings.backup.import".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.choose_backup_import(cx);
                })),
            ),
            // These have a page of their own, and a page is never built as one row.
            Item::Shortcuts
            | Item::Policy
            | Item::Monitor
            | Item::Triggers
            | Item::KeysAndPassword
            | Item::HostTrust
            | Item::Lock
            | Item::Sync
            | Item::Modules
            | Item::AiProviders
            | Item::AiRules
            | Item::ToolPermissions
            | Item::TerminalLinkage
            | Item::McpServer
            | Item::ExternalMcp
            | Item::Update
            | Item::HostsFile
            | Item::Version => div().flex().flex_col(),
        }
    }

    /// Whether `item` is left out of the page and the search results: the terminal
    /// linkage group belongs to the assistant and goes with it when the assistant is
    /// switched off (R7).
    pub(super) fn settings_item_hidden(&self, item: Item) -> bool {
        Self::settings_item_hidden_with(self.ai_enabled, item)
    }

    fn settings_item_hidden_with(ai_enabled: bool, item: Item) -> bool {
        item == Item::TerminalLinkage && !ai_enabled
    }

    /// The search results without the items the current modules hide.
    pub(super) fn settings_results_shown(ai_enabled: bool, mut results: Vec<Item>) -> Vec<Item> {
        results.retain(|item| !Self::settings_item_hidden_with(ai_enabled, *item));
        results
    }

    /// The AI settings' terminal linkage group (R2, R5): whether a failed command
    /// offers explain/fix, and whether attached terminal text is redacted first.
    fn settings_terminal_linkage_page(&self, cx: &mut Context<Self>) -> Div {
        let linkage = copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale());
        let rows = vec![
            self.settings_row(
                "ai-failure-hint",
                linkage.settings_failure_hint,
                linkage.settings_failure_hint_hint,
                div().child(self.switch_control(
                    "settings.ai.failure_hint",
                    self.ai_failure_hint_enabled(),
                    cx,
                    |view, on, cx| view.set_ai_failure_hint(on, cx),
                )),
            ),
            self.settings_row(
                "ai-redact",
                linkage.settings_redact,
                linkage.settings_redact_hint,
                div().child(self.switch_control(
                    "settings.ai.redact",
                    self.ai_redact_context(),
                    cx,
                    |view, on, cx| view.set_ai_redact_context(on, cx),
                )),
            ),
        ];
        self.settings_card("terminal-linkage", rows)
    }

    /// Independent feature switches on AI Assistant settings (Runbooks & Built-in AI Assistant).
    fn settings_modules_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let metrics = self.metrics();
        // One quiet strip of switches instead of a card of tall rows: the modules
        // are read at a glance on every tab, and each sentence is read in its tooltip.
        let module_row =
            |id: &'static str, label: &'static str, hint: &'static str, control: Div| {
                div()
                    .id(SharedString::from(format!("settings.module.row.{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::SNUG))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::SURFACE))
                    .debug_selector(move || format!("settings.row.{id}"))
                    .tooltip(components::tooltip(hint))
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(label),
                    )
                    .child(control.flex_none())
            };
        let rows = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(module_row(
                "module-notes",
                strings.module_notes_label,
                strings.module_notes_hint,
                div().child(self.switch_control(
                    "settings.module.notes",
                    self.notes_enabled(),
                    cx,
                    |view, on, cx| view.set_notes_enabled(on, cx),
                )),
            ))
            .child(module_row(
                "module-ai",
                strings.module_ai_label,
                strings.module_ai_hint,
                div().child(self.switch_control(
                    "settings.module.ai",
                    self.ai_enabled(),
                    cx,
                    |view, on, cx| view.set_ai_enabled(on, cx),
                )),
            ));
        self.settings_surface_card("modules").child(rows)
    }

    /// Dedicated System Monitor settings page (Connections -> System monitor, R9):
    /// master switch, all 5 sub-module toggles (Resources, Processes, Ports, Containers,
    /// Services), polling refresh interval, and bottom-bar live telemetry status pill.
    fn settings_monitor_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let monitor_strings = copy::monitor_ux::monitor_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let metrics = self.metrics();

        let module_chip =
            |id: &'static str, label: &'static str, hint: &'static str, control: Div| {
                div()
                    .id(SharedString::from(format!("settings.module.row.{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::SNUG))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::SURFACE))
                    .debug_selector(move || format!("settings.row.{id}"))
                    .tooltip(components::tooltip(hint))
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(label),
                    )
                    .child(control.flex_none())
            };

        let mut rows = vec![self.settings_row(
            "module-monitor",
            monitor_strings.settings_module_label,
            monitor_strings.settings_module_hint,
            div().child(self.switch_control(
                "settings.module.monitor",
                self.monitor_prefs.is_enabled(),
                cx,
                |view, on, cx| view.set_monitor_enabled(on, cx),
            )),
        )];

        if self.monitor_prefs.is_enabled() {
            let sub_tabs_strip = div()
                .flex()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::SNUG))
                .debug_selector(|| "settings.module.monitor.sub".to_owned())
                .child(module_chip(
                    "module-monitor-resources",
                    monitor_strings.settings_resources_label,
                    monitor_strings.settings_resources_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.resources",
                        self.monitor_prefs.resources_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_resources_enabled(on, cx),
                    )),
                ))
                .child(module_chip(
                    "module-monitor-processes",
                    monitor_strings.settings_processes_label,
                    monitor_strings.settings_processes_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.processes",
                        self.monitor_prefs.processes_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_processes_enabled(on, cx),
                    )),
                ))
                .child(module_chip(
                    "module-monitor-ports",
                    monitor_strings.settings_ports_label,
                    monitor_strings.settings_ports_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.ports",
                        self.monitor_prefs.ports_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_ports_enabled(on, cx),
                    )),
                ))
                .child(module_chip(
                    "module-monitor-containers",
                    monitor_strings.settings_containers_label,
                    monitor_strings.settings_containers_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.containers",
                        self.monitor_prefs.containers_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_containers_enabled(on, cx),
                    )),
                ))
                .child(module_chip(
                    "module-monitor-services",
                    monitor_strings.settings_services_label,
                    monitor_strings.settings_services_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.services",
                        self.monitor_prefs.services_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_services_enabled(on, cx),
                    )),
                ));
            rows.push(sub_tabs_strip);

            let interval_secs = self.monitor_prefs.interval_secs();
            let can_dec = interval_secs > shellune_storage::MIN_MONITOR_INTERVAL_SECS;
            let can_inc = interval_secs < shellune_storage::MAX_MONITOR_INTERVAL_SECS;
            let interval_text = copy::fill(
                monitor_strings.settings_interval_unit,
                &[("secs", &interval_secs.to_string())],
            );
            let interval_control = div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    components::compact_button("−", components::Variant::Secondary, metrics)
                        .id("settings.module.monitor.interval.less")
                        .debug_selector(|| "settings.module.monitor.interval.less".to_owned())
                        .tooltip(components::tooltip(monitor_strings.settings_interval_less))
                        .when(!can_dec, |b| b.opacity(0.45).cursor_default())
                        .when(can_dec, |b| {
                            b.on_click(cx.listener(move |view, _, _, cx| {
                                view.set_monitor_interval_secs(interval_secs.saturating_sub(1), cx);
                            }))
                        }),
                )
                .child(
                    div()
                        .min_w(metrics.scale(MONITOR_INTERVAL_VALUE_MIN_WIDTH))
                        .flex()
                        .justify_center()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "settings.module.monitor.interval.value".to_owned())
                        .child(interval_text),
                )
                .child(
                    components::compact_button("+", components::Variant::Secondary, metrics)
                        .id("settings.module.monitor.interval.more")
                        .debug_selector(|| "settings.module.monitor.interval.more".to_owned())
                        .tooltip(components::tooltip(monitor_strings.settings_interval_more))
                        .when(!can_inc, |b| b.opacity(0.45).cursor_default())
                        .when(can_inc, |b| {
                            b.on_click(cx.listener(move |view, _, _, cx| {
                                view.set_monitor_interval_secs(interval_secs.saturating_add(1), cx);
                            }))
                        }),
                );

            rows.push(self.settings_row(
                "module-monitor-interval",
                monitor_strings.settings_interval_label,
                monitor_strings.settings_interval_hint,
                interval_control,
            ));

            rows.push(self.settings_row(
                "module-monitor-status-pill",
                wb.monitor_pill_toggle_label,
                wb.monitor_pill_toggle_hint,
                div().child(self.switch_control(
                    "settings.module.monitor.status_pill",
                    self.monitor_prefs.status_pill_enabled(),
                    cx,
                    |view, on, cx| view.set_monitor_status_pill_enabled(on, cx),
                )),
            ));
        }

        self.settings_card("monitor", rows)
    }

    /// Combined appearance mode + linked shell+terminal theme preset picker (R1).
    fn settings_theme_appearance_block(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let mut block = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .child(self.settings_theme_control(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.space(spacing::HALF))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(wb.theme_preset_label),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(wb.theme_preset_hint),
                            ),
                    )
                    .child(self.settings_theme_preset_control(cx)),
            );
        if let Some(unknown_id) = &self.theme_preset_fallback_notice {
            let detail = wb.theme_preset_fallback_detail.replace("{id}", unknown_id);
            block = block.child(self.settings_tone_row(
                Tone::Warning,
                "settings.theme.preset.fallback",
                format!("{} — {detail}", wb.theme_preset_fallback_title),
                None,
            ));
        }
        block
    }

    /// Six curated linked shell+terminal theme preset tiles (R1).
    fn settings_theme_preset_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let current = self.ui_theme_preset;
        let window_appearance = theme::appearance();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let hover_border = theme::swatch(palette::BORDER_STRONG);

        let mut grid = div()
            .debug_selector(|| "settings.theme.presets".to_owned())
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT));

        for preset in crate::app::theme::UiThemePreset::ALL {
            let active = preset == current;
            let selector = format!("settings.theme.preset.{}", preset.id());
            let label = match preset {
                crate::app::theme::UiThemePreset::Default => wb.theme_preset_default,
                crate::app::theme::UiThemePreset::Obsidian => wb.theme_preset_obsidian,
                crate::app::theme::UiThemePreset::WarmPaper => wb.theme_preset_warm_paper,
                crate::app::theme::UiThemePreset::TokyoNight => wb.theme_preset_tokyo_night,
                crate::app::theme::UiThemePreset::CatppuccinMocha => {
                    wb.theme_preset_catppuccin_mocha
                }
                crate::app::theme::UiThemePreset::CatppuccinLatte => {
                    wb.theme_preset_catppuccin_latte
                }
            };
            let polarity = match preset.fixed_appearance() {
                None => wb.theme_preset_adaptive,
                Some(theme::Appearance::Dark) => strings.theme_dark,
                Some(theme::Appearance::Light) => strings.theme_light,
            };
            let preview = preset.preview(window_appearance);

            let swatch = div()
                .flex()
                .w_full()
                .h(metrics.scale(SCHEME_SWATCH_HEIGHT))
                .rounded(metrics.radius_small())
                .border_1()
                .border_color(gpui::rgb(preview.border))
                .overflow_hidden()
                .child(
                    // Mini shell sidebar chrome + accent rail indicator
                    div()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(metrics.space(spacing::HALF))
                        .w(metrics.space(spacing::LOOSE))
                        .h_full()
                        .px(metrics.space(spacing::HAIRLINE))
                        .bg(gpui::rgb(preview.chrome))
                        .border_r_1()
                        .border_color(gpui::rgb(preview.border))
                        .child(
                            div()
                                .w_full()
                                .h(metrics.space(spacing::HAIRLINE))
                                .rounded_full()
                                .bg(gpui::rgb(preview.accent)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(metrics.space(spacing::HALF))
                                .rounded_full()
                                .bg(gpui::rgb(preview.border)),
                        ),
                )
                .child(
                    // Linked terminal canvas preview
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_between()
                        .px(metrics.space(spacing::TIGHT))
                        .bg(gpui::rgb(preview.terminal_bg))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.space(spacing::HALF))
                                .font_family(terminal::monospace_family())
                                .text_size(px(SCHEME_TAG_TEXT))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(
                                    div()
                                        .text_color(gpui::rgb(preview.terminal_green))
                                        .child("~"),
                                )
                                .child(div().text_color(gpui::rgb(preview.terminal_fg)).child("$")),
                        )
                        .child(
                            div()
                                .size(metrics.space(spacing::NARROW))
                                .rounded_full()
                                .bg(gpui::rgb(preview.accent)),
                        ),
                );

            let footer = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .w_full()
                .min_w_0()
                .pt(metrics.space(spacing::HALF))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::HALF))
                        .when(active, |row| {
                            row.child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::ACCENT_ON_TINT),
                            ))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(theme::swatch(if active {
                                    palette::ACCENT_ON_TINT
                                } else {
                                    palette::TEXT_PRIMARY
                                }))
                                .child(label),
                        ),
                )
                .child(components::settings_pill_badge(
                    polarity,
                    if active { Tone::Accent } else { Tone::Neutral },
                    metrics,
                ));

            grid = grid.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .flex()
                    .flex_col()
                    .w(metrics.scale(SCHEME_TILE_WIDTH))
                    .min_w(metrics.scale(SCHEME_TILE_MIN_WIDTH))
                    .gap(metrics.space(spacing::HALF))
                    .p(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::SURFACE
                    }))
                    .cursor_pointer()
                    .when(!active, |tile| {
                        tile.hover(move |style| style.bg(hover).border_color(hover_border))
                    })
                    .when(active, |tile| tile.elevation(Elevation::Raised))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.set_ui_theme_preset(preset, cx);
                    }))
                    .child(swatch)
                    .child(footer),
            );
        }

        grid
    }

    /// The theme choice.
    fn settings_theme_control(&self, cx: &mut Context<Self>) -> Div {
        let strings = self.strings();
        let choice = self.theme_choice;
        self.segments(
            "settings.theme",
            crate::app::theme::ThemeChoice::ALL
                .iter()
                .map(|candidate| {
                    let label = match candidate {
                        crate::app::theme::ThemeChoice::System => strings.theme_system,
                        crate::app::theme::ThemeChoice::Light => strings.theme_light,
                        crate::app::theme::ThemeChoice::Dark => strings.theme_dark,
                    };
                    (label.to_owned(), *candidate == choice)
                })
                .collect(),
            cx,
            |view, index, cx| view.set_theme(crate::app::theme::ThemeChoice::ALL[index], cx),
        )
    }

    /// The interface language.
    fn settings_language_control(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        self.segments(
            "settings.language",
            Locale::ALL
                .iter()
                .map(|candidate| (candidate.endonym().to_owned(), *candidate == locale))
                .collect(),
            cx,
            |view, index, cx| {
                if view.workspace.locale() != Locale::ALL[index] {
                    view.toggle_locale(cx);
                }
            },
        )
    }

    /// The interface density (independent of text scale, R1).
    fn settings_density_control(&self, cx: &mut Context<Self>) -> Div {
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let current = self.workspace.ui_density();
        self.segments(
            "settings.density",
            UiDensity::ALL
                .iter()
                .map(|candidate| {
                    let label = match candidate {
                        UiDensity::Auto => wb.density_auto,
                        UiDensity::Compact => wb.density_compact,
                        UiDensity::Regular => wb.density_regular,
                        UiDensity::Comfortable => wb.density_comfortable,
                    };
                    (label.to_owned(), *candidate == current)
                })
                .collect(),
            cx,
            |view, index, cx| {
                if let Some(&choice) = UiDensity::ALL.get(index) {
                    view.set_ui_density(choice, cx);
                }
            },
        )
    }

    /// The terminal inner viewport padding preset (R4).
    fn settings_terminal_padding_control(&self, cx: &mut Context<Self>) -> Div {
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let current = self.terminal_padding;
        self.segments(
            "settings.terminal.padding",
            terminal::TerminalPadding::ALL
                .iter()
                .map(|candidate| {
                    let label = match candidate {
                        terminal::TerminalPadding::Compact => wb.terminal_padding_compact,
                        terminal::TerminalPadding::Regular => wb.terminal_padding_regular,
                        terminal::TerminalPadding::Relaxed => wb.terminal_padding_relaxed,
                    };
                    (label.to_owned(), *candidate == current)
                })
                .collect(),
            cx,
            |view, index, cx| {
                if let Some(&choice) = terminal::TerminalPadding::ALL.get(index) {
                    view.set_terminal_padding(choice, cx);
                }
            },
        )
    }

    /// The interface text size.
    fn settings_zoom_control(&self, cx: &mut Context<Self>) -> Div {
        let zoom = self.workspace.zoom();
        self.segments(
            "settings.zoom",
            Zoom::ALL
                .iter()
                .map(|candidate| (candidate.label().to_owned(), *candidate == zoom))
                .collect(),
            cx,
            |view, index, cx| {
                view.workspace.set_zoom(Zoom::ALL[index]);
                cx.notify();
            },
        )
    }

    /// Whether short fades are drawn.
    fn settings_motion_control(&self, cx: &mut Context<Self>) -> Div {
        let strings = self.strings();
        let motion = self.workspace.motion();
        self.segments(
            "settings.motion",
            [Motion::Full, Motion::Reduced]
                .iter()
                .map(|candidate| {
                    (
                        if candidate.allows_animation() {
                            strings.motion_full
                        } else {
                            strings.motion_reduced
                        }
                        .to_owned(),
                        *candidate == motion,
                    )
                })
                .collect(),
            cx,
            |view, index, cx| {
                let wanted = if index == 0 {
                    Motion::Full
                } else {
                    Motion::Reduced
                };
                view.workspace.set_motion(wanted);
                cx.notify();
            },
        )
    }

    /// Upgraded live terminal typography & theme preview card showing real primary + CJK
    /// fonts, ligatures (`-> != => ===`), ASCII + CJK text, color scheme, size, line height,
    /// selection highlight, and cursor style (R12, R13).
    fn settings_terminal_preview(&self) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let strings = self.strings();
        let scheme = self.terminal_scheme();
        let app_appearance = theme::appearance();
        let pal = scheme.palette(app_appearance);
        let (resolved, preview_font) = self.settings_preview_font_cached();
        let font_size = self.workspace.local_font_size();
        let preview_font_px = font_size.clamp(11.0, 20.0);
        let line_height_px = (preview_font_px * self.terminal_line_height).round();
        let scheme_label = match scheme {
            crate::app::theme::TerminalScheme::FollowApp => ux.settings_scheme_app,
            crate::app::theme::TerminalScheme::Dark => strings.theme_dark,
            crate::app::theme::TerminalScheme::Light => strings.theme_light,
            other => other.theme_name().unwrap_or(strings.theme_dark),
        };
        let font_summary = match self.terminal_cjk_font_family.as_deref() {
            Some(cjk) if !resolved.cjk_missing => format!("{} + {cjk}", resolved.primary),
            _ => resolved.primary.clone(),
        };
        let meta = format!(
            "{font_summary} · {font_size:.0} px · {:.2}×",
            self.terminal_line_height
        );

        let bg = gpui::rgb(pal.background);
        let fg = gpui::rgb(pal.foreground);
        let red = gpui::rgb(pal.ansi[1]);
        let green = gpui::rgb(pal.ansi[2]);
        let yellow = gpui::rgb(pal.ansi[3]);
        let blue = gpui::rgb(pal.ansi[4]);
        let magenta = gpui::rgb(pal.ansi[5]);
        let cyan = gpui::rgb(pal.ansi[6]);
        let muted = gpui::rgb(pal.ansi[8]);
        let selection_bg = gpui::rgb(pal.selection);
        let cursor_color = gpui::rgb(pal.cursor);

        let cursor_el = match self.terminal_cursor_shape {
            shellune_terminal::CursorShape::Block => div()
                .flex_none()
                .w(px((preview_font_px * 0.6).round().max(6.0)))
                .h(px(preview_font_px.round()))
                .rounded(px(PREVIEW_CURSOR_RADIUS))
                .bg(cursor_color),
            shellune_terminal::CursorShape::Beam => div()
                .flex_none()
                .w(px(PREVIEW_CURSOR_STROKE))
                .h(px(preview_font_px.round()))
                .rounded(px(PREVIEW_CURSOR_RADIUS))
                .bg(cursor_color),
            shellune_terminal::CursorShape::Underline => div()
                .flex()
                .flex_none()
                .items_end()
                .w(px((preview_font_px * 0.65).round().max(7.0)))
                .h(px(preview_font_px.round()))
                .child(div().w_full().h(px(PREVIEW_CURSOR_STROKE)).bg(cursor_color)),
            shellune_terminal::CursorShape::HollowBlock => div()
                .flex_none()
                .w(px((preview_font_px * 0.6).round().max(6.0)))
                .h(px(preview_font_px.round()))
                .rounded(px(PREVIEW_CURSOR_RADIUS))
                .border_1()
                .border_color(cursor_color),
            shellune_terminal::CursorShape::Hidden => div().flex_none().size_0(),
        };

        let window_dots = div()
            .flex()
            .items_center()
            .gap(px(SCHEME_DOT_GAP))
            .child(
                div()
                    .size(px(PREVIEW_WINDOW_DOT_SIZE))
                    .rounded_full()
                    .bg(red),
            )
            .child(
                div()
                    .size(px(PREVIEW_WINDOW_DOT_SIZE))
                    .rounded_full()
                    .bg(yellow),
            )
            .child(
                div()
                    .size(px(PREVIEW_WINDOW_DOT_SIZE))
                    .rounded_full()
                    .bg(green),
            );

        let preview_run = |text: &str, color: gpui::Rgba| gpui::TextRun {
            len: text.len(),
            font: preview_font.clone(),
            color: color.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let prompt_line = gpui::StyledText::new("deploy@prod:~/shellune $ git status -sb")
            .with_runs(vec![
                preview_run("deploy@prod", green),
                preview_run(":", muted),
                preview_run("~/shellune", blue),
                preview_run(" $ git status -sb", fg),
            ]);
        let diff_line_text = format!(" M src/app/terminal.rs  +42 / -8  {CJK_PREVIEW_SAMPLE}");
        let diff_line = gpui::StyledText::new(diff_line_text).with_runs(vec![
            preview_run(" M ", yellow),
            preview_run("src/app/terminal.rs  ", fg),
            preview_run("+42", green),
            preview_run(" / ", muted),
            preview_run("-8  ", red),
            preview_run(CJK_PREVIEW_SAMPLE, magenta),
        ]);

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded(metrics.radius_large())
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .bg(theme::swatch(palette::CARD))
            .elevation(Elevation::Raised)
            .overflow_hidden()
            .debug_selector(|| "settings.terminal.preview".to_owned())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::TIGHT))
                    .bg(theme::swatch(palette::CHROME))
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(window_dots)
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(ux.settings_terminal_preview_label),
                            )
                            .child(components::settings_pill_badge(
                                scheme_label,
                                Tone::Accent,
                                metrics,
                            ))
                            .when(self.terminal_ligatures, |row| {
                                row.child(components::settings_pill_badge(
                                    ux.settings_font_ligatures_on_badge,
                                    Tone::Positive,
                                    metrics,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(meta)),
                    ),
            )
            .child({
                let pad = self.terminal_padding.margins();
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .pl(metrics.space(pad.left))
                    .pr(metrics.space(pad.right))
                    .pt(metrics.space(pad.top))
                    .pb(metrics.space(pad.bottom))
                    .bg(bg)
                    .font(preview_font)
                    .text_size(px(preview_font_px))
                    .line_height(px(line_height_px))
                    .text_color(fg)
                    .child(div().w_full().min_w_0().child(prompt_line))
                    .child(div().w_full().min_w_0().child(diff_line))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(div().text_color(cyan).child("$ "))
                                    .child(div().text_color(fg).child("ssh "))
                                    .child(
                                        div()
                                            .px(px(PREVIEW_SELECTION_PADDING))
                                            .rounded(px(PREVIEW_SELECTION_RADIUS))
                                            .bg(selection_bg)
                                            .text_color(fg)
                                            .child("prod-eu-1"),
                                    )
                                    .child(div().pl(px(PREVIEW_CURSOR_GAP)).child(cursor_el)),
                            )
                            // Single contiguous text run so fonts with ligatures join them live.
                            .child(
                                div()
                                    .text_color(muted)
                                    .debug_selector(|| {
                                        "settings.terminal.preview.ligatures".to_owned()
                                    })
                                    .child(LIGATURE_SAMPLE),
                            ),
                    )
            })
    }

    /// Cached `(ResolvedTerminalFont, gpui::Font)` for Terminal settings so scrolling does
    /// not rescan `self.installed_fonts` on every frame.
    fn settings_preview_font_cached(&self) -> (terminal::ResolvedTerminalFont, gpui::Font) {
        let rev = self.installed_fonts_rev;
        if let Some(cached) = self.settings_preview_font_cache.borrow().as_ref()
            && cached.primary_pref == self.terminal_font_family
            && cached.cjk_pref == self.terminal_cjk_font_family
            && cached.ligatures == self.terminal_ligatures
            && cached.installed_rev == rev
        {
            return (cached.resolved.clone(), cached.gpui_font.clone());
        }
        let resolved = self.settings_preview_resolved_font();
        let gpui_font = resolved.to_gpui_font();
        *self.settings_preview_font_cache.borrow_mut() = Some(CachedPreviewFont {
            primary_pref: self.terminal_font_family.clone(),
            cjk_pref: self.terminal_cjk_font_family.clone(),
            ligatures: self.terminal_ligatures,
            installed_rev: rev,
            resolved: resolved.clone(),
            gpui_font: gpui_font.clone(),
        });
        (resolved, gpui_font)
    }

    /// Cached installed flags for `TERMINAL_FONT_PRESETS`, refreshed only when
    /// `installed_fonts_rev` changes instead of scanning all system fonts on every frame.
    fn settings_preset_installed_flags(&self) -> Vec<bool> {
        let rev = self.installed_fonts_rev;
        if let Some((cached_rev, flags)) = self.settings_preset_installed_cache.borrow().as_ref()
            && *cached_rev == rev
        {
            return flags.clone();
        }
        let has_catalog = !self.installed_fonts.is_empty();
        let flags: Vec<bool> = terminal::TERMINAL_FONT_PRESETS
            .iter()
            .map(|preset| {
                !has_catalog || terminal::font_family_available(preset, &self.installed_fonts)
            })
            .collect();
        *self.settings_preset_installed_cache.borrow_mut() = Some((rev, flags.clone()));
        flags
    }

    /// Returns a measured placeholder height when Terminal sub-block `block_index`
    /// (`0` = unpinned preview, `1..=4` = groups) sits outside the visible scroll viewport
    /// plus overscan and holds no active target/picker/editor.
    fn settings_terminal_block_placeholder_height(
        &self,
        block_index: usize,
    ) -> Option<gpui::Pixels> {
        if block_index == 2 && self.terminal_font_picker.is_open() {
            return None;
        }
        if block_index == 4 && self.shell_profile.is_some() {
            return None;
        }
        if let Some(item) = self.settings_pending_reveal_item.get()
            && terminal_block_for_item(item) == Some(block_index)
        {
            return None;
        }
        if let Some((target_id, _)) = self.settings_nav.control_focus.as_ref()
            && terminal_block_for_control_focus(target_id) == Some(block_index)
        {
            return None;
        }
        let area = self.settings_scroll.bounds();
        if area.size.height <= px(0.0) {
            return None;
        }
        let (top_y, height) = self.settings_terminal_virtual.borrow().blocks[block_index]?;
        if height <= px(0.0) {
            return None;
        }
        let offset_y = self.settings_scroll.offset().y;
        let vis_top = -offset_y;
        let vis_bottom = vis_top + area.size.height;
        let overscan = px(TERMINAL_BLOCK_OVERSCAN);
        let offscreen = top_y + height < vis_top - overscan || top_y > vis_bottom + overscan;
        offscreen.then_some(height)
    }

    /// The font the terminal preview is drawn in: the same resolution, fallbacks and
    /// ligature features a terminal pane uses (R9).
    fn settings_preview_resolved_font(&self) -> terminal::ResolvedTerminalFont {
        terminal::resolve_terminal_font(
            self.terminal_font_family.as_deref(),
            self.terminal_cjk_font_family.as_deref(),
            self.terminal_ligatures,
            &self.installed_fonts,
        )
    }

    /// The font the terminal preview is drawn in, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn settings_preview_font_for_test(&self) -> gpui::Font {
        self.settings_preview_resolved_font().to_gpui_font()
    }

    /// Keyboard Tab ring across the Typography font pickers and sibling Font Ligatures row (R9, R12).
    pub(super) fn terminal_typography_tab_stops(&self) -> Vec<TabStop> {
        vec![
            TabStop::Control(self.terminal_font_picker.primary_trigger_focus.clone()),
            TabStop::Control(self.terminal_font_picker.cjk_trigger_focus.clone()),
            TabStop::Control(self.terminal_ligatures_focus.clone()),
        ]
    }

    /// Decoupled sibling Font Ligatures switch control (R9, R12).
    fn settings_terminal_ligatures_switch(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        let on = self.terminal_ligatures;
        let ring = theme::swatch(palette::FOCUS_RING);
        components::labelled_switch(
            on,
            if on { ux.notice_on } else { ux.notice_off },
            "settings.terminal.ligatures",
            metrics,
        )
        .id("settings.terminal.ligatures")
        .debug_selector(|| "settings.terminal.ligatures".to_owned())
        .px(metrics.space(spacing::HAIRLINE))
        .rounded(metrics.radius_small())
        .border_2()
        .border_color(gpui::transparent_black())
        .track_focus(&self.terminal_ligatures_focus)
        .focus(move |style| style.border_color(ring))
        .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
            let keystroke = &event.keystroke;
            let modifiers = &keystroke.modifiers;
            let bare = !modifiers.control && !modifiers.alt && !modifiers.platform;
            match keystroke.key.as_str() {
                "enter" | "space" if bare && !modifiers.shift => {
                    cx.stop_propagation();
                    window.prevent_default();
                    if !event.is_held {
                        view.set_terminal_ligatures(!view.terminal_ligatures, cx);
                    }
                }
                "tab" if bare => {
                    cx.stop_propagation();
                    let stops = view.terminal_typography_tab_stops();
                    if let Some(index) = stops
                        .iter()
                        .position(|stop| stop.is_control(&view.terminal_ligatures_focus))
                    {
                        TabStop::step(&stops, index, modifiers.shift, window, cx);
                    }
                    cx.notify();
                }
                _ => {}
            }
        }))
        .on_click(cx.listener(|view, event: &gpui::ClickEvent, _window, cx| {
            if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                return;
            }
            view.set_terminal_ligatures(!view.terminal_ligatures, cx);
        }))
    }

    /// Renders the Terminal category as five clearly titled, hairline-divided setting cards
    /// with decoupled sibling Font Ligatures row and dedicated History, Completion & Session Logs
    /// section (R9, R12, R13).
    fn settings_terminal_groups(
        &self,
        highlighted: Option<Item>,
        can_virtualize: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let groups: [(&'static str, &[Item]); 5] = [
            (
                ux.settings_terminal_group_appearance,
                &[Item::Scheme, Item::TerminalPadding],
            ),
            (
                ux.settings_terminal_group_typography,
                &[
                    Item::FontSize,
                    Item::FontFamily,
                    Item::LineHeight,
                    Item::FontLigatures,
                ],
            ),
            (
                ux.settings_terminal_group_cursor_buffer,
                &[Item::Cursor, Item::Scrollback],
            ),
            (
                ux.settings_terminal_group_behavior,
                &[
                    Item::Clipboard,
                    Item::Highlight,
                    Item::DefaultShell,
                    Item::ShellIntegration,
                    Item::ExternalEditor,
                ],
            ),
            (
                ux.settings_terminal_group_history_logs,
                &[
                    Item::CommandHistory,
                    Item::InlineHistorySuggestions,
                    Item::PathCompletion,
                    Item::SessionLogs,
                ],
            ),
        ];

        let mut stack = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::LOOSE))
            .debug_selector(|| "settings.group.terminal".to_owned());

        for (group_index, (heading, items)) in groups.into_iter().enumerate() {
            let block_index = group_index + 1;
            if can_virtualize
                && let Some(height) = self.settings_terminal_block_placeholder_height(block_index)
            {
                let selector = format!("settings.terminal.group.{group_index}.placeholder");
                stack = stack.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .h(height)
                        .debug_selector(move || selector.clone()),
                );
                continue;
            }
            #[cfg(test)]
            {
                self.settings_terminal_virtual
                    .borrow_mut()
                    .last_hydrated_blocks += 1;
            }
            let count = items.len();
            let mut card = components::settings_surface_card(metrics)
                .p(px(0.0))
                .gap(px(0.0))
                .overflow_hidden();
            for (index, &item) in items.iter().enumerate() {
                card = card.child(self.settings_item_row_slot(
                    item,
                    index + 1 < count,
                    highlighted == Some(item),
                    cx,
                ));
            }
            stack = stack.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(self.settings_section_header(heading, None))
                    .child(card),
            );
        }

        let scroll = self.settings_scroll.clone();
        let virtual_state = self.settings_terminal_virtual.clone();
        stack.on_children_prepainted(move |children_bounds, _window, _cx| {
            let scroll_bounds = scroll.bounds();
            if scroll_bounds.size.height <= px(0.0) {
                return;
            }
            let offset_y = scroll.offset().y;
            let mut state = virtual_state.borrow_mut();
            for (group_index, child_bounds) in children_bounds.iter().take(5).enumerate() {
                if child_bounds.size.height > px(0.0) {
                    let top_y = child_bounds.origin.y - scroll_bounds.origin.y - offset_y;
                    state.blocks[group_index + 1] = Some((top_y, child_bounds.size.height));
                }
            }
        })
    }

    /// Upgraded Terminal color scheme gallery: roomy responsive swatch cards with taller
    /// terminal preview strips, ANSI palette dots, non-cramped polarity pills, and crisp
    /// active check badges (R13).
    fn settings_scheme_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let strings = self.strings();
        let current = self.terminal_scheme();
        let app_appearance = theme::appearance();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let hover_border = theme::swatch(palette::BORDER_STRONG);

        let build_card = |index: usize,
                          candidate: crate::app::theme::TerminalScheme,
                          compact_base: bool| {
            let active = candidate == current;
            let selector = format!("settings.scheme.{index}");
            let label = match candidate {
                crate::app::theme::TerminalScheme::FollowApp => ux.settings_scheme_app,
                crate::app::theme::TerminalScheme::Dark => strings.theme_dark,
                crate::app::theme::TerminalScheme::Light => strings.theme_light,
                other => other.theme_name().unwrap_or(strings.theme_dark),
            };
            let pal = candidate.palette(app_appearance);
            let polarity = match candidate.appearance(app_appearance) {
                theme::Appearance::Dark => strings.theme_dark,
                theme::Appearance::Light => strings.theme_light,
            };

            let swatch = if candidate == crate::app::theme::TerminalScheme::FollowApp {
                let dark_pal = crate::app::theme::TerminalScheme::Dark.palette(app_appearance);
                let light_pal = crate::app::theme::TerminalScheme::Light.palette(app_appearance);
                div()
                    .flex()
                    .w_full()
                    .h(metrics.scale(SCHEME_SWATCH_HEIGHT))
                    .rounded(metrics.radius_small())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .bg(gpui::rgb(dark_pal.background))
                            .child(
                                div()
                                    .text_size(px(SCHEME_TAG_TEXT))
                                    .font_family(terminal::monospace_family())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(gpui::rgb(dark_pal.ansi[2]))
                                    .child("~ $"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .bg(gpui::rgb(light_pal.background))
                            .child(
                                div()
                                    .text_size(px(SCHEME_TAG_TEXT))
                                    .font_family(terminal::monospace_family())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(gpui::rgb(light_pal.ansi[4]))
                                    .child("~ $"),
                            ),
                    )
            } else {
                let dots = [
                    pal.ansi[1],
                    pal.ansi[2],
                    pal.ansi[3],
                    pal.ansi[4],
                    pal.ansi[5],
                ];
                let dots_width = SCHEME_DOT_SIZE * dots.len() as f32
                    + SCHEME_DOT_GAP * (dots.len().saturating_sub(1)) as f32;
                let dot_row = gpui::canvas(
                    |_bounds, _window, _cx| {},
                    move |bounds, (), window, _cx| {
                        let dot = px(SCHEME_DOT_SIZE);
                        let step = px(SCHEME_DOT_SIZE + SCHEME_DOT_GAP);
                        let radius = dot / 2.0;
                        let y = bounds.origin.y + (bounds.size.height - dot) / 2.0;
                        for (idx, color) in dots.into_iter().enumerate() {
                            let x = bounds.origin.x + step * idx as f32;
                            window.paint_quad(gpui::quad(
                                gpui::Bounds::new(gpui::point(x, y), gpui::size(dot, dot)),
                                radius,
                                gpui::rgb(color),
                                px(0.0),
                                gpui::transparent_black(),
                                gpui::BorderStyle::default(),
                            ));
                        }
                    },
                )
                .flex_none()
                .w(px(dots_width))
                .h(px(SCHEME_DOT_SIZE));
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(metrics.scale(SCHEME_SWATCH_HEIGHT))
                    .px(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_small())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(gpui::rgb(pal.background))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HALF))
                            .font_family(terminal::monospace_family())
                            .text_size(px(SCHEME_TAG_TEXT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().text_color(gpui::rgb(pal.ansi[2])).child("~"))
                            .child(div().text_color(gpui::rgb(pal.foreground)).child("$")),
                    )
                    .child(dot_row)
            };

            let footer = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .w_full()
                .min_w_0()
                .pt(metrics.space(spacing::HALF))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::HALF))
                        .when(active, |row| {
                            row.child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::ACCENT_ON_TINT),
                            ))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(theme::swatch(if active {
                                    palette::ACCENT_ON_TINT
                                } else {
                                    palette::TEXT_PRIMARY
                                }))
                                .child(SharedString::from(label)),
                        ),
                )
                .when(!compact_base, |row| {
                    row.child(components::settings_pill_badge(
                        polarity,
                        if active { Tone::Accent } else { Tone::Neutral },
                        metrics,
                    ))
                });

            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector({
                    let selector = selector.clone();
                    move || selector.clone()
                })
                .when_some(
                    self.settings_target_focus("settings.scheme")
                        .filter(|_| active),
                    |button, focus| {
                        button
                            .track_focus(&focus)
                            .focus(super::files_focus_ring)
                            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, _, cx| {
                                if event.keystroke.modifiers.modified() {
                                    return;
                                }
                                let delta = match event.keystroke.key.as_str() {
                                    "left" | "up" => -1isize,
                                    "right" | "down" => 1isize,
                                    _ => return,
                                };
                                let all = crate::app::theme::TerminalScheme::ALL;
                                let current_idx = all
                                    .iter()
                                    .position(|s| *s == view.terminal_scheme())
                                    .unwrap_or(0);
                                let next_idx =
                                    crate::app::palette::step(current_idx, delta, all.len());
                                view.set_terminal_scheme(all[next_idx], cx);
                                cx.stop_propagation();
                            }))
                    },
                )
                .flex()
                .flex_col()
                .min_w(metrics.scale(if compact_base {
                    SCHEME_TILE_COMPACT_MIN_WIDTH
                } else {
                    SCHEME_TILE_MIN_WIDTH
                }))
                .when(compact_base, |tile| tile.flex_1())
                .when(!compact_base, |tile| {
                    tile.w(metrics.scale(SCHEME_TILE_WIDTH))
                })
                .gap(metrics.space(spacing::HALF))
                .p(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_medium())
                .border_1()
                .border_color(theme::swatch(if active {
                    palette::ACCENT
                } else {
                    palette::BORDER
                }))
                .bg(theme::swatch(if active {
                    palette::ACCENT_TINT
                } else {
                    palette::SURFACE
                }))
                .cursor_pointer()
                .when(!active, |tile| {
                    tile.hover(move |style| style.bg(hover).border_color(hover_border))
                })
                .when(active, |tile| tile.elevation(Elevation::Raised))
                .on_click(cx.listener(move |view, _event, _window, cx| {
                    view.set_terminal_scheme(candidate, cx);
                }))
                .child(swatch)
                .child(footer)
        };

        let mut base_row = div()
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT));
        for (index, &candidate) in crate::app::theme::TerminalScheme::ALL[..3]
            .iter()
            .enumerate()
        {
            base_row = base_row.child(build_card(index, candidate, true));
        }

        let mut themes_grid = div()
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT));
        for (offset, &candidate) in crate::app::theme::TerminalScheme::ALL[3..]
            .iter()
            .enumerate()
        {
            themes_grid = themes_grid.child(build_card(offset + 3, candidate, false));
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::BASE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_scheme_base),
                    )
                    .child(base_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_scheme_themes),
                    )
                    .child(themes_grid),
            )
    }

    /// Opens the searchable installed-font combobox for `target` and focuses its search field (R12).
    pub(super) fn open_terminal_font_picker(
        &mut self,
        target: TerminalFontPickerTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_font_picker.open_target == Some(target) {
            self.close_terminal_font_picker(Some(window), cx);
            return;
        }
        self.terminal_font_picker.open_target = Some(target);
        self.terminal_font_picker.highlighted_index = 0;
        self.terminal_font_picker.last_query.clear();
        let placeholder = copy::ux_for(self.workspace.locale()).settings_font_search_placeholder;
        self.terminal_font_picker
            .search_field
            .update(cx, |field, cx| {
                field.set_placeholder(placeholder, cx);
                field.set_text("", cx);
            });
        self.terminal_font_picker.scroll.scroll_to_top_of_item(0);
        window.focus(
            self.terminal_font_picker
                .search_field
                .read(cx)
                .focus_handle(),
        );
        cx.notify();
    }

    /// Closes the terminal font picker dropdown and optionally restores focus to its trigger (R12).
    pub(super) fn close_terminal_font_picker(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.terminal_font_picker.open_target.take();
        self.terminal_font_picker.highlighted_index = 0;
        if let (Some(target), Some(window)) = (previous, window) {
            window.focus(self.terminal_font_picker.trigger_focus(target));
        }
        cx.notify();
    }

    /// Commits a selected font option for `target`, closes the picker, and restores trigger focus.
    fn commit_terminal_font_option(
        &mut self,
        target: TerminalFontPickerTarget,
        option: FontPickerOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = match option {
            FontPickerOption::SystemDefault => None,
            FontPickerOption::Installed(name) | FontPickerOption::Custom(name) => Some(name),
        };
        match target {
            TerminalFontPickerTarget::Primary => self.set_terminal_font_family(next, cx),
            TerminalFontPickerTarget::Cjk => self.set_terminal_cjk_font_family(next, cx),
        }
        self.close_terminal_font_picker(Some(window), cx);
    }

    /// Handles `Up` / `Down` / `Enter` / `Esc` while the searchable terminal font picker is open (R12).
    pub(super) fn terminal_font_picker_handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.terminal_font_picker.open_target else {
            return false;
        };
        let stroke = &event.keystroke;
        let modifiers = &stroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        let query = self
            .terminal_font_picker
            .search_field
            .read(cx)
            .text()
            .to_owned();
        let catalog = self.terminal_font_picker.filtered_catalog(
            &self.installed_fonts,
            self.installed_fonts_rev,
            &query,
            target,
        );
        let total = catalog.total_selectable();
        match stroke.key.as_str() {
            "escape" => {
                self.close_terminal_font_picker(Some(window), cx);
                window.prevent_default();
                cx.stop_propagation();
                true
            }
            "tab" => {
                let stops = self.terminal_typography_tab_stops();
                let trigger = self.terminal_font_picker.trigger_focus(target).clone();
                self.terminal_font_picker.close();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&trigger)) {
                    TabStop::step(&stops, index, modifiers.shift, window, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                true
            }
            "up" => {
                if total > 0 {
                    let current = self.terminal_font_picker.highlighted_index.min(total - 1);
                    self.terminal_font_picker.highlighted_index = current.saturating_sub(1);
                    self.scroll_terminal_font_picker_to_highlighted(&catalog);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
                true
            }
            "down" => {
                if total > 0 {
                    let current = self.terminal_font_picker.highlighted_index.min(total - 1);
                    self.terminal_font_picker.highlighted_index = (current + 1).min(total - 1);
                    self.scroll_terminal_font_picker_to_highlighted(&catalog);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
                true
            }
            "enter" => {
                if total > 0 {
                    let idx = self.terminal_font_picker.highlighted_index.min(total - 1);
                    if let Some(option) = catalog.option_at(idx) {
                        self.commit_terminal_font_option(target, option, window, cx);
                    }
                }
                window.prevent_default();
                cx.stop_propagation();
                true
            }
            _ => false,
        }
    }

    /// Keeps the keyboard-highlighted font picker option scrolled into view, working both
    /// with direct children and with the virtualized row list.
    fn scroll_terminal_font_picker_to_highlighted(&self, catalog: &terminal::FontPickerCatalog) {
        let child_idx = catalog.scroll_child_index(self.terminal_font_picker.highlighted_index);
        let total_rows = catalog.total_selectable()
            + usize::from(!catalog.recommended.is_empty())
            + usize::from(!catalog.other.is_empty());
        if !self.settings_virtualization_enabled() || total_rows <= 20 {
            self.terminal_font_picker.scroll.scroll_to_item(child_idx);
            return;
        }
        let gap = px(components::HAIRLINE_WIDTH);
        let (opt_h, hdr_h) = {
            let vstate = self.terminal_font_picker.virtual_state.borrow();
            (vstate.option_height, vstate.header_height)
        };
        let mut headers_before = 0usize;
        let rec_header = (!catalog.recommended.is_empty())
            .then_some(usize::from(catalog.include_system_default));
        let other_header = (!catalog.other.is_empty()).then_some(
            usize::from(catalog.include_system_default)
                + usize::from(!catalog.recommended.is_empty())
                + catalog.recommended.len(),
        );
        if rec_header.is_some_and(|pos| pos < child_idx) {
            headers_before += 1;
        }
        if other_header.is_some_and(|pos| pos < child_idx) {
            headers_before += 1;
        }
        let options_before = child_idx.saturating_sub(headers_before);
        let top = (opt_h + gap) * options_before as f32 + (hdr_h + gap) * headers_before as f32;
        let bottom = top + opt_h;
        let scroll = &self.terminal_font_picker.scroll;
        let viewport_h = {
            let h = scroll.bounds().size.height;
            if h > px(0.0) {
                h
            } else {
                self.metrics().scale(FONT_PICKER_LIST_MAX_HEIGHT)
            }
        };
        let cur_top = -scroll.offset().y;
        let cur_bottom = cur_top + viewport_h;
        if top < cur_top {
            scroll.set_offset(gpui::point(px(0.0), -top));
        } else if bottom > cur_bottom {
            scroll.set_offset(gpui::point(px(0.0), -(bottom - viewport_h).max(px(0.0))));
        }
    }

    /// One combobox trigger button for Primary monospace or CJK fallback (R12).
    fn settings_font_picker_trigger(
        &self,
        target: TerminalFontPickerTarget,
        configured: Option<&str>,
        missing: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let ux = copy::ux();
        let open = self.terminal_font_picker.open_target == Some(target);
        let focus = self.terminal_font_picker.trigger_focus(target).clone();
        let (trigger_id, display_label, use_custom_face, dot_tone) = match (target, configured) {
            (TerminalFontPickerTarget::Primary, Some(name)) => (
                "settings.terminal.font.trigger",
                name.to_owned(),
                !missing,
                if missing {
                    Some(Tone::Warning)
                } else {
                    Some(Tone::Positive)
                },
            ),
            (TerminalFontPickerTarget::Primary, None) => (
                "settings.terminal.font.trigger",
                copy::fill(
                    ux.settings_font_system_default_named,
                    &[("font", terminal::monospace_family())],
                ),
                false,
                None,
            ),
            (TerminalFontPickerTarget::Cjk, Some(name)) => (
                "settings.terminal.cjk_font.trigger",
                name.to_owned(),
                !missing,
                if missing {
                    Some(Tone::Warning)
                } else {
                    Some(Tone::Positive)
                },
            ),
            (TerminalFontPickerTarget::Cjk, None) => (
                "settings.terminal.cjk_font.trigger",
                ux.settings_font_cjk_auto.to_owned(),
                false,
                None,
            ),
        };
        let state = if open {
            components::ControlState::Focused
        } else {
            components::ControlState::Resting
        };
        let hover_border = theme::swatch(palette::BORDER_STRONG);
        let hover_bg = theme::swatch(palette::SURFACE_HOVER);
        let leading = match dot_tone {
            Some(tone) => components::status_dot(tone, metrics).into_any_element(),
            None => icons::icon(
                match target {
                    TerminalFontPickerTarget::Primary => Icon::Terminal,
                    TerminalFontPickerTarget::Cjk => Icon::Globe,
                },
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            )
            .into_any_element(),
        };

        components::field_frame(state, metrics)
            .id(trigger_id)
            .debug_selector(move || trigger_id.to_owned())
            .w_full()
            .min_w_0()
            .h(metrics.control_height())
            .justify_between()
            .gap(metrics.space(spacing::TIGHT))
            .cursor_pointer()
            .track_focus(&focus)
            .focus(super::files_focus_ring)
            .when(!open, |el| {
                el.hover(move |s| s.border_color(hover_border).bg(hover_bg))
            })
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.open_terminal_font_picker(target, window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                let modifiers = &stroke.modifiers;
                let bare = !modifiers.control && !modifiers.alt && !modifiers.platform;
                match stroke.key.as_str() {
                    "enter" | "space" | "down" if bare && !modifiers.shift => {
                        this.open_terminal_font_picker(target, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                    "up" if bare && !modifiers.shift => {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                    "tab" if bare => {
                        let stops = this.terminal_typography_tab_stops();
                        let trigger = this.terminal_font_picker.trigger_focus(target);
                        if let Some(index) = stops.iter().position(|stop| stop.is_control(trigger))
                        {
                            TabStop::step(&stops, index, modifiers.shift, window, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(leading)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .when(use_custom_face, |el| {
                                el.font_family(SharedString::from(display_label.clone()))
                            })
                            .text_color(theme::swatch(if configured.is_some() {
                                palette::TEXT_PRIMARY
                            } else {
                                palette::TEXT_SECONDARY
                            }))
                            .child(SharedString::from(display_label)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .when(missing, |row| {
                        row.child(components::settings_pill_badge(
                            ux.settings_font_not_installed_badge,
                            Tone::Warning,
                            metrics,
                        ))
                    })
                    .child(icons::icon(
                        if open {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    )),
            )
    }

    /// Searchable, independently scrollable installed-font dropdown panel (R12).
    fn settings_font_picker_panel(
        &self,
        target: TerminalFontPickerTarget,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let query = self
            .terminal_font_picker
            .search_field
            .read(cx)
            .text()
            .to_owned();
        let catalog = self.terminal_font_picker.filtered_catalog(
            &self.installed_fonts,
            self.installed_fonts_rev,
            &query,
            target,
        );
        let total = catalog.total_selectable();
        let highlighted = if total > 0 {
            self.terminal_font_picker.highlighted_index.min(total - 1)
        } else {
            0
        };
        let active_value = match target {
            TerminalFontPickerTarget::Primary => self.terminal_font_family.as_deref(),
            TerminalFontPickerTarget::Cjk => self.terminal_cjk_font_family.as_deref(),
        };
        let target_label = match target {
            TerminalFontPickerTarget::Primary => ux.settings_terminal_font_primary_label,
            TerminalFontPickerTarget::Cjk => ux.settings_terminal_cjk_font_label,
        };
        let sample_text = match target {
            TerminalFontPickerTarget::Primary => FONT_SAMPLE_PRIMARY,
            TerminalFontPickerTarget::Cjk => FONT_SAMPLE_CJK,
        };
        let count_badge = copy::fill(
            ux.settings_font_count,
            &[("count", &self.installed_fonts.len().to_string())],
        );
        let hover_bg = theme::swatch(palette::SURFACE_HOVER);

        let mut list = div()
            .id("settings.terminal.font.picker.list")
            .debug_selector(|| "settings.terminal.font.picker.list".to_owned())
            .track_scroll(&self.terminal_font_picker.scroll)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(FONT_PICKER_LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .gap(px(components::HAIRLINE_WIDTH));

        let mut option_idx = 0usize;

        let build_row = |idx: usize,
                         label: String,
                         sample: Option<(String, Option<String>)>,
                         badge: Option<(&'static str, Tone)>,
                         selected: bool,
                         is_highlighted: bool,
                         option: FontPickerOption,
                         cx: &mut Context<Self>| {
            let selector = format!("settings.terminal.font.option.{idx}");
            div()
                .id(("settings.terminal.font.option", idx))
                .debug_selector(move || selector.clone())
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::HALF + spacing::HAIRLINE))
                .rounded(metrics.radius_small())
                .bg(if is_highlighted {
                    theme::swatch(palette::ACCENT_TINT)
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .when(!is_highlighted, |row| row.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.commit_terminal_font_option(target, option.clone(), window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(components::accent_mark(is_highlighted, metrics))
                        .child(if selected {
                            icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(if is_highlighted {
                                    palette::ACCENT_ON_TINT
                                } else {
                                    palette::ACCENT
                                }),
                            )
                            .into_any_element()
                        } else {
                            div()
                                .flex_none()
                                .w(metrics.small_icon_size())
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.label_size())
                                .font_weight(if selected || is_highlighted {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme::swatch(if is_highlighted {
                                    palette::ACCENT_ON_TINT
                                } else {
                                    palette::TEXT_PRIMARY
                                }))
                                .child(SharedString::from(label)),
                        ),
                )
                .when_some(sample, |row, (text, family)| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .when_some(family, |el, fam| el.font_family(SharedString::from(fam)))
                            .text_color(theme::swatch(if is_highlighted {
                                palette::ACCENT_ON_TINT
                            } else {
                                palette::TEXT_MUTED
                            }))
                            .child(SharedString::from(text)),
                    )
                })
                .when_some(badge, |row, (text, tone)| {
                    row.child(components::settings_pill_badge(text, tone, metrics))
                })
        };

        let section_header = |title: &'static str, count: usize| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(metrics.space(spacing::TIGHT))
                .pt(metrics.space(spacing::TIGHT))
                .pb(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(title),
                )
                .child(components::badge(count, Tone::Neutral, metrics))
        };

        let scroll = self.terminal_font_picker.scroll.clone();
        let can_virtualize_picker = self.settings_virtualization_enabled();
        let gap = px(components::HAIRLINE_WIDTH);
        enum FontPickerRow<'a> {
            Header(&'static str, usize),
            SystemDefault(usize),
            Installed(usize, &'a str),
            Custom(usize, &'a str),
        }
        let mut flat_rows: Vec<FontPickerRow<'_>> = Vec::with_capacity(total + 3);
        if catalog.include_system_default {
            flat_rows.push(FontPickerRow::SystemDefault(option_idx));
            option_idx += 1;
        }
        if !catalog.recommended.is_empty() {
            let group_title = match target {
                TerminalFontPickerTarget::Primary => ux.settings_font_group_recommended,
                TerminalFontPickerTarget::Cjk => ux.settings_font_group_cjk,
            };
            flat_rows.push(FontPickerRow::Header(
                group_title,
                catalog.recommended.len(),
            ));
            for name in &catalog.recommended {
                flat_rows.push(FontPickerRow::Installed(option_idx, name.as_str()));
                option_idx += 1;
            }
        }
        if !catalog.other.is_empty() {
            flat_rows.push(FontPickerRow::Header(
                ux.settings_font_group_other,
                catalog.other.len(),
            ));
            for name in &catalog.other {
                flat_rows.push(FontPickerRow::Installed(option_idx, name.as_str()));
                option_idx += 1;
            }
        }
        if let Some(custom) = catalog.custom_entry.as_deref() {
            flat_rows.push(FontPickerRow::Custom(option_idx, custom));
        }

        let picker_key = (
            target,
            query.clone(),
            self.installed_fonts_rev,
            self.workspace.zoom(),
            self.workspace.effective_density(),
        );
        let (option_h, header_h) = {
            let mut vstate = self.terminal_font_picker.virtual_state.borrow_mut();
            if vstate.key.as_ref() != Some(&picker_key) {
                vstate.key = Some(picker_key);
                vstate.option_height = metrics.scale(FONT_PICKER_ROW_DEFAULT_HEIGHT);
                vstate.header_height = metrics.scale(FONT_PICKER_HEADER_DEFAULT_HEIGHT);
            }
            (vstate.option_height, vstate.header_height)
        };
        let row_height = |row: &FontPickerRow<'_>| match row {
            FontPickerRow::Header(_, _) => header_h,
            _ => option_h,
        };

        let render_flat_row = |row: &FontPickerRow<'_>, cx: &mut Context<Self>| match row {
            FontPickerRow::Header(title, count) => section_header(title, *count).into_any_element(),
            FontPickerRow::SystemDefault(idx) => {
                let default_detail = match target {
                    TerminalFontPickerTarget::Primary => terminal::monospace_family().to_owned(),
                    TerminalFontPickerTarget::Cjk => ux.settings_font_cjk_auto.to_owned(),
                };
                build_row(
                    *idx,
                    ux.settings_font_system_default.to_owned(),
                    Some((default_detail, None)),
                    None,
                    active_value.is_none(),
                    *idx == highlighted,
                    FontPickerOption::SystemDefault,
                    cx,
                )
                .into_any_element()
            }
            FontPickerRow::Installed(idx, name) => {
                let selected = active_value.is_some_and(|v| v.eq_ignore_ascii_case(name));
                build_row(
                    *idx,
                    (*name).to_owned(),
                    Some((sample_text.to_owned(), Some((*name).to_owned()))),
                    None,
                    selected,
                    *idx == highlighted,
                    FontPickerOption::Installed((*name).to_owned()),
                    cx,
                )
                .into_any_element()
            }
            FontPickerRow::Custom(idx, custom) => {
                let label = copy::fill(ux.settings_font_use_custom, &[("font", custom)]);
                let selected = active_value.is_some_and(|v| v.eq_ignore_ascii_case(custom));
                build_row(
                    *idx,
                    label,
                    None,
                    Some((ux.settings_font_custom_badge, Tone::Warning)),
                    selected,
                    *idx == highlighted,
                    FontPickerOption::Custom((*custom).to_owned()),
                    cx,
                )
                .into_any_element()
            }
        };

        if flat_rows.is_empty() {
            if self.installed_fonts.is_empty() && query.trim().is_empty() {
                list = list.child(
                    div()
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::SNUG))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(ux.settings_font_empty_hint),
                );
            }
        } else if !can_virtualize_picker || flat_rows.len() <= 20 {
            #[cfg(test)]
            {
                self.terminal_font_picker
                    .virtual_state
                    .borrow_mut()
                    .last_hydrated_rows = flat_rows.len();
            }
            for row in &flat_rows {
                list = list.child(render_flat_row(row, cx));
            }
        } else {
            let viewport_h = {
                let b = scroll.bounds().size.height;
                if b > px(0.0) {
                    b
                } else {
                    metrics.scale(FONT_PICKER_LIST_MAX_HEIGHT)
                }
            };
            let vis_top = (-scroll.offset().y).max(px(0.0));
            let vis_bottom = vis_top + viewport_h;
            let overscan = px(FONT_PICKER_ROW_OVERSCAN);
            let target_top = (vis_top - overscan).max(px(0.0));
            let target_bottom = vis_bottom + overscan;

            let total_rows = flat_rows.len();
            let mut y = px(0.0);
            let mut start = total_rows;
            let mut end = total_rows;
            for (i, row) in flat_rows.iter().enumerate() {
                let h = row_height(row) + gap;
                if start == total_rows && y + h >= target_top {
                    start = i;
                }
                if start != total_rows && y > target_bottom {
                    end = i;
                    break;
                }
                y += h;
            }
            if start >= total_rows {
                start = total_rows.saturating_sub(2);
                end = total_rows;
            } else {
                end = end.max(start + 1).min(total_rows);
            }
            let highlighted_flat = (total > 0).then(|| catalog.scroll_child_index(highlighted));
            let mut hydrated: Vec<usize> = Vec::with_capacity(end - start + 1);
            if let Some(hi) = highlighted_flat
                && hi < start
            {
                hydrated.push(hi);
            }
            hydrated.extend(start..end);
            if let Some(hi) = highlighted_flat
                && hi >= end
                && hi < total_rows
            {
                hydrated.push(hi);
            }
            #[cfg(test)]
            {
                self.terminal_font_picker
                    .virtual_state
                    .borrow_mut()
                    .last_hydrated_rows = hydrated.len();
            }

            let mut inner = div().flex().flex_col().w_full().min_w_0().gap(gap);
            let mut hydrated_meta: Vec<(usize, bool)> = Vec::with_capacity(hydrated.len());
            let mut child_pos = 0usize;
            let mut cursor = 0usize;
            for row_idx in hydrated {
                if row_idx > cursor {
                    let mut spacer_h = px(0.0);
                    for r in &flat_rows[cursor..row_idx] {
                        spacer_h += row_height(r) + gap;
                    }
                    spacer_h = (spacer_h - gap).max(px(0.0));
                    inner = inner.child(div().flex_none().w_full().min_w_0().h(spacer_h));
                    child_pos += 1;
                }
                let is_header = matches!(flat_rows[row_idx], FontPickerRow::Header(_, _));
                inner = inner.child(render_flat_row(&flat_rows[row_idx], cx));
                hydrated_meta.push((child_pos, is_header));
                child_pos += 1;
                cursor = row_idx + 1;
            }
            if cursor < total_rows {
                let mut spacer_h = px(0.0);
                for r in &flat_rows[cursor..total_rows] {
                    spacer_h += row_height(r) + gap;
                }
                spacer_h = (spacer_h - gap).max(px(0.0));
                inner = inner.child(div().flex_none().w_full().min_w_0().h(spacer_h));
            }
            let vstate = self.terminal_font_picker.virtual_state.clone();
            list = list.child(inner.on_children_prepainted(
                move |children_bounds, _window, _cx| {
                    let mut state = vstate.borrow_mut();
                    for &(pos, is_header) in &hydrated_meta {
                        if let Some(b) = children_bounds.get(pos)
                            && b.size.height > px(0.0)
                        {
                            if is_header {
                                state.header_height = b.size.height;
                            } else {
                                state.option_height = b.size.height;
                            }
                        }
                    }
                },
            ));
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_large())
            .bg(theme::swatch(palette::RAISED))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .elevation(Elevation::Overlay)
            .debug_selector(|| "settings.terminal.font.picker".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(target_label),
                            )
                            .when(!self.installed_fonts.is_empty(), |row| {
                                row.child(components::settings_pill_badge(
                                    count_badge,
                                    Tone::Neutral,
                                    metrics,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child({
                                let wb =
                                    copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                                components::icon_only_button(Icon::Refresh, metrics)
                                    .id("settings.terminal.font.refresh")
                                    .debug_selector(|| "settings.terminal.font.refresh".to_owned())
                                    .tooltip(components::tooltip(wb.terminal_font_refresh_tooltip))
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.refresh_installed_fonts(window, cx);
                                    }))
                            })
                            .child(
                                components::icon_only_button(Icon::Close, metrics)
                                    .id("settings.terminal.font.picker.close")
                                    .debug_selector(|| {
                                        "settings.terminal.font.picker.close".to_owned()
                                    })
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.close_terminal_font_picker(Some(window), cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.terminal.font.picker.search".to_owned())
                    .child(self.terminal_font_picker.search_field.clone()),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .child(list)
                    .child(crate::app::scrollbar::bar(
                        "settings.terminal.font.picker.scrollbar",
                        self.terminal_font_picker.scroll.clone(),
                    )),
            )
            .child(
                div()
                    .pt(metrics.space(spacing::HAIRLINE))
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.settings_font_picker_keys),
            )
    }

    /// Searchable system-installed font combobox pickers for Primary monospace and CJK
    /// fallback, with installed-state badges on quick presets, manual custom fallback,
    /// one-click reset, and missing-font warnings (R12).
    fn settings_terminal_font_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let hover_border = theme::swatch(palette::BORDER_STRONG);
        let (resolved, _) = self.settings_preview_font_cached();
        let current_primary = self.terminal_font_family.as_deref().unwrap_or("");
        let has_catalog = !self.installed_fonts.is_empty();
        let preset_installed = self.settings_preset_installed_flags();

        let mut presets = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "settings.terminal.font.presets".to_owned());
        for (idx, preset) in terminal::TERMINAL_FONT_PRESETS.iter().enumerate() {
            let active = current_primary.eq_ignore_ascii_case(preset);
            let installed = preset_installed.get(idx).copied().unwrap_or(true);
            let name = (*preset).to_owned();
            presets = presets.child(
                div()
                    .id(SharedString::from(format!(
                        "settings.terminal.font.preset.{idx}"
                    )))
                    .debug_selector(move || format!("settings.terminal.font.preset.{idx}"))
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .px(metrics.space(spacing::SNUG))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::SURFACE
                    }))
                    .text_size(metrics.caption_size())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(theme::swatch(if active {
                        palette::ACCENT_ON_TINT
                    } else if installed {
                        palette::TEXT_PRIMARY
                    } else {
                        palette::TEXT_MUTED
                    }))
                    .cursor_pointer()
                    .when(!active, |chip| {
                        chip.hover(move |style| style.bg(hover).border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.terminal_font_picker.close();
                        this.set_terminal_font_family(Some(name.clone()), cx);
                    }))
                    .when(has_catalog && installed, |chip| {
                        chip.tooltip(components::tooltip(ux.settings_font_installed_badge))
                            .child(components::status_dot(Tone::Positive, metrics))
                    })
                    .child(*preset)
                    .when(has_catalog && !installed, |chip| {
                        chip.child(components::settings_pill_badge(
                            ux.settings_font_not_installed_badge,
                            Tone::Neutral,
                            metrics,
                        ))
                    }),
            );
        }

        let mut primary_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics.scale(FONT_COLUMN_MIN_WIDTH))
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_font_primary_label),
                    )
                    .when(self.terminal_font_family.is_some(), |row| {
                        row.child(
                            components::compact_button(
                                ux.settings_terminal_font_clear,
                                components::Variant::Ghost,
                                metrics,
                            )
                            .id("settings.terminal.font.reset")
                            .debug_selector(|| "settings.terminal.font.reset".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.terminal_font_picker.close();
                                    this.set_terminal_font_family(None, cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.terminal.font".to_owned())
                    .child(self.settings_font_picker_trigger(
                        TerminalFontPickerTarget::Primary,
                        self.terminal_font_family.as_deref(),
                        resolved.primary_missing,
                        cx,
                    )),
            );

        if resolved.primary_missing
            && let Some(requested) = self.terminal_font_family.as_deref()
        {
            let msg = copy::fill(
                ux.settings_terminal_font_missing,
                &[("font", requested), ("fallback", &resolved.primary)],
            );
            primary_col = primary_col.child(self.settings_tone_line(
                Tone::Warning,
                "settings.terminal.font.missing",
                msg,
                None,
            ));
        }

        let mut cjk_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics.scale(FONT_COLUMN_MIN_WIDTH))
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_cjk_font_label),
                    )
                    .when(self.terminal_cjk_font_family.is_some(), |row| {
                        row.child(
                            components::compact_button(
                                ux.settings_terminal_font_clear,
                                components::Variant::Ghost,
                                metrics,
                            )
                            .id("settings.terminal.cjk_font.reset")
                            .debug_selector(|| "settings.terminal.cjk_font.reset".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.terminal_font_picker.close();
                                    this.set_terminal_cjk_font_family(None, cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.terminal.cjk_font".to_owned())
                    .child(self.settings_font_picker_trigger(
                        TerminalFontPickerTarget::Cjk,
                        self.terminal_cjk_font_family.as_deref(),
                        resolved.cjk_missing,
                        cx,
                    )),
            );

        if resolved.cjk_missing
            && let Some(requested) = self.terminal_cjk_font_family.as_deref()
        {
            let msg = copy::fill(ux.settings_terminal_cjk_missing, &[("font", requested)]);
            cjk_col = cjk_col.child(self.settings_tone_line(
                Tone::Warning,
                "settings.terminal.cjk_font.missing",
                msg,
                None,
            ));
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::SNUG))
                    .child(primary_col)
                    .child(cjk_col),
            )
            .when_some(self.terminal_font_picker.open_target, |col, target| {
                col.child(self.settings_font_picker_panel(target, cx))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.settings_terminal_font_presets_label),
                    )
                    .child(presets),
            )
    }

    /// Unified equal-height rounded stepper frame shared by Font Size and Line Height (R13).
    fn settings_stepper_frame(&self) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(metrics.control_height())
            .rounded(metrics.radius_medium())
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .overflow_hidden()
    }

    /// Terminal line-height ratio unified stepper (`1.00..=1.80`, step `0.05`, default `1.25`).
    fn settings_line_height_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ratio = self.terminal_line_height;
        let changed = (ratio - shellune_terminal::LINE_HEIGHT_RATIO).abs() >= 0.005;
        let hover = theme::swatch(palette::SURFACE_HOVER);
        self.settings_stepper_frame()
            .child(
                components::icon_button("-", metrics)
                    .w(metrics.scale(STEPPER_BUTTON_WIDTH))
                    .h_full()
                    .rounded(px(0.0))
                    .border_0()
                    .id("settings.line_height.less")
                    .debug_selector(|| "settings.line_height.less".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_terminal_line_height(this.terminal_line_height - 0.05, cx);
                    })),
            )
            .child(
                div()
                    .id("settings.line_height.value")
                    .debug_selector(|| "settings.line_height.value".to_owned())
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(metrics.scale(STEPPER_VALUE_WIDTH))
                    .h_full()
                    .px(metrics.space(spacing::TIGHT))
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(changed, |badge| {
                        badge
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.set_terminal_line_height(
                                    shellune_terminal::LINE_HEIGHT_RATIO,
                                    cx,
                                );
                            }))
                    })
                    .child(SharedString::from(format!("{ratio:.2}×"))),
            )
            .child(
                components::icon_button("+", metrics)
                    .w(metrics.scale(STEPPER_BUTTON_WIDTH))
                    .h_full()
                    .rounded(px(0.0))
                    .border_0()
                    .id("settings.line_height.more")
                    .when_some(
                        self.settings_target_focus("settings.line_height.more"),
                        |button, focus| {
                            button
                                .track_focus(&focus)
                                .focus(super::files_focus_ring)
                                .on_key_down(cx.listener(
                                    |view, event: &gpui::KeyDownEvent, _, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        let step = match event.keystroke.key.as_str() {
                                            "left" | "down" => -0.05,
                                            "right" | "up" => 0.05,
                                            _ => return,
                                        };
                                        view.set_terminal_line_height(
                                            view.terminal_line_height + step,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    },
                                ))
                        },
                    )
                    .debug_selector(|| "settings.line_height.more".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_terminal_line_height(this.terminal_line_height + 0.05, cx);
                    })),
            )
    }

    /// Reusable aligned sub-row for compound Settings controls (Cursor, Clipboard, Notices) (R13).
    pub(super) fn settings_sub_row(
        &self,
        label: &'static str,
        with_divider: bool,
        control: impl IntoElement,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_w_0()
            .when(with_divider, |row| {
                row.pt(metrics.space(spacing::TIGHT))
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER))
            })
            .child(
                div()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(label),
            )
            .child(control)
    }

    /// Terminal cursor shape and blink toggle with clean hairline-separated sub-rows.
    fn settings_cursor_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let shapes = [
            (
                shellune_terminal::CursorShape::Block,
                format!("▮ {}", ux.settings_cursor_block),
            ),
            (
                shellune_terminal::CursorShape::Beam,
                format!("▏ {}", ux.settings_cursor_beam),
            ),
            (
                shellune_terminal::CursorShape::Underline,
                format!("▁ {}", ux.settings_cursor_underline),
            ),
        ];
        let shape_picker = self.segments(
            "settings.cursor.shape",
            shapes
                .iter()
                .map(|(shape, label)| (label.clone(), *shape == self.terminal_cursor_shape))
                .collect(),
            cx,
            move |view, index, cx| {
                let choices = [
                    shellune_terminal::CursorShape::Block,
                    shellune_terminal::CursorShape::Beam,
                    shellune_terminal::CursorShape::Underline,
                ];
                if let Some(&shape) = choices.get(index) {
                    view.set_terminal_cursor_shape(shape, cx);
                }
            },
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(self.settings_sub_row(
                ux.settings_terminal_cursor_shape_label,
                false,
                shape_picker,
            ))
            .child(self.settings_sub_row(
                ux.settings_cursor_blink,
                true,
                self.switch_control(
                    "settings.cursor.blink",
                    self.terminal_cursor_blink,
                    cx,
                    |view, on, cx| view.set_terminal_cursor_blink(on, cx),
                ),
            ))
    }

    /// Terminal scrollback line limit field + clean preset pills (`1_000..=100_000`).
    fn settings_scrollback_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let hover_border = theme::swatch(palette::BORDER_STRONG);
        let presets: [(u32, &'static str); 5] = [
            (2_000, "2,000"),
            (10_000, "10,000"),
            (25_000, "25,000"),
            (50_000, "50,000"),
            (100_000, "100,000"),
        ];
        let mut preset_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HALF));
        for (index, &(lines, label)) in presets.iter().enumerate() {
            let active = lines == self.terminal_scrollback;
            let selector = format!("settings.scrollback.preset.{index}");
            preset_row = preset_row.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .flex()
                    .items_center()
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::SURFACE
                    }))
                    .text_size(metrics.caption_size())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(theme::swatch(if active {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::TEXT_PRIMARY
                    }))
                    .cursor_pointer()
                    .when(!active, |chip| {
                        chip.hover(move |style| style.bg(hover).border_color(hover_border))
                    })
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.set_terminal_scrollback(lines, cx);
                    }))
                    .child(label),
            );
        }

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .w(metrics.scale(SCROLLBACK_FIELD_WIDTH))
                            .debug_selector(|| "settings.scrollback.input".to_owned())
                            .child(self.terminal_scrollback_field.clone()),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.settings_terminal_scrollback_unit),
                    ),
            )
            .child(preset_row)
    }

    /// Opt-in Copy-on-Select toggle and right-click selector with clean hairline sub-rows.
    fn settings_clipboard_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let right_click_picker = self.segments(
            "settings.clipboard.right_click",
            terminal::TerminalRightClick::ALL
                .iter()
                .map(|choice| {
                    let label = match choice {
                        terminal::TerminalRightClick::ContextMenu => ux.settings_right_click_menu,
                        terminal::TerminalRightClick::Paste => ux.settings_right_click_paste,
                    };
                    (label.to_owned(), *choice == self.terminal_right_click)
                })
                .collect(),
            cx,
            |view, index, cx| {
                if let Some(&choice) = terminal::TerminalRightClick::ALL.get(index) {
                    view.set_terminal_right_click(choice, cx);
                }
            },
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(self.settings_sub_row(
                ux.settings_copy_on_select,
                false,
                self.switch_control(
                    "settings.clipboard.copy_on_select",
                    self.terminal_copy_on_select,
                    cx,
                    |view, on, cx| view.set_terminal_copy_on_select(on, cx),
                ),
            ))
            .child(self.settings_sub_row(ux.settings_right_click_label, true, right_click_picker))
    }

    /// The terminal font size: unified equal-height stepper with click-to-reset center value.
    fn settings_font_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let font = self.workspace.local_font_size();
        let changed = (font - shellune_terminal::DEFAULT_FONT_SIZE).abs() >= f32::EPSILON;
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let reset_tip = copy::fill(
            copy::ux().terminal_font_reset,
            &[(
                "size",
                &format!("{:.0}", shellune_terminal::DEFAULT_FONT_SIZE),
            )],
        );
        self.settings_stepper_frame()
            .child(
                components::icon_button("A-", metrics)
                    .w(metrics.scale(STEPPER_BUTTON_WIDTH))
                    .h_full()
                    .rounded(px(0.0))
                    .border_0()
                    .id("settings.font.less")
                    .debug_selector(|| "settings.font.less".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_terminal_font_size(this.workspace.local_font_size() - 1.0, cx);
                    })),
            )
            .child(
                div()
                    .id("settings.font.value")
                    .debug_selector(|| "settings.font.value".to_owned())
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(metrics.scale(STEPPER_VALUE_WIDTH))
                    .h_full()
                    .px(metrics.space(spacing::TIGHT))
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(changed, |badge| {
                        badge
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .tooltip(components::tooltip(reset_tip))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.set_terminal_font_size(
                                    shellune_terminal::DEFAULT_FONT_SIZE,
                                    cx,
                                );
                            }))
                    })
                    .child(SharedString::from(format!("{font:.0} px"))),
            )
            .child(
                components::icon_button("A+", metrics)
                    .w(metrics.scale(STEPPER_BUTTON_WIDTH))
                    .h_full()
                    .rounded(px(0.0))
                    .border_0()
                    .id("settings.font.more")
                    .when_some(
                        self.settings_target_focus("settings.font.more"),
                        |button, focus| {
                            button
                                .track_focus(&focus)
                                .focus(super::files_focus_ring)
                                .on_key_down(cx.listener(
                                    |view, event: &gpui::KeyDownEvent, _, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        let step = match event.keystroke.key.as_str() {
                                            "left" | "down" => -1.0,
                                            "right" | "up" => 1.0,
                                            _ => return,
                                        };
                                        view.set_terminal_font_size(
                                            view.workspace.local_font_size() + step,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    },
                                ))
                        },
                    )
                    .debug_selector(|| "settings.font.more".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_terminal_font_size(this.workspace.local_font_size() + 1.0, cx);
                    })),
            )
    }

    /// The shell the + button opens.
    fn settings_shell_control(&self, cx: &mut Context<Self>) -> Div {
        let choice = self.workspace.shell_choice();
        let options = self
            .workspace
            .shells()
            .iter()
            .enumerate()
            .map(|(index, shell)| (shell.name().to_owned(), index == choice))
            .collect();
        self.segments("settings.shell", options, cx, |view, index, cx| {
            view.workspace.select_shell(index);
            cx.notify();
        })
    }

    /// One background reminder, on or off (R7).
    ///
    /// The two are switched one by one: knowing that a long command in another tab ended
    /// is not the same wish as hearing about every bell. Both only decide whether a tab is
    /// marked, so turning one off leaves the bell byte, the command blocks and every
    /// disconnect reason exactly as they were.
    fn settings_notice_control(&self, kind: AttentionKind, cx: &mut Context<Self>) -> Div {
        let notifications = self.workspace.attention_settings();
        let on = match kind {
            AttentionKind::Bell => notifications.bell,
            AttentionKind::CommandFinished => notifications.finished,
        };
        let id = match kind {
            AttentionKind::Bell => "settings.notice.bell",
            AttentionKind::CommandFinished => "settings.notice.finished",
        };
        div().child(self.switch_control(id, on, cx, move |view, on, cx| {
            view.set_attention_notice(kind, on, cx);
        }))
    }

    /// Desktop notifications from terminals that are not in front (R2): a switch for
    /// programs' own requests, one for long commands, and how long is long.
    ///
    /// The threshold is offered as a few steps; a value written into the file by hand
    /// that is none of them is shown as one more step, selected, so the page never
    /// claims a value the window does not use.
    fn settings_desktop_notify_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let settings = self.workspace.notify_settings();
        let mut steps: Vec<u32> = vec![5, 10, 30, 60, 300];
        if !steps.contains(&settings.long_command_secs) {
            steps.push(settings.long_command_secs);
            steps.sort_unstable();
        }
        let options = steps
            .iter()
            .map(|secs| {
                (
                    copy::fill(
                        ux.settings_notify_threshold,
                        &[("seconds", &secs.to_string())],
                    ),
                    *secs == settings.long_command_secs,
                )
            })
            .collect();
        let threshold_control = if settings.long_command {
            self.segments(
                "settings.notify.threshold",
                options,
                cx,
                move |view, index, cx| {
                    if let Some(secs) = steps.get(index) {
                        view.set_long_command_secs(*secs, cx);
                    }
                },
            )
        } else {
            let mut bar = components::segmented(metrics)
                .debug_selector(|| "settings.notify.threshold".to_owned())
                .opacity(0.5);
            for (index, (label, selected)) in options.into_iter().enumerate() {
                bar = bar.child(
                    components::segment(label, selected, metrics)
                        .id(SharedString::from(format!(
                            "settings.notify.threshold.{index}"
                        )))
                        .debug_selector(move || format!("settings.notify.threshold.{index}"))
                        .cursor_default()
                        .text_color(theme::swatch(palette::DISABLED_TEXT)),
                );
            }
            bar
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(self.settings_sub_row(
                ux.settings_notify_program,
                false,
                self.switch_control(
                    "settings.notify.program",
                    settings.program,
                    cx,
                    |view, on, cx| view.set_desktop_notify(NotifyKind::Program, on, cx),
                ),
            ))
            .child(self.settings_sub_row(
                ux.settings_notify_long,
                true,
                self.switch_control(
                    "settings.notify.long",
                    settings.long_command,
                    cx,
                    |view, on, cx| view.set_desktop_notify(NotifyKind::LongCommand, on, cx),
                ),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .w_full()
                    .min_w_0()
                    .pt(metrics.space(spacing::HAIRLINE))
                    .child(threshold_control),
            )
    }

    /// The connection page: split cleanly into Security & reconnect and Keepalive & timeouts
    /// cards using unified Settings group headers and bilingual copy (R13, R20).
    fn settings_connection_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let on = self.connection_draft.keepalive_on();
        let switching = self.switch_control("settings.keepalive", on, cx, |view, on, cx| {
            view.set_connection_keepalive(on, cx);
        });
        let window = match self.connection_draft.detection_window_secs() {
            Some(seconds) => copy::fill(ux.connection_window, &[("seconds", &seconds.to_string())]),
            None => ux.connection_window_off.to_owned(),
        };
        let keepalive_row = self.settings_row(
            "keepalive",
            ux.host_connection_title,
            ux.connection_window_hint,
            switching,
        );
        let interval_row = self.settings_connection_row(
            ConnectionField::KeepaliveInterval,
            ux.settings_keepalive_interval_hint,
        );
        let misses_row = self.settings_connection_row(
            ConnectionField::KeepaliveMisses,
            ux.settings_keepalive_misses_hint,
        );
        let timeout_row = self.settings_connection_row(
            ConnectionField::ConnectTimeout,
            ux.settings_connect_timeout_hint,
        );
        let sec_strings = self.security_strings();
        let active_profile = self.ssh_security_profile();
        let profile_options = vec![
            (
                sec_strings.ssh_profile_modern.to_owned(),
                active_profile == shellune_core::SshSecurityProfile::Modern,
            ),
            (
                sec_strings.ssh_profile_strict_pq.to_owned(),
                active_profile == shellune_core::SshSecurityProfile::StrictPostQuantum,
            ),
            (
                sec_strings.ssh_profile_legacy.to_owned(),
                active_profile == shellune_core::SshSecurityProfile::LegacyCompat,
            ),
        ];
        let profile_control = self.segments(
            "settings.policy.ssh_profile",
            profile_options,
            cx,
            |view, index, cx| {
                let next = match index {
                    1 => shellune_core::SshSecurityProfile::StrictPostQuantum,
                    2 => shellune_core::SshSecurityProfile::LegacyCompat,
                    _ => shellune_core::SshSecurityProfile::Modern,
                };
                view.set_ssh_security_profile(next, cx);
            },
        );
        let profile_detail = match active_profile {
            shellune_core::SshSecurityProfile::Modern => sec_strings.ssh_profile_modern_hint,
            shellune_core::SshSecurityProfile::StrictPostQuantum => {
                sec_strings.ssh_profile_strict_pq_hint
            }
            shellune_core::SshSecurityProfile::LegacyCompat => sec_strings.ssh_profile_legacy_hint,
        };
        let ssh_profile_row = self.settings_row(
            "ssh_profile",
            sec_strings.ssh_profile_title,
            profile_detail,
            profile_control,
        );
        let auto_cfg = self.auto_reconnect_config();
        let auto_toggle = self.switch_control(
            "settings.policy.auto_reconnect",
            auto_cfg.enabled,
            cx,
            |view, enabled, cx| {
                let mut next = view.auto_reconnect_config();
                next.enabled = enabled;
                view.set_auto_reconnect_config(next, cx);
            },
        );
        let auto_reconnect_row = self.settings_row(
            "auto_reconnect",
            ux.settings_auto_reconnect,
            ux.settings_auto_reconnect_hint,
            auto_toggle,
        );
        let attempts_options = [3_u8, 5, 10, 20];
        let attempts_control = self.segments(
            "settings.policy.auto_reconnect.attempts",
            attempts_options
                .iter()
                .map(|&n| (n.to_string(), auto_cfg.max_attempts == n))
                .collect(),
            cx,
            move |view, index, cx| {
                if let Some(&max_attempts) = attempts_options.get(index) {
                    let mut next = view.auto_reconnect_config();
                    next.max_attempts = max_attempts;
                    view.set_auto_reconnect_config(next, cx);
                }
            },
        );
        let auto_attempts_row = self.settings_row(
            "auto_reconnect_attempts",
            ux.settings_auto_reconnect_attempts,
            ux.settings_auto_reconnect_attempts_hint,
            attempts_control,
        );
        let delay_options = [1_u16, 2, 5, 10];
        let delay_control = self.segments(
            "settings.policy.auto_reconnect.delay",
            delay_options
                .iter()
                .map(|&s| (format!("{s}s"), auto_cfg.initial_delay_secs == s))
                .collect(),
            cx,
            move |view, index, cx| {
                if let Some(&initial_delay_secs) = delay_options.get(index) {
                    let mut next = view.auto_reconnect_config();
                    next.initial_delay_secs = initial_delay_secs;
                    if next.max_delay_secs < initial_delay_secs {
                        next.max_delay_secs = initial_delay_secs;
                    }
                    view.set_auto_reconnect_config(next, cx);
                }
            },
        );
        let auto_delay_row = self.settings_row(
            "auto_reconnect_delay",
            ux.settings_auto_reconnect_delay,
            ux.settings_auto_reconnect_delay_hint,
            delay_control,
        );

        let security_rows = vec![
            ssh_profile_row,
            auto_reconnect_row,
            auto_attempts_row,
            auto_delay_row,
        ];

        let mut keepalive_rows = vec![
            keepalive_row,
            interval_row,
            misses_row,
            timeout_row,
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::SNUG))
                .gap(metrics.space(spacing::HALF))
                .bg(theme::swatch(palette::CHROME))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "settings.policy.window".to_owned())
                        .child(SharedString::from(window)),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "settings.policy.note".to_owned())
                        .child(ux.connection_defaults_note),
                ),
        ];
        if self
            .connection_choice
            .is_some_and(|choice| choice != shellune_core::ConnectionDefaults::default())
        {
            keepalive_rows.push(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::TIGHT))
                    .child(
                        components::compact_button(
                            ux.settings_reset_default,
                            components::Variant::Secondary,
                            metrics,
                        )
                        .id("settings.policy.reset")
                        .debug_selector(|| "settings.policy.reset".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.reset_connection_defaults(cx);
                            },
                        )),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::LOOSE))
            .debug_selector(|| "settings.card.policy".to_owned())
            .child(self.settings_group_card(
                "policy.security",
                Some(ux.settings_connection_group_security),
                None,
                security_rows,
            ))
            .child(self.settings_group_card(
                "policy.keepalive",
                Some(ux.settings_connection_group_keepalive),
                None,
                keepalive_rows,
            ))
    }

    /// One number of the connection page: its field, and the reason a value was refused.
    ///
    /// The refusal sits under the field that produced it and nowhere else, so a person
    /// correcting a number reads the sentence about that number (R20).
    fn settings_connection_row(&self, field: ConnectionField, hint: &'static str) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = copy::ux();
        let mut control = div()
            .flex()
            .flex_col()
            .items_end()
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .w(metrics.scale(NUMBER_FIELD_WIDTH))
                    .debug_selector(move || format!("settings.policy.{}", field.id()))
                    .child(self.connection_fields.get(field).clone()),
            );
        if let Some((refused, problem)) = self.connection_draft.error()
            && refused == field
        {
            control = control.child(
                div()
                    .max_w(metrics.scale(NUMBER_PROBLEM_WIDTH))
                    .text_size(metrics.caption_size())
                    .text_color(theme::Tone::Danger.text())
                    .debug_selector(move || format!("settings.policy.error.{}", field.id()))
                    .child(SharedString::from(connection_problem_text(problem, locale))),
            );
        }
        self.settings_row(field.id(), field.label(ux), hint, control)
    }

    /// The about row: what this build is and the version it reports.
    fn settings_version_row(&self) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let version = format!("{} {}", ux.settings_version, self.version());
        // A bare text div stretches to the control column, and that column's minimum is
        // zero, so the line collapses and the version wraps one glyph per row. The floor
        // is the real-font width, capped to the row, so it stays one line in the card.
        let reserved = components::reserved_text_width(&version, metrics.label_size())
            .min(components::settings_row_content_cap(metrics));
        self.settings_row(
            "about",
            crate::app::product::NAME,
            match self.workspace.locale() {
                Locale::English => crate::app::product::TAGLINE_EN,
                Locale::Chinese => crate::app::product::TAGLINE_ZH,
            },
            div()
                .min_w(reserved)
                .flex_none()
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::HALF))
                .rounded_full()
                .bg(theme::swatch(palette::SURFACE_SELECTED))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .whitespace_nowrap()
                .font_family(terminal::monospace_family())
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .debug_selector(|| "status.version".to_owned())
                .id("settings.version.focus")
                .when_some(
                    self.settings_target_focus("status.version"),
                    |value, focus| value.track_focus(&focus).focus(super::files_focus_ring),
                )
                .child(SharedString::from(version)),
        )
    }
}

impl ShelluneView {
    /// One item's controls inside one card.
    ///
    /// The card is the box a row and every control in it has to stay inside: the page
    /// scrolls downwards only, so a control drawn past the card's right edge is drawn
    /// past the window as well (R8, 720x480).
    pub(super) fn settings_card(&self, id: &'static str, rows: Vec<Div>) -> Div {
        let count = rows.len();
        let metrics = self.metrics();
        let mut card = components::settings_surface_card(metrics)
            .p(px(0.0))
            .gap(px(0.0))
            .overflow_hidden()
            .debug_selector(move || format!("settings.card.{id}"));
        for (index, row) in rows.into_iter().enumerate() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(index + 1 < count, |slot| {
                        slot.border_b_1()
                            .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    })
                    .child(row),
            );
        }
        card
    }

    /// The one-line sentence under a settings label (ADR-9).
    ///
    /// A page says what a setting is in one line; a longer sentence is cut with an
    /// ellipsis and is read whole in the line's tooltip, so no row grows a paragraph.
    pub(super) fn settings_hint_line(
        &self,
        selector: String,
        text: impl Into<SharedString>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let text = text.into();
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .min_w_0()
            .truncate()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .tooltip(components::tooltip(text.clone()))
            .child(text)
    }

    /// A notice said in a tone inside a settings group (ADR-9): the tone's icon and the
    /// words, with no box of its own, so a group never holds a card inside its card.
    ///
    /// `next`, when given, is the smaller line that says what to do about it.
    pub(super) fn settings_tone_line(
        &self,
        tone: Tone,
        selector: &'static str,
        text: impl Into<SharedString>,
        next: Option<&'static str>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .debug_selector(move || selector.to_owned())
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_none()
                    .pt(metrics.space(spacing::HAIRLINE))
                    .child(icons::icon(
                        components::tone_icon(tone),
                        metrics.small_icon_size(),
                        tone.text(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(text.into()),
                    )
                    .when_some(next, |column, next| {
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(next),
                        )
                    }),
            )
    }

    /// A [`Self::settings_tone_line`] as one row of a settings group, inset like the
    /// group's other rows.
    pub(super) fn settings_tone_row(
        &self,
        tone: Tone,
        selector: &'static str,
        text: impl Into<SharedString>,
        next: Option<&'static str>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::SNUG))
            .child(self.settings_tone_line(tone, selector, text, next))
    }

    /// A full-width stacked settings row: title and description on top, full-width control
    /// surface underneath (used for multi-option grids, font pickers, and compound controls).
    fn settings_stacked_row(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        control: impl IntoElement,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::SNUG))
            .debug_selector(move || format!("settings.row.{id}"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::HALF))
                    .when(!label.is_empty(), |column| {
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.body_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(label),
                        )
                    })
                    .when(!hint.is_empty(), |column| {
                        column
                            .child(self.settings_hint_line(format!("settings.row.{id}.hint"), hint))
                    }),
            )
            .child(div().flex().flex_col().w_full().min_w_0().child(control))
    }

    /// One settings row: the label and its sentence on the left, the control on the right.
    ///
    /// The row is at most as wide as the card. Its label keeps a floor, and the control is
    /// at most the row, so a control that does not fit beside the label moves under it and
    /// a control wider than the row wraps inside itself (R8).
    pub(super) fn settings_row(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        control: impl IntoElement,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::SNUG))
            .debug_selector(move || format!("settings.row.{id}"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(metrics.scale(ROW_LABEL_MIN_WIDTH))
                    .max_w_full()
                    .gap(metrics.space(spacing::HALF))
                    // A row whose page heading already names it has no label of its own;
                    // an empty line here pushed the hint below the control's centre.
                    .when(!label.is_empty(), |column| {
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.body_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(label),
                        )
                    })
                    .when(!hint.is_empty(), |column| {
                        column
                            .child(self.settings_hint_line(format!("settings.row.{id}.hint"), hint))
                    }),
            )
            .child(
                // No max width here: a percentage max is cyclic with the row and collapses
                // a text control to nothing. Each control caps itself instead.
                div().flex().flex_col().min_w_0().child(control),
            )
    }

    /// The shortcut page: the search, the scope filter, anything that needs an answer, and
    /// one row per action that matches (R16).
    ///
    /// The catalogue is the one source of truth: every row reads the binding in force from
    /// the keymap the menus, tooltips and the palette read, so a change here shows there
    /// without a second copy.
    fn settings_keys_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let platform = self.keymap.platform();
        let query = self.keys_search.read(cx).text().to_owned();
        let matches = self.key_rows_indexed_for(&query);
        let total = matches.len();

        let mut rows: Vec<Div> = Vec::with_capacity(6);
        // A saved set that two actions share a combination in is not applied halfway: the
        // defaults are in force and this line says which two actions collided, which is the
        // one place a conflict can really be read (R16).
        if let Some(problem) = &self.keymap_problem {
            let (selector, next) = match problem {
                keymap::Problem::Conflict { .. } => {
                    ("settings.keys.conflicts", ux.keys_conflict_next)
                }
                _ => ("settings.keys.banner", ux.keys_problem_hint),
            };
            rows.push(self.settings_keys_banner(
                selector,
                theme::Tone::Warning,
                problem.text(locale, platform),
                next,
            ));
        }
        if let Some(reason) = &self.keymap_save_error {
            rows.push(self.settings_keys_banner(
                "settings.keys.banner",
                theme::Tone::Danger,
                format!("{} {reason}", ux.keys_save_failed),
                ux.keys_save_failed_next,
            ));
        }
        rows.push(
            div()
                .flex()
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::TIGHT))
                .debug_selector(|| "settings.keys.search".to_owned())
                .child(self.keys_search.clone()),
        );
        rows.push(self.settings_keys_scope(cx));
        let selected = self.keys_selected.min(total.saturating_sub(1));
        let reserved_widths = [
            components::compact_label_reserved_width(ux.keys_change, metrics),
            components::compact_label_reserved_width(ux.keys_unbind, metrics),
            components::compact_label_reserved_width(ux.keys_reset, metrics),
        ];
        if total == 0 {
            rows.push(
                div()
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::SNUG))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.keys.empty".to_owned())
                    .child(ux.keys_no_match),
            );
        } else {
            let can_virtualize_rows =
                self.settings_virtualization_enabled() && self.settings_nav.search.is_none();
            let border = theme::swatch(palette::BORDER);
            if !can_virtualize_rows {
                let mut list = div().flex().flex_col().w_full().min_w_0();
                for (index, &(action_index, spec)) in matches.iter().enumerate() {
                    list = list.child(
                        self.settings_keys_row(
                            action_index,
                            spec,
                            index,
                            selected,
                            reserved_widths,
                            cx,
                        )
                        .when(index + 1 < total, |row| {
                            row.border_b_1().border_color(border)
                        }),
                    );
                }
                rows.push(list);
            } else {
                let keys_key = KeysVirtualKey {
                    viewport_width: self.viewport_width,
                    zoom: self.workspace.zoom(),
                    effective_density: self.workspace.effective_density(),
                    locale,
                    scope: self.settings_nav.scope,
                    query,
                    row_count: total,
                    custom_count: self.keymap.custom_count(),
                    warning_mask: self.keymap.shell_warning_mask(),
                };
                let fallback_height = metrics.scale(KEYS_ROW_DEFAULT_HEIGHT);
                let (hydrated, spacer_heights) = {
                    let mut state = self.settings_keys_virtual.borrow_mut();
                    state.sync_key(keys_key, fallback_height);

                    let area = self.settings_scroll.bounds();
                    let (start, end) = if area.size.height <= px(0.0) {
                        (0, total.min(16))
                    } else {
                        let offset_y = self.settings_scroll.offset().y;
                        let vis_top = -offset_y;
                        let vis_bottom = vis_top + area.size.height;
                        let rows_origin_y = state
                            .origin_y
                            .unwrap_or_else(|| metrics.scale(KEYS_ROWS_DEFAULT_ORIGIN));
                        let overscan = px(KEYS_ROW_OVERSCAN);
                        let rel_top = vis_top - rows_origin_y - overscan;
                        let rel_bottom = vis_bottom - rows_origin_y + overscan;
                        if rel_bottom < px(0.0) {
                            (0, total.min(2))
                        } else {
                            let target_top = rel_top.max(px(0.0));
                            let mut y = px(0.0);
                            let mut start = total;
                            let mut end = total;
                            for i in 0..total {
                                let h = state.row_height(i);
                                if start == total && y + h >= target_top {
                                    start = i;
                                }
                                if start != total && y > rel_bottom {
                                    end = i;
                                    break;
                                }
                                y += h;
                            }
                            if start >= total {
                                (total.saturating_sub(2), total)
                            } else {
                                (start, end.max(start + 1).min(total))
                            }
                        }
                    };

                    let mut hydrated: Vec<usize> = Vec::with_capacity(end - start + 1);
                    let keep_selected = !self.pointer_input || self.key_capture.is_some();
                    if keep_selected && selected < start {
                        hydrated.push(selected);
                    }
                    hydrated.extend(start..end);
                    if keep_selected && selected >= end && selected < total {
                        hydrated.push(selected);
                    }
                    #[cfg(test)]
                    {
                        state.last_hydrated_rows = hydrated.len();
                    }

                    let mut spacers: Vec<(usize, gpui::Pixels)> = Vec::new();
                    let mut cursor = 0usize;
                    for &row_idx in &hydrated {
                        if row_idx > cursor {
                            let mut h = px(0.0);
                            for i in cursor..row_idx {
                                h += state.row_height(i);
                            }
                            spacers.push((row_idx, h));
                        }
                        cursor = row_idx + 1;
                    }
                    if cursor < total {
                        let mut h = px(0.0);
                        for i in cursor..total {
                            h += state.row_height(i);
                        }
                        spacers.push((total, h));
                    }
                    (hydrated, spacers)
                };

                let mut list = div().flex().flex_col().w_full().min_w_0();
                let mut hydrated_meta: Vec<(usize, usize, bool)> =
                    Vec::with_capacity(hydrated.len());
                let mut child_pos = 0usize;
                let mut spacer_iter = spacer_heights.into_iter().peekable();
                for row_idx in hydrated {
                    if let Some(&(_, spacer_h)) =
                        spacer_iter.peek().filter(|(at, _)| *at == row_idx)
                    {
                        spacer_iter.next();
                        list = list.child(div().flex_none().w_full().min_w_0().h(spacer_h));
                        child_pos += 1;
                    }
                    let (action_index, spec) = matches[row_idx];
                    let has_warning = self
                        .keymap
                        .terminal_conflict_warning_at(action_index)
                        .is_some();
                    list = list.child(
                        self.settings_keys_row(
                            action_index,
                            spec,
                            row_idx,
                            selected,
                            reserved_widths,
                            cx,
                        )
                        .when(row_idx + 1 < total, |row| {
                            row.border_b_1().border_color(border)
                        }),
                    );
                    hydrated_meta.push((child_pos, row_idx, has_warning));
                    child_pos += 1;
                }
                if let Some((_, tail_h)) = spacer_iter.next() {
                    list = list.child(div().flex_none().w_full().min_w_0().h(tail_h));
                }

                let scroll = self.settings_scroll.clone();
                let virtual_state = self.settings_keys_virtual.clone();
                let pending_reveal = self.settings_pending_reveal.get();
                rows.push(
                    list.on_children_prepainted(move |children_bounds, _window, _cx| {
                        let scroll_bounds = scroll.bounds();
                        if scroll_bounds.size.height <= px(0.0) || children_bounds.is_empty() {
                            return;
                        }
                        let offset = scroll.offset();
                        let origin_y =
                            children_bounds[0].origin.y - scroll_bounds.origin.y - offset.y;
                        let mut state = virtual_state.borrow_mut();
                        state.origin_y = Some(origin_y);
                        let mut above_delta = px(0.0);
                        for &(child_idx, row_idx, has_warning) in &hydrated_meta {
                            if let Some(bounds) = children_bounds.get(child_idx)
                                && bounds.size.height > px(0.0)
                            {
                                let measured = bounds.size.height;
                                let prev = state.row_height(row_idx);
                                if !has_warning && !state.default_measured {
                                    state.default_height = measured;
                                    state.default_measured = true;
                                }
                                if let Some(slot) = state.heights.get_mut(row_idx) {
                                    *slot = Some(measured);
                                }
                                if bounds.bottom() < scroll_bounds.origin.y
                                    && (measured - prev).abs() > px(KEYS_ROW_REMEASURE_SLACK)
                                {
                                    above_delta += measured - prev;
                                }
                            }
                        }
                        if !pending_reveal && above_delta.abs() > px(KEYS_ROW_REMEASURE_SLACK) {
                            let max_y = scroll.max_offset().height;
                            let next_y = if max_y > px(0.0) {
                                (offset.y - above_delta).clamp(-max_y, px(0.0))
                            } else {
                                (offset.y - above_delta).min(px(0.0))
                            };
                            scroll.set_offset(gpui::point(offset.x, next_y));
                        }
                    }),
                );
            }
        }
        rows.push(self.settings_keys_footer(cx));

        self.settings_card("keys", rows)
            .debug_selector(|| "settings.keys".to_owned())
    }

    /// The scope filter of the shortcut page: where a combination has to be pressed for the
    /// action to answer.
    ///
    /// It narrows the list and changes no binding, so a person looking for a key the
    /// terminal owns does not have to read the window's own actions first.
    fn settings_keys_scope(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let chosen = self.settings_nav.scope;
        let mut options: Vec<(String, bool)> =
            vec![(ux.keys_scope_all.to_owned(), chosen.is_none())];
        for scope in keymap::Context::ALL {
            options.push((scope.label(locale).to_owned(), chosen == Some(scope)));
        }
        let mut track = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::TIGHT))
            .debug_selector(|| "settings.keys.scope".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.keys_scope_label),
            );
        for (index, (label, selected)) in options.into_iter().enumerate() {
            let selector = if index == 0 {
                "settings.keys.scope.all".to_owned()
            } else {
                format!(
                    "settings.keys.scope.{}",
                    keymap::Context::ALL[index - 1].id()
                )
            };
            let scope = (index > 0).then(|| keymap::Context::ALL[index - 1]);
            let reserved = components::segment_reserved_width(&label, metrics);
            track = track.child(
                components::segment(label, selected, metrics)
                    .min_w(reserved)
                    .max_w_full()
                    .flex_shrink()
                    .whitespace_normal()
                    .h(gpui::auto())
                    .min_h(metrics.compact_control_height())
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.settings_select_scope(scope, cx);
                    })),
            );
        }
        track
    }

    /// A tone-carrying line inside the shortcut card: why the saved keys were not applied,
    /// why a change could not be written, or which two actions share a combination.
    fn settings_keys_banner(
        &self,
        selector: &'static str,
        tone: theme::Tone,
        reason: String,
        next: &'static str,
    ) -> Div {
        self.settings_tone_row(tone, selector, reason, Some(next))
    }

    /// One action: its name, where the shortcut applies, the keys in force and the three
    /// ways to change them.
    ///
    /// The row the keyboard is on carries the focus ring, so the page can be worked without
    /// a pointer: the arrow keys move between rows and Enter opens the one under the ring.
    fn settings_keys_row(
        &self,
        action_index: usize,
        spec: &'static keymap::ActionSpec,
        index: usize,
        selected: usize,
        reserved_widths: [gpui::Pixels; 3],
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let labels = self.keymap.labels_at(action_index);
        let bound = !self.keymap.is_unbound_at(action_index);
        let default = self.keymap.is_default_at(action_index);
        let state = if !bound {
            ux.keys_unbound
        } else if default {
            ux.keys_default
        } else {
            ux.keys_changed
        };
        let action = spec.id;
        let selector = format!("settings.keys.row.{action}");
        let ringed = !self.pointer_input && index == selected;
        // The controls this row offers, in the order the keyboard steps through them: an
        // unbound action cannot be unbound again, and one at its default has nothing to
        // restore (R5).
        let controls = super::key_row_controls(bound, default);
        let cursor = self.keys_control.min(controls.len().saturating_sub(1));
        let focus = theme::swatch(palette::ACCENT);
        let focus_fill = theme::swatch(palette::SURFACE_SELECTED);

        let keys = if bound {
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .min_w_0()
                .gap(metrics.space(spacing::HAIRLINE))
                .children(labels.into_iter().enumerate().map(|(position, label)| {
                    let selector = format!("settings.keys.keycap.{action}.{position}");
                    let reserved = components::kbd_reserved_width(&label, metrics);
                    components::kbd(SharedString::from(label), metrics)
                        .min_w(reserved)
                        .max_w_full()
                        .flex_shrink()
                        .whitespace_normal()
                        .h(gpui::auto())
                        .min_h(metrics.scale(components::KBD_HEIGHT))
                        .debug_selector(move || selector.clone())
                }))
                .into_any_element()
        } else {
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(ux.keys_unbound)
                .into_any_element()
        };

        let shell_warning =
            self.keymap
                .terminal_conflict_warning_at(action_index)
                .map(|keystroke| {
                    copy::fill(
                        ux.keys_shell_conflict_warning,
                        &[(
                            "key",
                            &keymap::keystroke_label(keystroke, self.keymap.platform()),
                        )],
                    )
                });
        let warning_selector = format!("settings.keys.warning.{action}");

        div()
            .debug_selector(move || selector.clone())
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::TIGHT))
            .border_1()
            .border_color(if ringed {
                theme::swatch(palette::ACCENT)
            } else {
                theme::clear()
            })
            .rounded(metrics.radius_small())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(metrics.scale(KEYS_NAME_MIN_WIDTH))
                    .max_w_full()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(spec.name(locale)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(format!(
                                "{} - {state}",
                                spec.context.label(locale)
                            ))),
                    )
                    .when_some(shell_warning, |column, warning| {
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(theme::Tone::Warning.text())
                                .debug_selector(move || warning_selector.clone())
                                .child(SharedString::from(warning)),
                        )
                    }),
            )
            .child({
                // The keys and their controls wrap as a group of their own: when the name
                // column leaves no room on the line, the group takes the next line instead
                // of pushing its controls past the card's right edge (R8).
                let mut group = div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .min_w_0()
                    .max_w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(keys);
                for (position, control) in controls.iter().copied().enumerate() {
                    let (name, label, variant, reserved) = match control {
                        super::KeyRowControl::Change => (
                            "change",
                            ux.keys_change,
                            components::Variant::Secondary,
                            reserved_widths[0],
                        ),
                        super::KeyRowControl::Unbind => (
                            "unbind",
                            ux.keys_unbind,
                            components::Variant::Ghost,
                            reserved_widths[1],
                        ),
                        super::KeyRowControl::Reset => (
                            "reset",
                            ux.keys_reset,
                            components::Variant::Ghost,
                            reserved_widths[2],
                        ),
                    };
                    // The control the keyboard's cursor is on carries the accent ring, so
                    // the step between Change, Unbind and Restore is visible (R4).
                    let focused = ringed && position == cursor;
                    let selector = format!("settings.keys.{name}.{action}");
                    let button = components::compact_button(label, variant, metrics)
                        .min_w(reserved)
                        .max_w_full()
                        .flex_shrink()
                        .whitespace_normal()
                        .h(gpui::auto())
                        .min_h(metrics.compact_control_height())
                        .id(SharedString::from(selector.clone()))
                        .debug_selector({
                            let selector = selector.clone();
                            move || selector.clone()
                        })
                        .when(focused, |button| button.border_color(focus).bg(focus_fill))
                        .on_click(cx.listener(move |this, _event, _window, cx| match control {
                            super::KeyRowControl::Change => this.keys_capture_start(action, cx),
                            super::KeyRowControl::Unbind => this.keys_unbind(action, cx),
                            super::KeyRowControl::Reset => this.keys_reset(action, cx),
                        }));
                    group = group.child(button);
                }
                group
            })
    }

    /// The end of the shortcut card: how many actions differ from their defaults, and the
    /// one control that puts every one of them back.
    fn settings_keys_footer(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let count = self.keymap.custom_count();
        div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.keys.count".to_owned())
                    .child(SharedString::from(
                        ux.keys_custom_summary.replace("{}", &count.to_string()),
                    )),
            )
            .child(
                components::button_with_state(
                    ux.keys_reset_all,
                    components::Variant::Secondary,
                    if count > 0 {
                        components::ControlState::Resting
                    } else {
                        components::ControlState::Disabled
                    },
                    metrics,
                )
                .flex_none()
                .px(metrics.space(spacing::SNUG))
                .text_size(metrics.caption_size())
                .min_w(components::compact_label_reserved_width(
                    ux.keys_reset_all,
                    metrics,
                ))
                .max_w_full()
                .h(gpui::auto())
                .min_h(metrics.compact_control_height())
                .id("settings.keys.reset_all")
                .debug_selector(|| "settings.keys.reset_all".to_owned())
                .when(count > 0, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        this.keys_reset_all(cx);
                    }))
                }),
            )
    }
}

impl ShelluneView {
    /// Matching shortcut rows paired with their catalogue indices for O(1) binding lookups.
    fn key_rows_indexed_for(&self, query: &str) -> Vec<(usize, &'static keymap::ActionSpec)> {
        let scope = self.settings_nav.scope;
        self.keymap
            .matching_indexed(query, self.workspace.locale())
            .into_iter()
            .filter(|(_, spec)| match scope {
                Some(scope) => spec.context == scope,
                None => true,
            })
            .collect()
    }

    /// The shortcut rows the page lists: the catalogue narrowed by the search and by the
    /// scope filter, in catalogue order.
    ///
    /// The keyboard's row stepping and the drawn list come from this one function, so the
    /// ring can never sit on a row the page does not show.
    pub(super) fn key_rows(&self, cx: &App) -> Vec<&'static keymap::ActionSpec> {
        let query = self.keys_search.read(cx).text().to_owned();
        self.key_rows_indexed_for(&query)
            .into_iter()
            .map(|(_, spec)| spec)
            .collect()
    }

    /// Opens the Host Trust page in Settings (used by the Command Palette).
    pub(super) fn open_host_trust_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select(Destination::Settings, window, cx);
        let index = Category::Security
            .items()
            .iter()
            .position(|candidate| *candidate == Item::HostTrust)
            .unwrap_or(1);
        self.settings_select_item(Category::Security, index, cx);
    }

    /// Marks `KeysAndPassword` as the active settings item without forcing a scroll jump,
    /// used when the user interacts directly with the vault workbench inside Settings.
    pub(crate) fn settings_note_keys_item(&mut self) {
        let index = Category::Security
            .items()
            .iter()
            .position(|candidate| *candidate == Item::KeysAndPassword)
            .unwrap_or(0);
        self.settings_nav.category = Category::Security;
        self.settings_nav.set_item(Category::Security, index);
        self.settings_nav.nav_focus = false;
    }

    /// Opens one category, clearing any open font picker and resetting scroll to top (R13).
    pub(super) fn settings_select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if category != self.settings_nav.category
            && !self.request_ai_provider_editor_leave(
                super::ai::AiProviderLeaveIntent::SettingsCategory(category),
                cx,
            )
        {
            return;
        }
        self.workbench_left.close_overlay();
        self.security_reset_reveal();
        self.terminal_font_picker.close();
        let changed = category != self.settings_nav.category;
        self.settings_nav.nav_focus = false;
        self.settings_nav.category = category;
        self.settings_nav.highlighted_item = None;
        if changed {
            self.settings_item_offsets.borrow_mut().clear();
        }
        if category == Category::McpServer {
            self.mcp_hydrate_token();
        }
        self.settings_reveal(category);
        cx.notify();
    }

    /// Opens one item of one category, preserving an edited provider first.
    pub(super) fn settings_select_item(
        &mut self,
        category: Category,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if (category != self.settings_nav.category || index != self.settings_nav.item_of(category))
            && !self.request_ai_provider_editor_leave(
                super::ai::AiProviderLeaveIntent::SettingsItem(category, index),
                cx,
            )
        {
            return;
        }
        self.settings_select_item_now(category, index, cx);
    }

    /// Opens one item of one category and scrolls/highlights it accurately.
    fn settings_select_item_now(
        &mut self,
        category: Category,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.workbench_left.close_overlay();
        self.security_reset_reveal();
        self.terminal_font_picker.close();
        let changed = category != self.settings_nav.category;
        self.settings_nav.category = category;
        self.settings_nav.set_item(category, index);
        let target_item = self.settings_nav.current();
        self.settings_nav.highlighted_item = Some(target_item);
        if changed {
            self.settings_item_offsets.borrow_mut().clear();
        }
        if category == Category::McpServer || target_item == Item::McpServer {
            self.mcp_hydrate_token();
        }
        self.settings_nav.nav_focus = false;
        self.settings_reveal_item(category, target_item);
        self.keys_selected = 0;
        self.keys_control = 0;
        cx.notify();
    }

    /// Narrows the shortcut list to one scope, or to every scope again.
    fn settings_select_scope(&mut self, scope: Option<keymap::Context>, cx: &mut Context<Self>) {
        if self.settings_nav.scope != scope {
            self.settings_nav.scope = scope;
            self.keys_selected = 0;
            self.keys_control = 0;
            cx.notify();
        }
    }

    /// Moves the chosen category by one, wrapping.
    pub(super) fn settings_step_category(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.request_ai_provider_editor_leave(
            super::ai::AiProviderLeaveIntent::SettingsStepCategory(delta),
            cx,
        ) {
            return;
        }
        self.security_reset_reveal();
        self.terminal_font_picker.close();
        let all = Category::ALL;
        let at = all
            .iter()
            .position(|candidate| *candidate == self.settings_nav.category)
            .unwrap_or_default();
        self.settings_nav.category = all[crate::app::palette::step(at, delta, all.len())];
        self.settings_nav.highlighted_item = None;
        self.settings_item_offsets.borrow_mut().clear();
        if self.settings_nav.category == Category::McpServer {
            self.mcp_hydrate_token();
        }
        self.settings_reveal(self.settings_nav.category);
        cx.notify();
    }

    /// Moves the chosen item inside the current category, wrapping.
    pub(super) fn settings_step_item(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.request_ai_provider_editor_leave(
            super::ai::AiProviderLeaveIntent::SettingsStepItem(delta),
            cx,
        ) {
            return;
        }
        self.security_reset_reveal();
        let category = self.settings_nav.category;
        let count = category.items().len();
        let at = self.settings_nav.item_of(category);
        self.settings_nav
            .set_item(category, crate::app::palette::step(at, delta, count));
        let target = self.settings_nav.current();
        self.settings_nav.highlighted_item = Some(target);
        self.settings_reveal_item(category, target);
        cx.notify();
    }

    /// Whether any text input or combobox inside the Settings page currently owns keyboard focus (R8, R12).
    fn settings_input_focused(&self, allow_keys_search: bool, window: &Window, cx: &App) -> bool {
        let focused = |field: &gpui::Entity<crate::app::text_field::TextField>| {
            field.read(cx).focus_handle().is_focused(window)
        };
        (!allow_keys_search && focused(&self.keys_search))
            || self.terminal_font_picker.any_focused(window, cx)
            || focused(&self.terminal_scrollback_field)
            || focused(&self.external_editor_field)
            || focused(&self.history_bounds_min_field)
            || focused(&self.history_bounds_max_field)
            || self.ext_mcp.editor.as_ref().is_some_and(|editor| {
                focused(&editor.name)
                    || focused(&editor.command)
                    || focused(&editor.args)
                    || focused(&editor.cwd)
                    || focused(&editor.url)
                    || focused(&editor.timeout_secs)
                    || editor
                        .secret_rows
                        .iter()
                        .any(|row| focused(&row.key) || focused(&row.value))
            })
            || self.tool_policy_field_focused(window, cx)
            || focused(&self.connection_fields.interval)
            || focused(&self.connection_fields.misses)
            || focused(&self.connection_fields.timeout)
            || focused(&self.mcp.port_field)
            || self.sync.any_field_focused(window, cx)
            || self.security.any_field_focused(window, cx)
            || self
                .settings_nav
                .search
                .as_ref()
                .is_some_and(|search| search.field_focused(window, cx))
            || self.ai_provider_editor.as_ref().is_some_and(|editor| {
                focused(&editor.name)
                    || focused(&editor.base_url)
                    || focused(&editor.model)
                    || focused(&editor.api_key)
                    || focused(&editor.model_filter)
                    || focused(&editor.custom_model_input)
                    || focused(&editor.max_output_limit)
            })
            || self
                .ai_panel
                .settings_slash_cmd
                .as_ref()
                .is_some_and(focused)
            || self
                .ai_panel
                .settings_slash_title
                .as_ref()
                .is_some_and(focused)
            || [
                &self.ai_panel.settings_global_rule,
                &self.ai_panel.settings_host_rule_prompt,
                &self.ai_panel.settings_slash_prompt,
            ]
            .into_iter()
            .flatten()
            .any(|area| area.read(cx).focus_handle().is_focused(window))
            || self.shell_profile_form_focused(window, cx)
    }

    /// Gives the keyboard to one control of the page, the way a search result does:
    /// the control takes the handle when the page draws it.
    pub(super) fn focus_settings_control(
        &mut self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = match self.settings_target_focus(id) {
            Some(handle) => handle,
            None => {
                let handle = cx.focus_handle();
                self.settings_nav.control_focus = Some((id, handle.clone()));
                handle
            }
        };
        self.settings_nav.nav_focus = false;
        window.focus(&handle);
        cx.notify();
    }

    /// Keys the settings page reads before anything else does (R16).
    ///
    /// On the shortcut page the arrow keys choose a row and then one of its controls, and
    /// Enter runs the control the cursor is on, so a binding can be changed, unbound or
    /// restored with the keyboard alone. Everywhere else the same keys walk the two levels
    /// of the navigation: up and down a category, left and right an item of it. Modifier
    /// combinations are left to the action catalogue.
    pub(super) fn settings_page_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_ai_provider_editor_focus(window, cx);
        if self.key_capture.is_some() {
            return;
        }
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        // If focus entered any Settings text input (e.g. clicking keys_search after
        // walking categories with Escape/Up/Down), leave category-column mode so Up/Down
        // never jump categories away from the focused input (R8).
        let any_input_focused = self.settings_input_focused(false, window, cx);
        if any_input_focused && self.settings_nav.nav_focus {
            self.settings_nav.nav_focus = false;
            cx.notify();
        }
        // The default shell's own keys: Tab from its choice reaches the shell profiles,
        // and Escape closes an open profile form before it reaches the page (R6).
        if self.shell_profiles_page_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        // On the default shell's page, Tab gives the keyboard to the choice of shell,
        // from where it goes on to the shell profiles (R6).
        if !self.settings_nav.nav_focus
            && event.keystroke.key == "tab"
            && !modifiers.shift
            && self.settings_nav.current() == Item::DefaultShell
            && self
                .destination_focus(Destination::Settings)
                .is_focused(window)
        {
            self.focus_settings_control("settings.shell", window, cx);
            cx.stop_propagation();
            return;
        }
        // The category column has its own mode: every page, including the shortcut list,
        // can hand the keyboard back to it with Escape, and the arrows then walk both
        // levels instead of the page (R16).
        if self.settings_nav.nav_focus {
            match event.keystroke.key.as_str() {
                "up" => self.settings_step_category(-1, cx),
                "down" => self.settings_step_category(1, cx),
                "left" => self.settings_step_item(-1, cx),
                "right" => self.settings_step_item(1, cx),
                "enter" | "escape" => self.settings_nav.nav_focus = false,
                _ => return,
            }
            window.focus(self.destination_focus(Destination::Settings));
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" {
            if self.terminal_font_picker.is_open() {
                self.close_terminal_font_picker(Some(window), cx);
                cx.stop_propagation();
                return;
            }
            if self.settings_nav.shows_item(Item::KeysAndPassword) && self.security_close_detail(cx)
            {
                cx.stop_propagation();
                return;
            }
            self.settings_nav.nav_focus = true;
            window.focus(self.destination_focus(Destination::Settings));
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let on_shortcuts = self.settings_nav.category == Category::Keys;
        // Never steal focus or jump categories/rows while a Settings text input is focused (R8).
        if self.settings_input_focused(on_shortcuts, window, cx) {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => {
                if on_shortcuts {
                    self.step_key_row(1, cx);
                } else {
                    self.settings_step_category(1, cx);
                }
            }
            "up" => {
                if on_shortcuts {
                    self.step_key_row(-1, cx);
                } else {
                    self.settings_step_category(-1, cx);
                }
            }
            "right" => {
                if on_shortcuts {
                    self.step_key_control(1, cx);
                } else {
                    self.settings_step_item(1, cx);
                }
            }
            "left" => {
                if on_shortcuts {
                    self.step_key_control(-1, cx);
                } else {
                    self.settings_step_item(-1, cx);
                }
            }
            "enter" if on_shortcuts => self.run_key_row_control(cx),
            _ => return,
        }
        // Outside the shortcut page the arrows walk the navigation column, so the column
        // has the keyboard now and shows where it is with its ring (T9); Enter or Escape
        // hands the keyboard back to the page.
        if !on_shortcuts && event.keystroke.key != "enter" {
            self.settings_nav.nav_focus = true;
            cx.notify();
        }
        // Stepping into the page takes the keyboard off a field, so the following arrows
        // move the page instead of a caret.
        window.focus(self.destination_focus(Destination::Settings));
        cx.stop_propagation();
    }

    /// The actions the shortcut page lists now, as identifiers, for the capture scenarios
    /// and tests.
    #[cfg(any(test, feature = "ui-capture"))]
    #[must_use]
    pub fn settings_key_rows(&self, cx: &App) -> Vec<&'static str> {
        self.key_rows(cx).into_iter().map(|spec| spec.id).collect()
    }

    /// Whether the chosen navigation entry is drawn with the focus ring.
    #[cfg(test)]
    #[must_use]
    pub fn settings_nav_ringed_for_test(&self) -> bool {
        self.settings_nav_ringed()
    }

    /// Whether the category column has the keyboard, for the tests that walk it.
    #[cfg(test)]
    #[must_use]
    pub fn settings_nav_focused_for_test(&self) -> bool {
        self.settings_nav.nav_focus
    }

    /// Which page the settings show, as identifiers, for the capture scenarios and tests.
    #[cfg(any(test, feature = "ui-capture"))]
    #[must_use]
    pub fn settings_page_id(&self) -> (&'static str, &'static str) {
        let category = self.settings_nav.category;
        (
            category.id(),
            category.items()[self.settings_nav.item_of(category)].id(),
        )
    }

    /// Shows the category named `id` the way a press on its sidebar entry does, for tests
    /// that walk every page whatever the window's sidebar shows.
    #[cfg(test)]
    pub fn settings_select_category_for_test(&mut self, id: &str, cx: &mut Context<Self>) {
        let category = Category::ALL
            .into_iter()
            .find(|category| category.id() == id)
            .unwrap_or_else(|| panic!("no settings category {id}"));
        self.settings_select_category(category, cx);
    }

    /// Opens one settings page, for a capture (R2).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_page(&mut self, item: Item, cx: &mut Context<Self>) {
        let category = item.category();
        let index = category
            .items()
            .iter()
            .position(|candidate| *candidate == item)
            .unwrap_or_default();
        self.settings_nav.category = category;
        self.settings_nav.set_item(category, index);
        // The page is one scrolled column: the shot has to scroll to the page it
        // names, as a press in the navigation does, or it photographs the top of the
        // page under the name of another one.
        self.settings_reveal(category);
        cx.notify();
    }

    /// Opens one settings page with `item` chosen, scrolled to `top` (an item of the
    /// same category) rather than to the top of the category, for a capture whose
    /// subject sits further down a long category: `top` is the first item of the
    /// subject's card, so the card's heading is in the shot too (R2, R9).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_item(&mut self, item: Item, top: Item, cx: &mut Context<Self>) {
        let category = item.category();
        let index = category
            .items()
            .iter()
            .position(|candidate| *candidate == item)
            .unwrap_or_default();
        self.settings_nav.category = category;
        self.settings_nav.set_item(category, index);
        self.settings_reveal_item(category, top);
        cx.notify();
    }

    /// Checks the selected item's measured anchor against the settings viewport.
    /// Navigation selection alone does not prove that a capture shows its card.
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_item_visible(&self, item: Item) -> Result<(), String> {
        let viewport = self.settings_scroll.bounds();
        if viewport.size.height <= px(0.0) {
            return Err("the settings viewport has not been laid out".to_owned());
        }
        let content_y = self
            .settings_item_offsets
            .borrow()
            .get(&item)
            .copied()
            .ok_or_else(|| format!("the {} anchor has not been measured", item.id()))?;
        let item_y = viewport.origin.y + content_y + self.settings_scroll.offset().y;
        if item_y < viewport.origin.y || item_y >= viewport.bottom() {
            return Err(format!(
                "the {} card is outside the settings viewport (item y {:?}, viewport {:?})",
                item.id(),
                item_y,
                viewport
            ));
        }
        Ok(())
    }

    /// Types a query into the shortcut search, for a capture (R2).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.keys_search
            .update(cx, |field, cx| field.set_text(query, cx));
        cx.notify();
    }

    /// Opens the Terminal category scrolled to the installed-font pickers and opens the
    /// Primary monospace combobox, for a capture (R12).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_terminal_font_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_settings_item(Item::FontFamily, Item::FontFamily, cx);
        if self.terminal_font_picker.open_target != Some(TerminalFontPickerTarget::Primary) {
            self.open_terminal_font_picker(TerminalFontPickerTarget::Primary, window, cx);
        }
    }

    /// Whether the Terminal installed-font combobox is open, for capture readiness (R12).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_terminal_font_picker_open(&self) -> bool {
        self.terminal_font_picker.is_open()
    }

    /// Whether Settings is currently using the narrow single-row folded navigation bar (R13).
    #[cfg(feature = "ui-capture")]
    pub fn capture_settings_folded(&self) -> bool {
        self.settings_folded()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn r13_single_level_sidebar_and_narrow_bar_omit_expanded_sub_items(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        // Start narrow first so `settings.nav` has never been rendered before asserting its absence.
        cx.simulate_resize(size(px(720.), px(480.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.workspace.set_zoom(Zoom::Comfortable);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("settings.nav").is_none());
        assert!(cx.debug_bounds("settings.picker.category").is_some());
        assert!(cx.debug_bounds("settings.search.open").is_some());
        assert!(
            cx.debug_bounds("settings.picker.item").is_none(),
            "narrow Settings must not double-stack an item picker row"
        );

        // Resize to wide: sidebar shows all 10 single-level categories and zero 2-level sub-items.
        cx.simulate_resize(size(px(1120.), px(720.)));
        cx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_zoom(Zoom::Regular);
                cx.notify();
            });
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("settings.nav").is_some());
        assert!(cx.debug_bounds("settings.category.appearance").is_some());
        assert!(cx.debug_bounds("settings.category.terminal").is_some());
        assert!(cx.debug_bounds("settings.category.about").is_some());
        assert!(
            cx.debug_bounds("settings.item.theme").is_none(),
            "wide sidebar must not render expanded 2-level sub-item trees"
        );

        // Right pane renders only the active category (Appearance); other categories are absent.
        assert!(cx.debug_bounds("settings.section.appearance").is_some());
        assert!(cx.debug_bounds("settings.section.terminal").is_none());
        assert!(cx.debug_bounds("settings.section.connection").is_none());
        assert!(cx.debug_bounds("settings.section.about").is_none());

        click(cx, "settings.category.terminal");
        assert_eq!(
            cx.update(|_, app| view.read(app).settings_category_in_view_id()),
            "terminal"
        );
        assert!(cx.debug_bounds("settings.section.terminal").is_some());
        assert!(cx.debug_bounds("settings.section.connection").is_none());
        assert!(cx.debug_bounds("settings.section.about").is_none());
        assert!(cx.debug_bounds("settings.terminal.preview").is_some());
        // Decoupled sibling Font Ligatures row exists independently on the Terminal page.
        assert!(cx.debug_bounds("settings.page.font-ligatures").is_some());
        assert!(cx.debug_bounds("settings.terminal.ligatures").is_some());
    }

    #[gpui::test]
    async fn r12_terminal_font_picker_searches_selects_resets_and_escapes_cleanly(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(780.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.set_installed_fonts_for_test(vec![
                    "Arial".to_owned(),
                    "JetBrains Mono".to_owned(),
                    "Fira Code".to_owned(),
                    "PingFang SC".to_owned(),
                    "Noto Sans CJK SC".to_owned(),
                ]);
                v.select(Destination::Settings, window, cx);
                let font_idx = Category::Terminal
                    .items()
                    .iter()
                    .position(|item| *item == Item::FontFamily)
                    .unwrap();
                v.settings_select_item(Category::Terminal, font_idx, cx);
            });
        });
        cx.run_until_parked();

        // Open Primary monospace combobox and filter for "fira".
        click(cx, "settings.terminal.font.trigger");
        assert!(cx.debug_bounds("settings.terminal.font.picker").is_some());
        cx.simulate_input("fira");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.terminal_font_family.as_deref(), Some("Fira Code"));
            assert!(!v.terminal_font_picker.is_open());
            assert_eq!(
                v.settings_preview_font_for_test().family.as_ref(),
                "Fira Code"
            );
        });

        // Open CJK fallback combobox, filter "noto sc", select via keyboard Enter.
        click(cx, "settings.terminal.cjk_font.trigger");
        assert!(cx.debug_bounds("settings.terminal.font.picker").is_some());
        cx.simulate_input("noto sc");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(
                v.terminal_cjk_font_family.as_deref(),
                Some("Noto Sans CJK SC")
            );
            assert!(!v.terminal_font_picker.is_open());
        });

        // Custom uninstalled font fallback works and surfaces the missing-font warning banner.
        click(cx, "settings.terminal.font.trigger");
        cx.simulate_input("Berkeley Mono");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings.terminal.font.missing").is_some());

        // One-click reset returns Primary font to System default.
        click(cx, "settings.terminal.font.reset");
        cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.terminal_font_family, None);
        });

        // Layered Escape closes an open font picker without jumping to Settings nav mode.
        click(cx, "settings.terminal.font.trigger");
        assert!(cx.debug_bounds("settings.terminal.font.picker").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(!v.terminal_font_picker.is_open());
            assert!(!v.settings_nav_focused_for_test());
        });
    }

    #[gpui::test]
    async fn r13_search_focuses_scheme_and_line_height_and_category_shows_all_sibling_items(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(760.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        click(cx, "settings.category.workspace");
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.settings_nav.shows_item(Item::Modules));
            assert!(v.settings_nav.shows_item(Item::AiProviders));
            assert!(!v.settings_nav.shows_item(Item::McpServer));
        });
        click(cx, "settings.category.mcp-server");
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.settings_nav.shows_item(Item::McpServer));
            assert!(!v.settings_nav.shows_item(Item::AiProviders));
        });

        // Choosing Security after visiting HostTrust keeps `is_security_keys_surface_visible()` true.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                let trust_idx = Category::Security
                    .items()
                    .iter()
                    .position(|item| *item == Item::HostTrust)
                    .unwrap();
                v.settings_select_item(Category::Security, trust_idx, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.is_security_keys_surface_visible());
        });

        // Searching for a color scheme attaches focus to the active scheme tile and allows Right arrow stepping.
        click(cx, "settings.search.open");
        cx.simulate_input("Tokyo Night");
        cx.run_until_parked();
        click(cx, "settings.search.result.scheme");
        let before_scheme = cx.update(|window, app| {
            let v = view.read(app);
            assert!(
                v.settings_target_focus("settings.scheme")
                    .unwrap()
                    .is_focused(window),
                "active scheme tile must own focus after jumping from search"
            );
            v.terminal_scheme()
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        let after_scheme = cx.update(|_, app| view.read(app).terminal_scheme());
        assert_ne!(after_scheme, before_scheme);

        // Searching for line height attaches focus to the stepper and allows Right arrow stepping.
        click(cx, "settings.search.open");
        cx.simulate_input("line height");
        cx.run_until_parked();
        click(cx, "settings.search.result.line-height");
        let before_lh = cx.update(|window, app| {
            let v = view.read(app);
            assert!(
                v.settings_target_focus("settings.line_height.more")
                    .unwrap()
                    .is_focused(window)
            );
            v.terminal_line_height
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        let after_lh = cx.update(|_, app| view.read(app).terminal_line_height);
        assert!(after_lh > before_lh);
    }

    #[gpui::test]
    async fn settings_virtualization_hydrates_keys_terminal_and_font_picker(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(760.)));
        let fonts: Vec<String> = (0..120).map(|i| format!("Test Font {i:03}")).collect();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.set_settings_virtualize_for_test(true);
                v.set_installed_fonts_for_test(fonts);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        // 1) Keys category virtualizes off-screen shortcut rows and hydrates on scroll.
        click(cx, "settings.category.keys");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings.keys.search").is_some());
        assert!(
            cx.debug_bounds("settings.keys.row.nav.local").is_some(),
            "top shortcut rows hydrate when Keys opens"
        );
        assert!(
            cx.debug_bounds("settings.keys.row.terminal.font_reset")
                .is_none(),
            "far-below shortcut rows stay virtualized at the top of Keys"
        );
        let (hydrated_top, total_rows) = cx.update(|_, app| {
            let v = view.read(app);
            (
                v.settings_keys_hydrated_rows_for_test(),
                v.settings_key_rows(app).len(),
            )
        });
        assert!(
            hydrated_top > 0 && hydrated_top < total_rows / 2,
            "Keys row virtualization should hydrate only the visible window ({hydrated_top}/{total_rows})"
        );

        let center = cx.debug_bounds("settings.scroll").unwrap().center();
        for _ in 0..15 {
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(center.x, center.y),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-420.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            if cx
                .debug_bounds("settings.keys.row.terminal.font_reset")
                .is_some()
            {
                break;
            }
        }
        assert!(
            cx.debug_bounds("settings.keys.row.terminal.font_reset")
                .is_some(),
            "scrolling down Keys hydrates bottom shortcut rows"
        );
        let hydrated_bottom =
            cx.update(|_, app| view.read(app).settings_keys_hydrated_rows_for_test());
        assert!(
            hydrated_bottom > 0 && hydrated_bottom < total_rows / 2,
            "scrolling down Keys must keep only the visible slice hydrated ({hydrated_bottom}/{total_rows})"
        );

        // 2) Terminal category virtualizes off-screen blocks and hydrates on scroll.
        click(cx, "settings.category.terminal");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings.terminal.preview").is_some());
        assert!(cx.debug_bounds("settings.scheme.0").is_some());

        let center = cx.debug_bounds("settings.scroll").unwrap().center();
        for _ in 0..10 {
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(center.x, center.y),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-360.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            if cx
                .debug_bounds("settings.terminal.group.0.placeholder")
                .is_some()
                && cx.debug_bounds("settings.card.default-shell").is_some()
            {
                break;
            }
        }
        assert!(
            cx.debug_bounds("settings.terminal.group.0.placeholder")
                .is_some(),
            "off-screen Terminal scheme gallery collapses to a measured placeholder while scrolled down"
        );
        assert!(
            cx.debug_bounds("settings.card.default-shell").is_some(),
            "lower Terminal Behavior block hydrates when scrolled into view"
        );
        let hydrated_down =
            cx.update(|_, app| view.read(app).settings_terminal_hydrated_blocks_for_test());
        assert!(
            hydrated_down > 0 && hydrated_down < 4,
            "scrolled Terminal section should virtualize off-screen blocks ({hydrated_down}/4)"
        );

        for _ in 0..10 {
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(center.x, center.y),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(360.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            if cx
                .debug_bounds("settings.terminal.group.3.placeholder")
                .is_some()
            {
                break;
            }
        }
        assert!(
            cx.debug_bounds("settings.terminal.group.3.placeholder")
                .is_some(),
            "scrolling back up Terminal collapses the far-below Behavior group"
        );

        // 3) Installed font picker virtualizes a large 120-font catalog.
        cx.update(|_window, app| {
            view.update(app, |v, cx| {
                let font_idx = Category::Terminal
                    .items()
                    .iter()
                    .position(|item| *item == Item::FontFamily)
                    .unwrap();
                v.settings_select_item(Category::Terminal, font_idx, cx);
            });
        });
        cx.run_until_parked();
        click(cx, "settings.terminal.font.trigger");
        assert!(cx.debug_bounds("settings.terminal.font.picker").is_some());
        let hydrated =
            cx.update(|_, app| view.read(app).settings_font_picker_hydrated_rows_for_test());
        assert!(
            hydrated > 0 && hydrated < 30,
            "installed font picker must virtualize a 120-font catalog instead of rendering all rows ({hydrated})"
        );
        assert!(
            cx.debug_bounds("settings.terminal.font.option.119")
                .is_none(),
            "bottom font option stays virtualized while scrolled to the top of the picker"
        );
    }

    #[test]
    fn wide_screen_settings_containers_expand_smoothly_without_wasting_gutters() {
        let regular = Metrics::with_density(Zoom::Regular, EffectiveDensity::Regular);
        let (page_1280, sec_1280) = settings_container_widths(1280.0, regular);
        let (page_1600, sec_1600) = settings_container_widths(1600.0, regular);
        let (page_1920, sec_1920) = settings_container_widths(1920.0, regular);
        let (page_2560, sec_2560) = settings_container_widths(2560.0, regular);

        assert_eq!(page_1280, px(PAGE_MAX_WIDTH));
        assert_eq!(sec_1280, px(SECTIONS_MAX_WIDTH));
        assert!(
            page_1600 > page_1280 && sec_1600 > sec_1280,
            "1600px viewport must expand Settings containers beyond 1080/780: {page_1600:?}, {sec_1600:?}"
        );
        assert!(
            page_1920 > page_1600 && sec_1920 > sec_1600,
            "1920px viewport must expand smoothly past 1600px"
        );
        assert!(
            page_2560 >= page_1920 && sec_2560 >= sec_1920,
            "2560px viewport must remain >= 1920px within upper reading cap"
        );
        assert!(page_2560 <= px(PAGE_WIDE_MAX_WIDTH));
        assert!(sec_2560 <= px(SECTIONS_WIDE_MAX_WIDTH));
    }

    #[gpui::test]
    async fn settings_density_and_terminal_padding_controls_decouple_from_text_scale(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.use_saved_preferences_for_test(&shellune_storage::Preferences::default(), cx);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        // Auto at 1440x900 resolves to Regular at 100% text scale.
        let regular_metrics = cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.workspace.ui_density(), UiDensity::Auto);
            assert_eq!(v.workspace.effective_density(), EffectiveDensity::Regular);
            v.metrics()
        });
        assert!(cx.debug_bounds("settings.row.ui-density").is_some());
        assert!(cx.debug_bounds("settings.density.1").is_some());
        assert!(cx.debug_bounds("settings.row.text-size").is_some());

        // Resizing to 1920x1080 on a HiDPI window adapts Auto to Comfortable,
        // and narrowing to 720x480 adapts Auto to Compact.
        cx.simulate_resize(size(px(1920.), px(1080.)));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).workspace.effective_density()),
            EffectiveDensity::Comfortable
        );
        cx.simulate_resize(size(px(720.), px(480.)));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).workspace.effective_density()),
            EffectiveDensity::Compact
        );

        // Return to 1440x900 and explicitly click Compact density (index 1) while keeping text scale at 100%.
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        click(cx, "settings.density.1");
        cx.run_until_parked();
        let compact_metrics = cx.update(|_, app| {
            let v = view.read(app);
            assert_eq!(v.workspace.ui_density(), UiDensity::Compact);
            assert_eq!(v.workspace.effective_density(), EffectiveDensity::Compact);
            assert_eq!(v.workspace.zoom(), Zoom::Regular);
            v.metrics()
        });
        assert_eq!(
            compact_metrics.body_size(),
            regular_metrics.body_size(),
            "Compact density must not shrink body text size"
        );
        assert!(compact_metrics.header_height() < regular_metrics.header_height());
        assert!(compact_metrics.list_row_height() < regular_metrics.list_row_height());
        assert!(compact_metrics.control_height() < regular_metrics.control_height());
        assert!(compact_metrics.space(spacing::BASE) < regular_metrics.space(spacing::BASE));

        // Switch to Terminal category and verify Terminal Padding control & refresh button.
        click(cx, "settings.category.terminal");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings.row.terminal-padding").is_some());
        assert!(cx.debug_bounds("settings.terminal.padding.0").is_some());
        click(cx, "settings.terminal.padding.0");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).terminal_padding_for_test()),
            terminal::TerminalPadding::Compact
        );
        click(cx, "settings.terminal.padding.2");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).terminal_padding_for_test()),
            terminal::TerminalPadding::Relaxed
        );
    }
}
