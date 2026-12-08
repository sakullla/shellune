//! The settings page: two levels of navigation on the left, and the one page being
//! edited on the right (R7, R16).
//!
//! A category is a group a person would name out loud - appearance, terminal,
//! connection, background notices, shortcuts, data, about - and an item is one of the
//! settings inside it. Only the chosen item is drawn, so the shortcut catalogue can no
//! longer push every other setting below the fold, and the search, the bindings in
//! force and their conflicts are the first thing the shortcut page shows.
//!
//! A window too narrow for two columns folds the navigation into two pickers above the
//! page and keeps navigating from there; nothing is clipped (R8).

use gpui::prelude::*;
use gpui::{App, Context, Div, FontWeight, SharedString, Stateful, Window, div, px};

use super::ShelluneView;
use crate::app::components;
use crate::app::copy::{self, Locale};
use crate::app::hosts::{ConnectionField, connection_problem_text};
use crate::app::icons::Icon;
use crate::app::keymap;
use crate::app::nav::Destination;
use crate::app::terminal;
use crate::app::text_field::TabStop;
use crate::app::theme::{self, Motion, Zoom, palette, radius, spacing};
use crate::app::workspace::{AttentionKind, NotifyKind};

mod search;
use search::SettingsSearch;

/// Width below which the navigation column and the page no longer fit side by side, in
/// logical pixels before the text scale is applied (R8).
const TWO_COLUMN_WIDTH: f32 = 780.0;

/// Width of the navigation column, in logical pixels before the text scale.
const NAV_WIDTH: f32 = 200.0;

/// The widest the column of settings sections grows, before the text scale: a line of
/// settings is read as one row, and a row much wider than this puts the control too far
/// from its label.
const SECTIONS_MAX_WIDTH: f32 = 680.0;

/// The widest the whole page grows - the navigation, the gap and the sections - so a
/// wide window centres it instead of stretching it.
const PAGE_MAX_WIDTH: f32 = 980.0;

/// The least width of a settings row's label column before the control moves under it.
const ROW_LABEL_MIN_WIDTH: f32 = 200.0;

/// The least width of a shortcut row's name column before its keys move under it.
const KEYS_NAME_MIN_WIDTH: f32 = 180.0;

/// The widest the hosts file path is drawn before it ends in an ellipsis.
const PATH_MAX_WIDTH: f32 = 360.0;

/// The width of the font size between its two buttons ("14 px").
const FONT_VALUE_WIDTH: f32 = 44.0;

/// What the terminal preview shows of a face's ligatures (R9).
const LIGATURE_SAMPLE: &str = "-> != => ===";

/// The width of one number of the connection page.
const NUMBER_FIELD_WIDTH: f32 = 84.0;

/// The widest a refusal under a number of the connection page is drawn.
const NUMBER_PROBLEM_WIDTH: f32 = 220.0;

/// How far past the visible part of the settings a section is still laid out, so a
/// short scroll never shows an empty gap before it is drawn.
const SECTION_OVERSCAN: f32 = 320.0;

/// The corner of the cursor in the terminal preview.
const PREVIEW_CURSOR_RADIUS: f32 = 1.0;

/// The width of a beam and the height of an underline cursor in the terminal preview.
const PREVIEW_CURSOR_STROKE: f32 = 2.0;

/// The room between the selected text of the terminal preview and the cursor after it.
const PREVIEW_CURSOR_GAP: f32 = 2.0;

/// The room either side of the selected text in the terminal preview.
const PREVIEW_SELECTION_PADDING: f32 = 3.0;

/// The corner of the selected text in the terminal preview.
const PREVIEW_SELECTION_RADIUS: f32 = 2.0;

/// The height of the sample strip of a terminal colour scheme.
const SCHEME_SWATCH_HEIGHT: f32 = 26.0;

/// The text size of the prompt mark in a scheme's sample and of its dark or light tag.
const SCHEME_TAG_TEXT: f32 = 10.0;

/// One colour dot in a scheme's sample.
const SCHEME_DOT_SIZE: f32 = 6.0;

/// The room between the colour dots in a scheme's sample.
const SCHEME_DOT_GAP: f32 = 3.0;

/// The narrowest a scheme tile is drawn in the compact row.
const SCHEME_TILE_COMPACT_MIN_WIDTH: f32 = 132.0;

/// The narrowest a scheme tile is drawn in the full row.
const SCHEME_TILE_MIN_WIDTH: f32 = 142.0;

/// The width of a scheme tile in the full row.
const SCHEME_TILE_WIDTH: f32 = 152.0;

/// The narrowest a column of the terminal font picker is drawn.
const FONT_COLUMN_MIN_WIDTH: f32 = 220.0;

/// One first-level group of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Category {
    /// Theme, language, text size and motion.
    Appearance,
    /// Colours, font size and the shell the + button opens.
    Terminal,
    /// The policy every connection is dialled with.
    Connection,
    /// The keys and passwords of the vault, and (later) its trust and lock
    /// pages (R1, ADR-7).
    Security,
    /// The two background reminders.
    Notices,
    /// The action catalogue and the keys in force.
    Keys,
    /// Where the hosts are saved, the SSH import, and the backup export and import.
    Data,
    /// WebDAV sync: the server, automatic sync and the status (R7, R8).
    Sync,
    /// Workspace modules (R1 toggles) and built-in AI model providers (R5).
    Workspace,
    /// Name, tagline and version, and the updates (R2, R3).
    About,
}

/// One settings item: the page the navigation opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    Theme,
    Language,
    TextSize,
    Motion,
    OsIcons,
    Scheme,
    FontFamily,
    FontSize,
    LineHeight,
    Cursor,
    Scrollback,
    Clipboard,
    DefaultShell,
    Highlight,
    /// The global triggers (R3).
    Triggers,
    Policy,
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
    McpServer,
    Version,
    Update,
}

/// The items of every category, in the order the navigation lists them.
const APPEARANCE: [Item; 5] = [
    Item::Theme,
    Item::Language,
    Item::TextSize,
    Item::Motion,
    Item::OsIcons,
];
const TERMINAL: [Item; 9] = [
    Item::Scheme,
    Item::FontSize,
    Item::FontFamily,
    Item::LineHeight,
    Item::Cursor,
    Item::Scrollback,
    Item::Clipboard,
    Item::Highlight,
    Item::DefaultShell,
];
const CONNECTION: [Item; 2] = [Item::Policy, Item::Triggers];
const SECURITY: [Item; 3] = [Item::KeysAndPassword, Item::HostTrust, Item::Lock];
const NOTICES: [Item; 3] = [Item::BellNotice, Item::FinishedNotice, Item::DesktopNotify];
const KEYS: [Item; 1] = [Item::Shortcuts];
const DATA: [Item; 4] = [
    Item::HostsFile,
    Item::Import,
    Item::ExportBackup,
    Item::ImportBackup,
];
const SYNC: [Item; 1] = [Item::Sync];
const WORKSPACE: [Item; 3] = [Item::Modules, Item::AiProviders, Item::McpServer];
const ABOUT: [Item; 2] = [Item::Version, Item::Update];

impl Category {
    /// Every category, in the order the navigation lists them.
    pub(super) const ALL: [Self; 10] = [
        Self::Appearance,
        Self::Terminal,
        Self::Connection,
        Self::Security,
        Self::Notices,
        Self::Keys,
        Self::Data,
        Self::Sync,
        Self::Workspace,
        Self::About,
    ];

    /// Stable identifier, used by the navigation selectors and the capture scenarios.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Terminal => "terminal",
            Self::Connection => "connection",
            Self::Security => "security",
            Self::Notices => "notices",
            Self::Keys => "keys",
            Self::Data => "data",
            Self::Sync => "sync",
            Self::Workspace => "workspace",
            Self::About => "about",
        }
    }

    /// The icon the navigation draws beside the category's name (ADR-7).
    pub(super) fn icon(self) -> Icon {
        match self {
            Self::Appearance => Icon::Sun,
            Self::Terminal => Icon::Terminal,
            Self::Connection => Icon::Plug,
            Self::Security => Icon::Lock,
            Self::Notices => Icon::Clock,
            Self::Keys => Icon::Key,
            Self::Data => Icon::Folder,
            Self::Sync => Icon::Refresh,
            Self::Workspace => Icon::Layers,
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

    /// The category's items, in the order the navigation lists them.
    pub(super) fn items(self) -> &'static [Item] {
        match self {
            Self::Appearance => &APPEARANCE,
            Self::Terminal => &TERMINAL,
            Self::Connection => &CONNECTION,
            Self::Security => &SECURITY,
            Self::Notices => &NOTICES,
            Self::Keys => &KEYS,
            Self::Data => &DATA,
            Self::Sync => &SYNC,
            Self::Workspace => &WORKSPACE,
            Self::About => &ABOUT,
        }
    }

    /// The category's name in one language.
    pub(super) fn label(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::Appearance => ux.settings_appearance,
            Self::Terminal => ux.settings_terminal,
            Self::Connection => ux.settings_connection,
            Self::Security => copy::security_for(locale).settings_category,
            Self::Notices => ux.settings_notices,
            Self::Keys => ux.settings_keys,
            Self::Data => ux.settings_data,
            Self::Sync => copy::sync_for(locale).settings_title,
            Self::Workspace => copy::ai_for(locale).settings_category,
            Self::About => copy::update_for(locale).settings_title,
        }
    }
}

impl Item {
    /// The category this item belongs to.
    pub(super) fn category(self) -> Category {
        match self {
            Self::Theme | Self::Language | Self::TextSize | Self::Motion | Self::OsIcons => {
                Category::Appearance
            }
            Self::Scheme
            | Self::FontFamily
            | Self::FontSize
            | Self::LineHeight
            | Self::Cursor
            | Self::Scrollback
            | Self::Clipboard
            | Self::DefaultShell
            | Self::Highlight => Category::Terminal,
            Self::Policy | Self::Triggers => Category::Connection,
            Self::KeysAndPassword | Self::HostTrust | Self::Lock => Category::Security,
            Self::BellNotice | Self::FinishedNotice | Self::DesktopNotify => Category::Notices,
            Self::Shortcuts => Category::Keys,
            Self::HostsFile | Self::Import | Self::ExportBackup | Self::ImportBackup => {
                Category::Data
            }
            Self::Sync => Category::Sync,
            Self::Modules | Self::AiProviders | Self::McpServer => Category::Workspace,
            Self::Version | Self::Update => Category::About,
        }
    }

    /// Whether the item is a page of several rows with a block of its own, rather than
    /// one row of its category's shared card.
    pub(super) fn own_page(self) -> bool {
        matches!(
            self,
            Self::Shortcuts
                | Self::Policy
                | Self::Sync
                | Self::Modules
                | Self::AiProviders
                | Self::McpServer
                | Self::Update
                | Self::KeysAndPassword
                | Self::HostTrust
                | Self::Lock
                | Self::Triggers
        )
    }

    /// Stable identifier, used by the page and card selectors.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Language => "language",
            Self::TextSize => "text-size",
            Self::Motion => "motion",
            Self::OsIcons => "os-icons",
            Self::Scheme => "scheme",
            Self::FontFamily => "font-family",
            Self::FontSize => "font-size",
            Self::LineHeight => "line-height",
            Self::Cursor => "cursor",
            Self::Scrollback => "scrollback",
            Self::Clipboard => "clipboard",
            Self::DefaultShell => "default-shell",
            Self::Highlight => "highlight",
            Self::Triggers => "triggers",
            Self::Policy => "policy",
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
            Self::McpServer => "mcp-server",
            Self::Version => "version",
            Self::Update => "update",
        }
    }

    /// The item's name in one language.
    pub(super) fn label(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::Theme => ux.settings_theme,
            Self::Language => ux.settings_language,
            Self::TextSize => ux.settings_text_size,
            Self::Motion => ux.settings_motion,
            Self::OsIcons => ux.settings_os_icons,
            Self::Scheme => ux.settings_scheme,
            Self::FontFamily => ux.settings_terminal_font,
            Self::FontSize => ux.settings_font_size,
            Self::LineHeight => ux.settings_line_height,
            Self::Cursor => ux.settings_cursor,
            Self::Scrollback => ux.settings_scrollback,
            Self::Clipboard => ux.settings_clipboard,
            Self::DefaultShell => ux.settings_default_shell,
            Self::Highlight => ux.settings_highlight,
            Self::Triggers => copy::automation_for(locale).triggers_title,
            Self::Policy => ux.settings_connection_policy,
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
            Self::AiProviders => copy::ai_for(locale).settings_providers,
            Self::McpServer => copy::mcp_for(locale).settings_item,
            Self::Version => ux.settings_version,
            Self::Update => copy::update_for(locale).page_title,
        }
    }

    /// The sentence under the item's name, when it has one.
    pub(super) fn hint(self, locale: Locale) -> &'static str {
        let ux = copy::ux_for(locale);
        match self {
            Self::Theme => ux.settings_theme_hint,
            Self::Language => ux.settings_language_hint,
            Self::TextSize => ux.settings_text_size_hint,
            Self::Motion => ux.settings_motion_hint,
            Self::OsIcons => ux.settings_os_icons_hint,
            Self::Scheme => ux.settings_scheme_hint,
            Self::FontFamily => ux.settings_terminal_font_hint,
            Self::FontSize => ux.settings_font_size_hint,
            Self::LineHeight => ux.settings_line_height_hint,
            Self::Cursor => ux.settings_cursor_hint,
            Self::Scrollback => ux.settings_scrollback_hint,
            Self::Clipboard => ux.settings_clipboard_hint,
            Self::DefaultShell => ux.settings_default_shell_hint,
            Self::Highlight => ux.settings_highlight_hint,
            Self::Triggers => copy::automation_for(locale).triggers_hint_global,
            Self::Policy => ux.settings_connection_hint,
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
            Self::McpServer => copy::mcp_for(locale).settings_item_hint,
            Self::Version => "",
            Self::Update => copy::update_for(locale).page_hint,
        }
    }
}

/// Where the settings page is: the category, the item inside it, and the shortcut page's
/// scope filter.
///
/// One item index per category is kept, so going back to a category shows the setting the
/// user was on rather than its first one again (R16). The scope filter belongs to the
/// page rather than to the keymap: it narrows what is listed and changes no binding.
pub(super) struct SettingsNav {
    search: Option<SettingsSearch>,
    control_focus: Option<(&'static str, gpui::FocusHandle)>,
    consume_search_enter_release: bool,
    category: Category,
    item: [usize; Category::ALL.len()],
    scope: Option<keymap::Context>,
    /// Whether the category column has the keyboard.
    ///
    /// The shortcut page uses the arrows for its rows, so without this the categories were
    /// a keyboard dead end: Escape hands the keyboard to the column, the arrows walk it,
    /// and Enter opens the page the cursor is on (R16, R8).
    nav_focus: bool,
    /// The folded item picker's horizontal scroll: the row never wraps, so a narrow
    /// window scrolls it instead of growing it under the page (R1).
    item_scroll: gpui::ScrollHandle,
    /// The category, item and window width the item picker last brought the chosen
    /// item into view for, so the reveal happens once per change and a reader's own
    /// scroll is left alone.
    item_revealed: std::rc::Rc<std::cell::Cell<Option<(Category, usize, gpui::Pixels)>>>,
}

impl SettingsNav {
    /// The page a fresh window opens on: the appearance category, its first item.
    pub(super) fn new() -> Self {
        Self {
            search: None,
            control_focus: None,
            consume_search_enter_release: false,
            category: Category::Appearance,
            item: [0; Category::ALL.len()],
            scope: None,
            nav_focus: false,
            item_scroll: gpui::ScrollHandle::new(),
            item_revealed: std::rc::Rc::new(std::cell::Cell::new(None)),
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
    }

    /// The item the category is on.
    fn item_of(&self, category: Category) -> usize {
        self.item[category.index()].min(category.items().len().saturating_sub(1))
    }

    /// Remembers an item of one category.
    fn set_item(&mut self, category: Category, index: usize) {
        self.item[category.index()] = index.min(category.items().len().saturating_sub(1));
    }

    /// The item the page shows.
    pub(super) fn current(&self) -> Item {
        self.category.items()[self.item_of(self.category)]
    }

    /// Leaves category-column keyboard mode when focus enters an inner page control.
    pub(super) fn clear_nav_focus(&mut self) {
        self.nav_focus = false;
    }
}

impl ShelluneView {
    /// Whether the navigation has to fold into pickers above the page.
    ///
    /// The two columns need their own room at the text size in force; below it the page
    /// would either squeeze its labels or push the controls past the window (R8).
    fn settings_folded(&self) -> bool {
        self.viewport_width < self.metrics().scale(TWO_COLUMN_WIDTH)
    }

    /// The settings page: the navigation, then the one item it opens.
    pub(super) fn settings_page(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let folded = self.settings_folded();
        // Until the reader scrolls, the category they chose stays at the top: the
        // reveal is asked again on every frame, so a page whose sections above settle to
        // their final height a frame later (wrapped hints, measured segments) still shows
        // the chosen category's heading instead of a line under it.
        if self.settings_pending_reveal.get() {
            self.apply_settings_reveal();
        }
        // Compute the visible category once per frame and thread it into the navigation
        // and every section instead of scanning all categories 12 times per scroll tick.
        let in_view = self.settings_category_in_view();

        // Every category on one page that scrolls: settings are read the way a person
        // reads a document, top to bottom, and the navigation is a table of contents -
        // a press scrolls to a category, and scrolling moves the mark in the
        // navigation. Only the sections scroll; the navigation stays where it is.
        let mut sections = div()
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
                // GPUI's overflow_y_scroll already notifies the view whenever the offset
                // actually moves; only force an extra notify when releasing a pending
                // navigation reveal so scrolling at the page ends stays idle.
                if this.settings_pending_reveal.replace(false) {
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_w(metrics.scale(SECTIONS_MAX_WIDTH))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .gap(metrics.scale(spacing::LOOSE + spacing::BASE))
            .pt(metrics.scale(spacing::LOOSE))
            .pr(metrics.scale(spacing::HAIRLINE));
        let layout_sig = (
            self.viewport_width,
            self.workspace.zoom(),
            self.workspace.locale(),
        );
        let layout_changed =
            self.settings_layout_signature.replace(Some(layout_sig)) != Some(layout_sig);
        let can_virtualize = !layout_changed
            && !self.settings_pending_reveal.get()
            && self.settings_nav.search.is_none()
            && self.settings_virtualization_enabled();
        for (index, category) in Category::ALL.iter().copied().enumerate() {
            if can_virtualize
                && let Some(height) =
                    self.settings_offscreen_placeholder_height(index, category, in_view, cx)
            {
                let selector = format!("settings.section.{}", category.id());
                sections = sections.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .h(height)
                        .debug_selector(move || selector.clone()),
                );
            } else {
                sections = sections.child(self.settings_section(category, in_view, cx));
            }
        }
        // Room after the last section, so a press on any category - the last ones too -
        // can bring its heading to the top instead of stopping at the end of the page.
        sections = sections.child(
            div()
                .flex_none()
                .h(self.viewport_height * 0.6)
                .debug_selector(|| "settings.tail".to_owned()),
        );

        let body = if folded {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(
                    div()
                        .flex_none()
                        .pt(metrics.scale(spacing::LOOSE))
                        .pb(metrics.scale(spacing::TIGHT))
                        .border_b_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .child(self.settings_pickers(cx)),
                )
                .child(sections)
        } else {
            div()
                .flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .gap(metrics.scale(spacing::LOOSE))
                .child(
                    div()
                        .flex_none()
                        .pt(metrics.scale(spacing::LOOSE))
                        .child(self.settings_navigation(in_view, cx)),
                )
                .child(sections)
        };
        // The sections scroll as one page; the bar sits on the page's own right edge
        // so it reads as the page's, not the window's.
        let body = body.child(crate::app::scrollbar::bar(
            "settings.scrollbar",
            self.settings_scroll.clone(),
        ));
        let page = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .max_w(metrics.scale(PAGE_MAX_WIDTH))
            .mx_auto()
            .px(metrics.scale(spacing::LOOSE))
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
            // Any press on the page - the scrollbar's thumb too - hands the scroll back to
            // the reader; a press on a category sets the reveal again on its click.
            .capture_any_mouse_down(cx.listener(|this, _event, _window, _cx| {
                this.settings_pending_reveal.set(false);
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

    /// Whether off-screen settings category virtualization is active on this frame.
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

    /// Enables or disables off-screen settings category virtualization in GPUI tests.
    #[cfg(test)]
    pub fn set_settings_virtualize_for_test(&mut self, enabled: bool) {
        self.settings_virtualize_in_test = enabled;
    }

    /// Returns a measured placeholder height when `category` is far outside the visible
    /// scroll viewport and carries no active editor/dialog, skipping hundreds of off-screen
    /// DOM nodes, text shapes, and hitboxes per scroll frame without altering scroll height.
    fn settings_offscreen_placeholder_height(
        &self,
        index: usize,
        category: Category,
        in_view: Category,
        cx: &App,
    ) -> Option<gpui::Pixels> {
        if category == in_view {
            return None;
        }
        let has_active_state = match category {
            Category::Keys => {
                self.key_capture.is_some() || !self.keys_search.read(cx).text().is_empty()
            }
            Category::Security => self.security_dialog_open(),
            Category::Workspace => self.ai_provider_editor.is_some(),
            _ => false,
        };
        if has_active_state {
            return None;
        }
        let area = self.settings_scroll.bounds();
        if area.size.height <= px(0.0) {
            return None;
        }
        let bounds = self.settings_scroll.bounds_for_item(index)?;
        if bounds.size.height <= px(0.0) {
            return None;
        }
        let offset_y = self.settings_scroll.offset().y;
        let vis_top = bounds.origin.y + offset_y;
        let vis_bottom = vis_top + bounds.size.height;
        let overscan = px(SECTION_OVERSCAN);
        let offscreen = vis_bottom < area.origin.y - overscan
            || vis_top > area.origin.y + area.size.height + overscan;
        offscreen.then_some(bounds.size.height)
    }

    /// The category the reader is in: the last section whose heading has passed the top
    /// of the scrolled area, or the last one once the page is scrolled to its end.
    ///
    /// Before the first layout there are no bounds, and the category chosen in the
    /// navigation is the answer.
    pub(super) fn settings_category_in_view(&self) -> Category {
        let handle = &self.settings_scroll;
        let area = handle.bounds();
        // A press in the navigation scrolls on the next layout; until the reader scrolls
        // the page themselves, the category they chose is the one they are in.
        if self.settings_pending_reveal.get() || area.size.height <= px(0.0) {
            return self.settings_nav.category;
        }
        // The section at the top of the scrolled area is the one being read: the first
        // whose end is still below the top edge. The handle keeps where each section was
        // laid out before scrolling; the offset (negative as the page moves up) says
        // where it is now.
        let top = area.origin.y + self.metrics().scale(spacing::LOOSE);
        let offset = handle.offset().y;
        for (index, category) in Category::ALL.iter().enumerate() {
            match handle.bounds_for_item(index) {
                Some(bounds) if bounds.origin.y + bounds.size.height + offset > top => {
                    return *category;
                }
                Some(_) => {}
                None => return self.settings_nav.category,
            }
        }
        Category::ALL[Category::ALL.len() - 1]
    }

    /// The id of the category the page is scrolled to, for the tests.
    #[cfg(test)]
    pub fn settings_category_in_view_id(&self) -> &'static str {
        self.settings_category_in_view().id()
    }

    /// Scrolls the page so a category's heading is at the top.
    pub(super) fn settings_reveal(&self, category: Category) {
        self.settings_pending_reveal.set(true);
        self.settings_pending_reveal_item.set(None);
        self.settings_scroll.scroll_to_top_of_item(category.index());
    }

    /// Scrolls the page so a specific item within `category` is brought into view.
    pub(super) fn settings_reveal_item(&self, category: Category, item: Item) {
        self.settings_pending_reveal.set(true);
        if category.items().first().copied() == Some(item) {
            self.settings_pending_reveal_item.set(None);
            self.settings_scroll.scroll_to_top_of_item(category.index());
        } else {
            self.settings_pending_reveal_item.set(Some(item));
            self.apply_settings_reveal();
        }
    }

    /// Applies the pending category or item reveal to `settings_scroll`.
    fn apply_settings_reveal(&self) {
        if let Some(item) = self.settings_pending_reveal_item.get() {
            let content_y = self.settings_item_offsets.borrow().get(&item).copied();
            if let Some(y) = content_y {
                let pad = self.metrics().scale(spacing::LOOSE);
                let target = (y - pad).max(px(0.0));
                self.settings_scroll
                    .set_offset(gpui::point(px(0.0), -target));
                return;
            }
        }
        self.settings_scroll
            .scroll_to_top_of_item(self.settings_nav.category.index());
    }

    /// Zero-height absolutely-positioned anchor that records an item's content-space Y
    /// position inside `settings.scroll` without contributing flex layout gaps.
    fn settings_item_anchor(&self, item: Item) -> gpui::AnyElement {
        let scroll = self.settings_scroll.clone();
        let offsets = self.settings_item_offsets.clone();
        gpui::canvas(
            move |bounds, _window, _cx| {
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

    /// One category of the page: its title, then each of its settings under its own
    /// small heading and card.
    fn settings_section(
        &self,
        category: Category,
        active_in_view: Category,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let in_view = active_in_view == category;
        let shown = self.settings_nav.current();
        let mut section = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::BASE))
            .debug_selector({
                let selector = format!("settings.section.{}", category.id());
                move || selector.clone()
            })
            // An element keeps one debug selector, the last one set, so the two names a
            // title can have are on two boxes of the same size: the chosen category's
            // title in view used to lose "header.title" to "settings.crumb".
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(in_view, |title| {
                        title.debug_selector(|| "settings.crumb".to_owned())
                    })
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(metrics.heading_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .when(category == shown.category(), |title| {
                                title.debug_selector(|| "header.title".to_owned())
                            })
                            .child(category.label(locale)),
                    ),
            );
        if category == Category::Terminal {
            section = section
                .child(self.settings_terminal_preview())
                .child(self.settings_terminal_groups(shown, cx));
            return section;
        }
        // The settings that are one control each share one card, one labelled row per
        // setting, like a system settings panel: a category reads as one block instead
        // of a heading and a card for every switch. The pages with lists of their own
        // (shortcuts, connection policy) keep their own block under it.
        let simple: Vec<Item> = category
            .items()
            .iter()
            .copied()
            .filter(|item| !item.own_page())
            .collect();
        if !simple.is_empty() {
            let count = simple.len();
            // The shared card: surface, hairline edge, the card radius and the low
            // elevation. Its rows carry their own padding and separators.
            let mut card = components::card(metrics)
                .w_full()
                .p(px(0.0))
                .gap(px(0.0))
                .debug_selector({
                    let selector = format!("settings.group.{}", category.id());
                    move || selector.clone()
                });
            for (index, item) in simple.into_iter().enumerate() {
                let chosen = item == shown;
                let page = format!("settings.page.{}", item.id());
                let card_id = format!("settings.card.{}", item.id());
                card = card.child(
                    div()
                        .relative()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || page.clone())
                        .when(index + 1 < count, |row| {
                            row.border_b_1()
                                .border_color(theme::swatch(palette::BORDER))
                        })
                        .child(self.settings_item_anchor(item))
                        // The chosen setting carries the accent edge, so the place the
                        // navigation points at is found on the page as well.
                        .child(
                            components::accent_mark(chosen, metrics)
                                .h_auto()
                                .my(metrics.scale(spacing::SNUG)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || card_id.clone())
                                .child(self.settings_item_row(item, cx)),
                        ),
                );
            }
            section = section.child(card);
        }
        for item in category.items() {
            let item = *item;
            if !item.own_page() {
                continue;
            }
            let chosen = item == shown;
            let selector = format!("settings.page.{}", item.id());
            // A category of one page named like the category needs no second heading.
            let named = !Self::single_named_item(category, locale);
            let hint = if item.own_page() {
                item.hint(locale)
            } else {
                ""
            };
            section = section.child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(move || selector.clone())
                    .child(self.settings_item_anchor(item))
                    .when(named, |block| {
                        block.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(components::accent_mark(chosen, metrics))
                                .child(
                                    div()
                                        .text_size(metrics.body_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(if chosen {
                                            palette::TEXT_PRIMARY
                                        } else {
                                            palette::TEXT_SECONDARY
                                        }))
                                        .child(item.label(locale)),
                                ),
                        )
                    })
                    .when(!hint.is_empty(), |block| {
                        block.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.label_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "settings.intro".to_owned())
                                .child(hint),
                        )
                    })
                    .child(self.settings_item_body(item, cx)),
            );
        }
        section
    }

    /// The navigation column: every category, with the items of the chosen one under it.
    ///
    /// It is a quiet column of [`components::nav_item`]s beside the page, like the
    /// sidebar of the host list (ADR-7): each category has its icon, the chosen one the
    /// selected fill, the accent bar and the medium weight, and its pages are listed under
    /// it, indented to its words.
    fn settings_navigation(&self, in_view: Category, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ringed = self.settings_nav_ringed();
        let mut column = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(NAV_WIDTH))
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "settings.nav".to_owned())
            .child(self.settings_search_button(cx));
        // The mark follows what is on screen, so scrolling the page moves it.
        for category in Category::ALL {
            let chosen = category == in_view;
            let selector = format!("settings.category.{}", category.id());
            // With its pages listed under it, an open category hands the fill, the bar
            // and the ring to its chosen page, so one mark says where the page is.
            let expanded = chosen && !Self::single_named_item(category, locale);
            column = column.child(
                components::nav_item(
                    Some(category.icon()),
                    category.label(locale),
                    chosen && !expanded,
                    chosen && ringed && !expanded,
                    metrics,
                )
                .when(expanded, |row| {
                    row.text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .font_weight(FontWeight::MEDIUM)
                })
                .id(SharedString::from(selector.clone()))
                .debug_selector({
                    let selector = selector.clone();
                    move || selector.clone()
                })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.remember_ai_provider_editor_focus(_window, cx);
                    this.settings_select_category(category, cx);
                })),
            );
            // A category whose only page carries its own name would put the same label
            // twice in a row; the chosen category already says where the page is (R16).
            if expanded {
                for (index, item) in category.items().iter().enumerate() {
                    column = column.child(self.settings_nav_item(category, index, *item, cx));
                }
            }
        }
        if self.settings_nav.nav_focus {
            column = column.child(self.settings_nav_hint());
        }
        column
    }

    /// The keys that work while the category column has the keyboard.
    fn settings_nav_hint(&self) -> Div {
        let metrics = self.metrics();
        div()
            .mt(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::SNUG))
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(|| "settings.nav.hint".to_owned())
            .child(copy::ux().settings_nav_hint)
    }

    /// One item under its category: the chosen one carries a bar and a fill, so the state
    /// is not colour alone (R8).
    fn settings_nav_item(
        &self,
        category: Category,
        index: usize,
        item: Item,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let picked = index == self.settings_nav.item_of(category);
        let ringed = self.settings_nav_ringed();
        let selector = format!("settings.item.{}", item.id());
        components::nav_item(None, item.label(locale), picked, picked && ringed, metrics)
            .id(SharedString::from(selector.clone()))
            .debug_selector({
                let selector = selector.clone();
                move || selector.clone()
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.remember_ai_provider_editor_focus(_window, cx);
                this.settings_select_item(category, index, cx);
            }))
    }

    /// Whether the chosen navigation entry draws the focus ring.
    ///
    /// The chosen entry always says so with the selected fill and the accent bar, like
    /// the host list's sidebar (ADR-7); the ring is the keyboard's alone and is drawn
    /// only while the column itself holds the keyboard: after Escape, or once the arrows
    /// walk it (T9), until Enter hands the keyboard back to the page.
    fn settings_nav_ringed(&self) -> bool {
        self.settings_nav.nav_focus
    }

    /// Whether a category has one page, named exactly like the category.
    ///
    /// Such a page is reached by its category: drawing a sub-item with the same words
    /// only repeats the label (R16).
    fn single_named_item(category: Category, locale: Locale) -> bool {
        matches!(category.items(), [only] if only.label(locale) == category.label(locale))
    }

    /// The folded navigation: a category picker and the item picker of the category it
    /// chose, both above the page (R8).
    fn settings_pickers(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let category = self.settings_nav.category;
        let mut categories = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.picker.category".to_owned())
            .child(self.settings_search_button(cx));
        for candidate in Category::ALL {
            let selector = format!("settings.category.{}", candidate.id());
            let reserved = components::segment_reserved_width(candidate.label(locale), metrics);
            categories = categories.child(
                components::segment(candidate.label(locale), candidate == category, metrics)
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
                        this.settings_select_category(candidate, cx);
                    })),
            );
        }
        // The item row is one line that scrolls sideways when it is wider than the
        // window. A wrapping row was measured one line tall by the header in the real
        // window font while it painted two, and the page covered the chosen item (R1).
        // The chosen item is brought into view whenever it, its category or the
        // window width changes. The ask is made once the row is laid out at the new
        // width, and the row scrolls on the frame after; a reader's own scroll in
        // between is left alone.
        let picked_index = self.settings_nav.item_of(category);
        let reveal = (category, picked_index, self.viewport_width);
        let revealed = self.settings_nav.item_revealed.clone();
        let item_scroll = self.settings_nav.item_scroll.clone();
        let reveal_chosen = gpui::canvas(
            move |_bounds, window, _cx| {
                if revealed.get() != Some(reveal) {
                    revealed.set(Some(reveal));
                    item_scroll.scroll_to_item(picked_index);
                    // The row scrolls when it lays out again; a refresh asked for
                    // while drawing is dropped, so the next frame asks for it.
                    window.on_next_frame(|window, _cx| window.refresh());
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .size_0();
        let mut items = div()
            .id("settings.picker.item")
            .track_scroll(&self.settings_nav.item_scroll)
            .flex()
            .flex_nowrap()
            .items_center()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "settings.picker.item".to_owned());
        for (index, item) in category.items().iter().enumerate() {
            let picked = index == picked_index;
            let selector = format!("settings.item.{}", item.id());
            let reserved = components::segment_reserved_width(item.label(locale), metrics);
            items = items.child(
                components::segment(item.label(locale), picked, metrics)
                    .min_w(reserved)
                    .flex_none()
                    .whitespace_nowrap()
                    .min_h(metrics.compact_control_height())
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.remember_ai_provider_editor_focus(_window, cx);
                        this.settings_select_item(category, index, cx);
                    })),
            );
        }
        let items = div()
            .relative()
            .w_full()
            .min_w_0()
            .child(items.child(reveal_chosen))
            .child(crate::app::scrollbar::horizontal_bar(
                "settings.picker.item.hbar",
                self.settings_nav.item_scroll.clone(),
            ));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(categories)
            .when(!Self::single_named_item(category, locale), |column| {
                column.child(items)
            })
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
            // The global triggers: a list of their own (R3).
            Item::Triggers => self.triggers_section(super::automation::Scope::Global, cx),
            Item::KeysAndPassword => self.security_page(cx),
            Item::HostTrust => self.trust_page(cx),
            Item::Lock => self.biometrics_page(cx),
            Item::Sync => self.sync_settings_page(cx),
            Item::Modules => self.settings_modules_page(cx),
            Item::AiProviders => self.settings_ai_providers_page(cx),
            Item::McpServer => self.settings_mcp_server_page(cx),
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
            Item::Theme => self.settings_row(
                "theme",
                label,
                ux.settings_theme_hint,
                self.settings_theme_control(cx),
            ),
            Item::Language => self.settings_row(
                "language",
                label,
                ux.settings_language_hint,
                self.settings_language_control(cx),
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
            Item::Highlight => self.settings_row(
                "highlight",
                label,
                ux.settings_highlight_hint,
                div().child(self.switch_control(
                    "settings.highlight",
                    self.highlight_output(),
                    cx,
                    |view, on, cx| view.set_highlight_output(on, cx),
                )),
            ),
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
            Item::DesktopNotify => self.settings_row(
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
            | Item::Triggers
            | Item::KeysAndPassword
            | Item::HostTrust
            | Item::Lock
            | Item::Sync
            | Item::Modules
            | Item::AiProviders
            | Item::McpServer
            | Item::Update
            | Item::HostsFile
            | Item::Version => div().flex().flex_col(),
        }
    }

    /// R1 independent module switches (Runbook Notes, Built-in AI Assistant, and Local MCP Server).
    fn settings_modules_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let mcp_strings = copy::mcp_for(self.workspace.locale());
        let mut card = components::card(metrics)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.card.modules".to_owned())
            .child(self.settings_row(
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
            .child(self.settings_row(
                "module-ai",
                strings.module_ai_label,
                strings.module_ai_hint,
                div().child(self.switch_control(
                    "settings.module.ai",
                    self.ai_enabled(),
                    cx,
                    |view, on, cx| view.set_ai_enabled(on, cx),
                )),
            ))
            .child(self.settings_row(
                "module-mcp",
                mcp_strings.module_label,
                mcp_strings.module_hint,
                div().child(self.switch_control(
                    "settings.module.mcp",
                    self.mcp_enabled(),
                    cx,
                    |view, on, cx| view.set_mcp_enabled(on, cx),
                )),
            ));
        if let Some(error) = self.mcp_visible_error() {
            card = card.child(
                div()
                    .w_full()
                    .rounded(metrics.scale(radius::SMALL))
                    .bg(theme::Tone::Danger.chip_background())
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .p(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::Tone::Danger.text())
                    .debug_selector(|| "settings.module.mcp.error".to_owned())
                    .child(SharedString::from(error)),
            );
        }
        card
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

    /// Live miniature terminal preview reflecting the current palette, font, size, line
    /// height, and cursor shape so terminal settings changes are immediately legible.
    fn settings_terminal_preview(&self) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let strings = self.strings();
        let scheme = self.terminal_scheme();
        let app_appearance = theme::appearance();
        let pal = scheme.palette(app_appearance);
        let resolved = self.settings_preview_resolved_font();
        let preview_font = resolved.to_gpui_font();
        let font_size = self.workspace.local_font_size();
        let preview_font_px = font_size.clamp(11.0, 20.0);
        let line_height_px = (preview_font_px * self.terminal_line_height).round();
        let scheme_label = match scheme {
            crate::app::theme::TerminalScheme::FollowApp => ux.settings_scheme_app,
            crate::app::theme::TerminalScheme::Dark => strings.theme_dark,
            crate::app::theme::TerminalScheme::Light => strings.theme_light,
            other => other.theme_name().unwrap_or(strings.theme_dark),
        };
        let meta = format!(
            "{} · {:.0} px · {:.2}×",
            resolved.primary, font_size, self.terminal_line_height
        );

        let bg = gpui::rgb(pal.background);
        let fg = gpui::rgb(pal.foreground);
        let green = gpui::rgb(pal.ansi[2]);
        let yellow = gpui::rgb(pal.ansi[3]);
        let blue = gpui::rgb(pal.ansi[4]);
        let cyan = gpui::rgb(pal.ansi[6]);
        let red = gpui::rgb(pal.ansi[1]);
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

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CARD))
            .overflow_hidden()
            .debug_selector(|| "settings.terminal.preview".to_owned())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::TIGHT))
                    .bg(theme::swatch(palette::CHROME))
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(ux.settings_terminal_preview_label),
                            )
                            .child(
                                div()
                                    .px(metrics.scale(spacing::TIGHT))
                                    .py(px(components::HAIRLINE_WIDTH))
                                    .rounded(px(radius::SMALL))
                                    .bg(theme::swatch(palette::ACCENT_TINT))
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                                    .child(SharedString::from(scheme_label)),
                            ),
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
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::SNUG))
                    .bg(bg)
                    // The face, its fallbacks and its ligature features are the ones a
                    // terminal is drawn in, so the preview shows what a pane will (R9).
                    .font(preview_font)
                    .text_size(px(preview_font_px))
                    .line_height(px(line_height_px))
                    .text_color(fg)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .child(div().text_color(green).child("deploy@prod"))
                            .child(div().text_color(muted).child(":"))
                            .child(div().text_color(blue).child("~/shellune"))
                            .child(div().text_color(fg).child(" $ git status -sb")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .child(div().text_color(yellow).child(" M "))
                            .child(div().text_color(fg).child("src/app/terminal.rs  "))
                            .child(div().text_color(green).child("+42"))
                            .child(div().text_color(muted).child(" / "))
                            .child(div().text_color(red).child("-8")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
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
                    // One run, so a face with ligatures joins these when they are on.
                    .child(
                        div()
                            .text_color(muted)
                            .debug_selector(|| "settings.terminal.preview.ligatures".to_owned())
                            .child(LIGATURE_SAMPLE),
                    ),
            )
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

    /// Whether the ligature switch has the keyboard, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn terminal_ligatures_focused_for_test(&self, window: &Window) -> bool {
        self.terminal_ligatures_focus.is_focused(window)
    }

    /// The keyboard stops of the typography card, in drawn order: the primary font,
    /// the CJK fallback and the ligature switch. Tab and Shift+Tab walk them as one
    /// ring from any of the three (R9).
    pub(super) fn terminal_typography_tab_stops(&self) -> Vec<TabStop> {
        vec![
            TabStop::Field(self.terminal_font_field.clone()),
            TabStop::Field(self.terminal_cjk_font_field.clone()),
            TabStop::Control(self.terminal_ligatures_focus.clone()),
        ]
    }

    /// The font ligature switch with its label and what it does (R9).
    ///
    /// It is a keyboard stop of the typography card: Tab reaches it from the font
    /// fields, Enter and Space switch it, and it carries the focus ring while it has
    /// the keyboard.
    fn settings_terminal_ligatures_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let on = self.terminal_ligatures;
        let ring = theme::swatch(palette::FOCUS_RING);
        let switch = components::labelled_switch(
            on,
            if on { ux.notice_on } else { ux.notice_off },
            "settings.terminal.ligatures",
            metrics,
        )
        .id("settings.terminal.ligatures")
        .debug_selector(|| "settings.terminal.ligatures".to_owned())
        .px(metrics.scale(spacing::HAIRLINE))
        .rounded(px(radius::SMALL))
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
            // Enter and Space were answered on key down; their key-up click is not a
            // second press.
            if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                return;
            }
            view.set_terminal_ligatures(!view.terminal_ligatures, cx);
        }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::SNUG))
            .w_full()
            .min_w_0()
            .debug_selector(|| "settings.terminal.ligatures.row".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_ligatures),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.settings_terminal_ligatures_hint),
                    ),
            )
            .child(switch)
    }

    /// Renders the Terminal category as four focused, clearly titled setting cards while
    /// preserving every per-item scroll anchor, focus accent mark, and debug selector.
    fn settings_terminal_groups(&self, shown: Item, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let groups: [(&'static str, &[Item]); 4] = [
            (ux.settings_terminal_group_appearance, &[Item::Scheme]),
            (
                ux.settings_terminal_group_typography,
                &[Item::FontSize, Item::FontFamily, Item::LineHeight],
            ),
            (
                ux.settings_terminal_group_cursor_buffer,
                &[Item::Cursor, Item::Scrollback],
            ),
            (
                ux.settings_terminal_group_behavior,
                &[Item::Clipboard, Item::Highlight, Item::DefaultShell],
            ),
        ];

        let mut stack = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::BASE))
            .debug_selector(|| "settings.group.terminal".to_owned());

        for (heading, items) in groups {
            let count = items.len();
            let mut card = components::card(metrics).w_full().p(px(0.0)).gap(px(0.0));
            for (index, &item) in items.iter().enumerate() {
                let chosen = item == shown;
                let page = format!("settings.page.{}", item.id());
                let card_id = format!("settings.card.{}", item.id());
                card = card.child(
                    div()
                        .relative()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || page.clone())
                        .when(index + 1 < count, |row| {
                            row.border_b_1()
                                .border_color(theme::swatch(palette::BORDER))
                        })
                        .child(self.settings_item_anchor(item))
                        .child(
                            components::accent_mark(chosen, metrics)
                                .h_auto()
                                .my(metrics.scale(spacing::SNUG)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || card_id.clone())
                                .child(self.settings_item_row(item, cx)),
                        ),
                );
            }
            stack = stack.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .px(metrics.scale(spacing::HAIRLINE))
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(heading),
                    )
                    .child(card),
            );
        }

        stack
    }

    /// The terminal's own palette: visual swatch cards grouped into base modes and built-in
    /// themes so every scheme's dark/light polarity and ANSI mood are legible at a glance (R7).
    fn settings_scheme_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let strings = self.strings();
        let current = self.terminal_scheme();
        let app_appearance = theme::appearance();
        let hover = theme::swatch(palette::SURFACE_HOVER);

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
                    .rounded(px(radius::SMALL))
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
                                    .text_color(gpui::rgb(dark_pal.ansi[2]))
                                    .child(">_"),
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
                                    .text_color(gpui::rgb(light_pal.ansi[4]))
                                    .child(">_"),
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
                let mut dot_row = div().flex().items_center().gap(px(SCHEME_DOT_GAP));
                for color in dots {
                    dot_row = dot_row.child(
                        div()
                            .size(px(SCHEME_DOT_SIZE))
                            .rounded_full()
                            .bg(gpui::rgb(color)),
                    );
                }
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(metrics.scale(SCHEME_SWATCH_HEIGHT))
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(gpui::rgb(pal.background))
                    .child(
                        div()
                            .text_size(px(SCHEME_TAG_TEXT))
                            .font_family(terminal::monospace_family())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(pal.foreground))
                            .child(">_"),
                    )
                    .child(dot_row)
            };

            let mut tile = div()
                .id(SharedString::from(selector.clone()))
                .debug_selector({
                    let selector = selector.clone();
                    move || selector.clone()
                })
                .when_some(self.settings_target_focus(&selector), |button, focus| {
                    button.track_focus(&focus).focus(super::files_focus_ring)
                })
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
                .gap(metrics.scale(spacing::HAIRLINE))
                .p(metrics.scale(spacing::TIGHT))
                .rounded(px(radius::SMALL))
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
                .when(!active, |tile| tile.hover(move |style| style.bg(hover)))
                .on_click(cx.listener(move |view, _event, _window, cx| {
                    view.set_terminal_scheme(candidate, cx);
                }))
                .child(swatch)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .w_full()
                        .min_w_0()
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
                        )
                        .when(!compact_base, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .text_size(px(SCHEME_TAG_TEXT))
                                    .text_color(theme::swatch(if active {
                                        palette::ACCENT_ON_TINT
                                    } else {
                                        palette::TEXT_MUTED
                                    }))
                                    .child(SharedString::from(polarity)),
                            )
                        }),
                );

            if active {
                tile = tile.shadow_xs();
            }
            tile
        };

        let mut base_row = div()
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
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
            .gap(metrics.scale(spacing::TIGHT));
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
            .gap(metrics.scale(spacing::SNUG))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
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
                    .gap(metrics.scale(spacing::HAIRLINE))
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

    /// Custom terminal monospace / Nerd Font and CJK fallback configuration with missing-font
    /// warning and bordered clickable preset chips (R7).
    fn settings_terminal_font_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let resolved = self.settings_preview_resolved_font();
        let current_primary = self.terminal_font_family.as_deref().unwrap_or("");

        let mut presets = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "settings.terminal.font.presets".to_owned());
        for (idx, preset) in terminal::TERMINAL_FONT_PRESETS.iter().enumerate() {
            let active = current_primary.eq_ignore_ascii_case(preset);
            let name = (*preset).to_owned();
            presets = presets.child(
                div()
                    .id(SharedString::from(format!(
                        "settings.terminal.font.preset.{idx}"
                    )))
                    .debug_selector(move || format!("settings.terminal.font.preset.{idx}"))
                    .flex()
                    .items_center()
                    .px(metrics.scale(spacing::SNUG))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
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
                    .when(!active, |chip| chip.hover(move |style| style.bg(hover)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_terminal_font_family(Some(name.clone()), cx);
                    }))
                    .child(*preset),
            );
        }

        let mut primary_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics.scale(FONT_COLUMN_MIN_WIDTH))
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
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
                    .child(self.terminal_font_field.clone()),
            );

        if resolved.primary_missing
            && let Some(requested) = self.terminal_font_family.as_deref()
        {
            let msg = copy::fill(
                ux.settings_terminal_font_missing,
                &[("font", requested), ("fallback", &resolved.primary)],
            );
            primary_col = primary_col.child(
                components::banner(theme::Tone::Warning, metrics)
                    .debug_selector(|| "settings.terminal.font.missing".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(msg)),
            );
        }

        let mut cjk_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics.scale(FONT_COLUMN_MIN_WIDTH))
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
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
                    .child(self.terminal_cjk_font_field.clone()),
            );

        if resolved.cjk_missing
            && let Some(requested) = self.terminal_cjk_font_family.as_deref()
        {
            let msg = copy::fill(ux.settings_terminal_cjk_missing, &[("font", requested)]);
            cjk_col = cjk_col.child(
                components::banner(theme::Tone::Warning, metrics)
                    .debug_selector(|| "settings.terminal.cjk_font.missing".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(msg)),
            );
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::SNUG))
                    .child(primary_col)
                    .child(cjk_col),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.settings_terminal_font_presets_label),
                    )
                    .child(presets),
            )
            .child(self.settings_terminal_ligatures_control(cx))
    }

    /// Terminal line-height ratio bordered stepper (`1.00..=1.80`, step `0.05`, default `1.25`) (R7).
    fn settings_line_height_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ratio = self.terminal_line_height;
        let changed = (ratio - shellune_terminal::LINE_HEIGHT_RATIO).abs() >= 0.005;
        let hover = theme::swatch(palette::SURFACE_HOVER);
        div()
            .flex()
            .items_center()
            .flex_none()
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .overflow_hidden()
            .child(
                components::icon_button("-", metrics)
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
                    .min_w(metrics.scale(FONT_VALUE_WIDTH + 12.0))
                    .min_h(metrics.hit_target())
                    .px(metrics.scale(spacing::TIGHT))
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
                    .id("settings.line_height.more")
                    .when_some(
                        self.settings_target_focus("settings.line_height.more"),
                        |button, focus| button.track_focus(&focus).focus(super::files_focus_ring),
                    )
                    .debug_selector(|| "settings.line_height.more".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_terminal_line_height(this.terminal_line_height + 0.05, cx);
                    })),
            )
    }

    /// Terminal cursor shape and blink toggle with aligned sub-rows (R7).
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
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::SNUG))
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_terminal_cursor_shape_label),
                    )
                    .child(shape_picker),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::SNUG))
                    .w_full()
                    .min_w_0()
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_cursor_blink),
                    )
                    .child(self.switch_control(
                        "settings.cursor.blink",
                        self.terminal_cursor_blink,
                        cx,
                        |view, on, cx| view.set_terminal_cursor_blink(on, cx),
                    )),
            )
    }

    /// Terminal scrollback line limit field + bordered preset chips (`1_000..=100_000`) (R7).
    fn settings_scrollback_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let hover = theme::swatch(palette::SURFACE_HOVER);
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
            .gap(metrics.scale(spacing::HAIRLINE));
        for (index, &(lines, label)) in presets.iter().enumerate() {
            let active = lines == self.terminal_scrollback;
            let selector = format!("settings.scrollback.preset.{index}");
            preset_row = preset_row.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .flex()
                    .items_center()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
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
                    .when(!active, |chip| chip.hover(move |style| style.bg(hover)))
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
            .gap(metrics.scale(spacing::SNUG))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .w(metrics.scale(NUMBER_FIELD_WIDTH + 32.0))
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

    /// Opt-in Copy-on-Select toggle (default false) and right-click behaviour selector with
    /// aligned sub-rows (R7).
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
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::SNUG))
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_copy_on_select),
                    )
                    .child(self.switch_control(
                        "settings.clipboard.copy_on_select",
                        self.terminal_copy_on_select,
                        cx,
                        |view, on, cx| view.set_terminal_copy_on_select(on, cx),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::SNUG))
                    .w_full()
                    .min_w_0()
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ux.settings_right_click_label),
                    )
                    .child(right_click_picker),
            )
    }

    /// The terminal font size: bordered stepper with click-to-reset center value.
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
        div()
            .flex()
            .items_center()
            .flex_none()
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .overflow_hidden()
            .child(
                components::icon_button("A-", metrics)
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
                    .min_w(metrics.scale(FONT_VALUE_WIDTH + 12.0))
                    .min_h(metrics.hit_target())
                    .px(metrics.scale(spacing::TIGHT))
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
        let labelled = |label: &'static str, control: Stateful<Div>| {
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::SNUG))
                .child(div().text_size(metrics.caption_size()).child(label))
                .child(control)
        };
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
            .gap(metrics.scale(spacing::SNUG))
            .child(labelled(
                ux.settings_notify_program,
                self.switch_control(
                    "settings.notify.program",
                    settings.program,
                    cx,
                    |view, on, cx| view.set_desktop_notify(NotifyKind::Program, on, cx),
                ),
            ))
            .child(labelled(
                ux.settings_notify_long,
                self.switch_control(
                    "settings.notify.long",
                    settings.long_command,
                    cx,
                    |view, on, cx| view.set_desktop_notify(NotifyKind::LongCommand, on, cx),
                ),
            ))
            .child(threshold_control)
    }

    /// The connection page: the keepalive and timeout numbers every host is dialled with
    /// unless it says something of its own (R20).
    ///
    /// The numbers are edited where they are read: a change here is what the next attempt
    /// is dialled with, and a field keeps the reason it refused a value instead of being
    /// corrected silently. Zero in the interval is OpenSSH's way of switching the probe
    /// off, so it is a value rather than an error.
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
        let zh = self.workspace.locale() == Locale::Chinese;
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
            if zh {
                "断线自动重连"
            } else {
                "Automatic reconnect"
            },
            if zh {
                "已建立的 SSH 会话因网络瞬断中断时按指数退避自动重连；主机密钥变更、认证失败、Vault 锁定或主动断开时永不自动重试。"
            } else {
                "Reconnects dropped SSH sessions with exponential backoff; never loops on host key change, auth rejection, locked vault, or manual disconnect."
            },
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
            if zh {
                "自动重连最大次数"
            } else {
                "Max reconnect attempts"
            },
            if zh {
                "连续失败达到上限后停止自动重试并保留手动重连入口。"
            } else {
                "Stops retrying after this many consecutive failed attempts."
            },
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
            if zh {
                "初始退避间隔"
            } else {
                "Initial backoff delay"
            },
            if zh {
                "每次重试间隔翻倍，直至达到最大退避上限。"
            } else {
                "Doubles on each consecutive retry up to the maximum backoff cap."
            },
            delay_control,
        );
        let mut rows = vec![
            ssh_profile_row,
            auto_reconnect_row,
            auto_attempts_row,
            auto_delay_row,
            keepalive_row,
            interval_row,
            misses_row,
            timeout_row,
            div()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "settings.policy.window".to_owned())
                .child(SharedString::from(window)),
            div()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "settings.policy.note".to_owned())
                .child(ux.connection_defaults_note),
        ];
        if self
            .connection_choice
            .is_some_and(|choice| choice != shellune_core::ConnectionDefaults::default())
        {
            rows.push(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::TIGHT))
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
        self.settings_card("policy", rows)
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
            .gap(metrics.scale(spacing::HALF))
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
                .whitespace_nowrap()
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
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
        let mut card = components::card(metrics)
            .w_full()
            .p(px(0.0))
            .gap(px(0.0))
            .debug_selector(move || format!("settings.card.{id}"));
        for (index, row) in rows.into_iter().enumerate() {
            card = card.child(row.when(index + 1 < count, |row| {
                row.border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
            }));
        }
        card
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
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .debug_selector(move || format!("settings.row.{id}"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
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
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(hint),
                        )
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
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::SNUG))
            .debug_selector(move || format!("settings.row.{id}"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(metrics.scale(ROW_LABEL_MIN_WIDTH))
                    .max_w_full()
                    .gap(metrics.scale(spacing::HALF))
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
                        column.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(hint),
                        )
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
        let matches = self.key_rows(cx);

        let mut rows: Vec<Div> = Vec::with_capacity(matches.len() + 5);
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
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "settings.keys.search".to_owned())
                .child(self.keys_search.clone()),
        );
        rows.push(self.settings_keys_scope(cx));
        let selected = self.keys_selected.min(matches.len().saturating_sub(1));
        let reserved_widths = [
            components::compact_label_reserved_width(ux.keys_change, metrics),
            components::compact_label_reserved_width(ux.keys_unbind, metrics),
            components::compact_label_reserved_width(ux.keys_reset, metrics),
        ];
        for (index, spec) in matches.iter().enumerate() {
            rows.push(self.settings_keys_row(spec, index, selected, reserved_widths, cx));
        }
        if matches.is_empty() {
            rows.push(
                div()
                    .px(metrics.scale(spacing::BASE))
                    .py(metrics.scale(spacing::SNUG))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.keys.empty".to_owned())
                    .child(ux.keys_no_match),
            );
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
            .gap(metrics.scale(spacing::HAIRLINE))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::TIGHT))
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
        let metrics = self.metrics();
        div()
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::TIGHT))
            .debug_selector(move || selector.to_owned())
            .child(
                components::banner(tone, metrics)
                    .child(SharedString::from(reason))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(next),
                    ),
            )
    }

    /// One action: its name, where the shortcut applies, the keys in force and the three
    /// ways to change them.
    ///
    /// The row the keyboard is on carries the focus ring, so the page can be worked without
    /// a pointer: the arrow keys move between rows and Enter opens the one under the ring.
    fn settings_keys_row(
        &self,
        spec: &'static keymap::ActionSpec,
        index: usize,
        selected: usize,
        reserved_widths: [gpui::Pixels; 3],
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let labels = self.keymap.labels(spec.id);
        let bound = !self.keymap.is_unbound(spec.id);
        let default = self.keymap.is_default(spec.id);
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
                .gap(metrics.scale(spacing::HAIRLINE))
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

        let shell_warning = self
            .keymap
            .terminal_conflict_warning(action)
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
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::TIGHT))
            .border_1()
            .border_color(if ringed {
                theme::swatch(palette::ACCENT)
            } else {
                theme::clear()
            })
            .rounded(px(radius::SMALL))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(metrics.scale(KEYS_NAME_MIN_WIDTH))
                    .max_w_full()
                    .gap(metrics.scale(spacing::HALF))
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
                    .gap(metrics.scale(spacing::TIGHT))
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
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::TIGHT))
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
                .px(metrics.scale(spacing::SNUG))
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
    /// The shortcut rows the page lists: the catalogue narrowed by the search and by the
    /// scope filter, in catalogue order.
    ///
    /// The keyboard's row stepping and the drawn list come from this one function, so the
    /// ring can never sit on a row the page does not show.
    pub(super) fn key_rows(&self, cx: &App) -> Vec<&'static keymap::ActionSpec> {
        let query = self.keys_search.read(cx).text().to_owned();
        let scope = self.settings_nav.scope;
        self.keymap
            .matching(&query, self.workspace.locale())
            .into_iter()
            .filter(|spec| match scope {
                Some(scope) => spec.context == scope,
                None => true,
            })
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

    /// Opens one category, keeping the item it was last on (R16).
    pub(super) fn settings_select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if category != self.settings_nav.category
            && !self.request_ai_provider_editor_leave(
                super::ai::AiProviderLeaveIntent::SettingsCategory(category),
                cx,
            )
        {
            return;
        }
        self.security_reset_reveal();
        self.settings_nav.nav_focus = false;
        self.settings_nav.category = category;
        // Pressed again after scrolling away, the same category still scrolls back to it.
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

    /// Opens one item of one category.
    fn settings_select_item_now(
        &mut self,
        category: Category,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.security_reset_reveal();
        self.settings_nav.category = category;
        self.settings_nav.set_item(category, index);
        if self.settings_nav.current() == Item::McpServer {
            self.mcp_hydrate_token();
        }
        self.settings_nav.nav_focus = false;
        self.settings_reveal_item(category, self.settings_nav.current());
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
        let all = Category::ALL;
        let at = all
            .iter()
            .position(|candidate| *candidate == self.settings_nav.category)
            .unwrap_or_default();
        self.settings_nav.category = all[crate::app::palette::step(at, delta, all.len())];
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
        self.settings_reveal_item(category, self.settings_nav.current());
        cx.notify();
    }

    /// Whether any text input inside the Settings page currently owns keyboard focus (R8).
    ///
    /// Guards [`Self::settings_page_key`] so Up/Down/Left/Right never jump categories or
    /// steal focus while editing an input in Settings. The shortcut page's own search box
    /// (`keys_search`) is only exempted when `allow_keys_search` is true so `Down` from the
    /// shortcut filter still enters the filtered shortcut rows without changing categories.
    fn settings_input_focused(&self, allow_keys_search: bool, window: &Window, cx: &App) -> bool {
        let focused = |field: &gpui::Entity<crate::app::text_field::TextField>| {
            field.read(cx).focus_handle().is_focused(window)
        };
        (!allow_keys_search && focused(&self.keys_search))
            || focused(&self.terminal_font_field)
            || focused(&self.terminal_cjk_font_field)
            || focused(&self.terminal_scrollback_field)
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
            })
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
            if self.settings_nav.current() == Item::KeysAndPassword
                && self.security_close_detail(cx)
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
}
