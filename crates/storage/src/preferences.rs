//! The interface preferences: theme, language, text size, motion, sidebar,
//! terminal font size and the custom key bindings.
//!
//! These are conveniences, not records. A missing, damaged or newer file yields
//! the defaults instead of an error, and the next change writes a fresh file, so a
//! bad preferences file can never keep the application from starting. Every field
//! is optional: a value this build does not know is ignored and the default used.
//!
//! Because a damaged file is silently replaced by defaults, the reader also has a
//! reporting form ([`PreferencesStore::load_reported`]): the shell shows that the
//! saved choices were not applied instead of pretending they were read.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::tool_policy::ToolPolicy;
use shellune_core::{
    AutoReconnectConfig, ConnectionDefaults, CustomHighlightRule, LocalShell, SshSecurityProfile,
};

use crate::error::PersistError;
use crate::store::save_versioned;

/// Name of the preferences file inside the data directory.
pub const FILE_NAME: &str = "preferences.json";

/// Default terminal line-height ratio (R7).
pub const DEFAULT_TERMINAL_LINE_HEIGHT: f32 = 1.25;
/// Minimum allowed terminal line-height ratio.
pub const MIN_TERMINAL_LINE_HEIGHT: f32 = 1.0;
/// Maximum allowed terminal line-height ratio.
pub const MAX_TERMINAL_LINE_HEIGHT: f32 = 1.8;
/// Default terminal scrollback history line limit (R7).
pub const DEFAULT_TERMINAL_SCROLLBACK: u32 = 10_000;
/// Minimum allowed terminal scrollback history line limit.
pub const MIN_TERMINAL_SCROLLBACK: u32 = 1_000;
/// Maximum allowed terminal scrollback history line limit.
pub const MAX_TERMINAL_SCROLLBACK: u32 = 100_000;
/// Default remote monitor polling interval in seconds (R1).
pub const DEFAULT_MONITOR_INTERVAL_SECS: u16 = 3;
/// Minimum allowed remote monitor polling interval in seconds (R1).
pub const MIN_MONITOR_INTERVAL_SECS: u16 = 1;
/// Maximum allowed remote monitor polling interval in seconds (R1).
pub const MAX_MONITOR_INTERVAL_SECS: u16 = 60;
/// Default minimum command length eligible for inline history suggestions (R5).
pub const DEFAULT_HISTORY_SUGGEST_MIN_LEN: u16 = 2;
/// Minimum configurable lower bound for history suggestion length filtering (R5).
pub const MIN_HISTORY_SUGGEST_MIN_LEN: u16 = 1;
/// Maximum configurable lower bound for history suggestion length filtering (R5).
pub const MAX_HISTORY_SUGGEST_MIN_LEN: u16 = 64;
/// Default maximum command length eligible for inline history suggestions (R5).
pub const DEFAULT_HISTORY_SUGGEST_MAX_LEN: u16 = 256;
/// Minimum configurable upper bound for history suggestion length filtering (R5).
pub const MIN_HISTORY_SUGGEST_MAX_LEN: u16 = 16;
/// Maximum configurable upper bound for history suggestion length filtering (R5).
pub const MAX_HISTORY_SUGGEST_MAX_LEN: u16 = 2_048;
/// Default collapsible bottom drawer height in logical pixels (R3).
pub const DEFAULT_BOTTOM_DRAWER_HEIGHT: f32 = 280.0;
/// Minimum allowed collapsible bottom drawer height in logical pixels (R3).
pub const MIN_BOTTOM_DRAWER_HEIGHT: f32 = 120.0;
/// Maximum allowed collapsible bottom drawer height in logical pixels (R3).
pub const MAX_BOTTOM_DRAWER_HEIGHT: f32 = 640.0;

const LABEL: &str = "preferences";

/// One saved key binding: which action, in which input context, on which platform.
///
/// The action identifier and the context are written down next to the keystroke so
/// that a record this build does not know - a renamed action, a context that moved -
/// can be recognised and reported instead of being applied to the wrong thing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapEntry {
    /// Catalogue identifier of the action, such as `palette.open`.
    pub action: String,
    /// Input context the binding applies in, such as `shell`.
    pub context: String,
    /// The keystroke in the GPUI keymap syntax; absent means the action is unbound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keystroke: Option<String>,
}

impl KeymapEntry {
    /// A binding record for one action.
    #[must_use]
    pub fn new(
        action: impl Into<String>,
        context: impl Into<String>,
        keystroke: Option<String>,
    ) -> Self {
        Self {
            action: action.into(),
            context: context.into(),
            keystroke,
        }
    }
}

/// The user's own key bindings, one list per platform.
///
/// Bindings are per platform on purpose: Ctrl and Cmd are different keys, and a
/// combination that is free on Windows may be the system's on macOS. An action that
/// is absent from a list keeps its default; an action present with no keystroke is
/// unbound, which is how a shortcut is handed back to the terminal program.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapPreferences {
    /// Bindings made on Windows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<KeymapEntry>,
    /// Bindings made on macOS.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub macos: Vec<KeymapEntry>,
    /// Bindings made on Linux.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linux: Vec<KeymapEntry>,
}

impl KeymapPreferences {
    /// The bindings saved for one platform, by [`KeymapPreferences::set_for_platform`] name.
    #[must_use]
    pub fn for_platform(&self, platform: &str) -> &[KeymapEntry] {
        match platform {
            "macos" => &self.macos,
            "linux" => &self.linux,
            _ => &self.windows,
        }
    }

    /// Replaces the bindings saved for one platform.
    pub fn set_for_platform(&mut self, platform: &str, entries: Vec<KeymapEntry>) {
        match platform {
            "macos" => self.macos = entries,
            "linux" => self.linux = entries,
            _ => self.windows = entries,
        }
    }

    /// Whether no binding was ever changed on any platform.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.macos.is_empty() && self.linux.is_empty()
    }
}

/// Why a preferences file could not be used as it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreferencesProblem {
    /// The file exists but is not the document this build writes. The defaults are
    /// in use and the next change replaces the file.
    Unreadable,
}

/// The saved interface preferences, as plain values the application maps back to
/// its own types.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// `system`, `light` or `dark`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Linked shell+terminal theme preset: `"default"`, `"obsidian"`, `"warm_paper"`,
    /// `"tokyo_night"`, `"catppuccin_mocha"`, or `"catppuccin_latte"` (R1).
    /// Shared across devices in `SharedPreferences`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_theme_preset: Option<String>,
    /// `en` or `zh`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Interface text size in percent: 90, 100, 115 or 200.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_size: Option<u16>,
    /// Interface density mode: `"auto"` (default), `"compact"`, `"regular"`, or
    /// `"comfortable"` (R1). Stored in `PlatformData` beside `text_size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_density: Option<String>,
    /// `full` or `reduced`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<String>,
    /// Whether the user collapsed the sidebar to its icons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_collapsed: Option<bool>,
    /// Unified left workbench sidebar mode: `"expanded"` (default), `"rail"`, or
    /// `"hidden"` (R2). Local to this computer: excluded from `SharedPreferences`
    /// and `PlatformData`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workbench_left_mode: Option<String>,
    /// How the hosts page lays out its records: `list` or `grid`. Absent means list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_layout: Option<String>,
    /// Terminal font size in points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_font_size: Option<f32>,
    /// The terminal's palette: `app`, `dark` or `light`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_scheme: Option<String>,
    /// The shortcuts the user changed, per platform. Absent means every action
    /// uses the catalogue's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keymap: Option<KeymapPreferences>,
    /// Whether a bell in a background tab marks it (R7). Absent means on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bell_notice: Option<bool>,
    /// Whether the terminal colours addresses, links and failures in plain output.
    /// Absent means on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_output: Option<bool>,
    /// Whether a host's tile shows the operating system it was last seen running,
    /// which also decides whether a connection asks the server. Absent means on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_icons: Option<bool>,
    /// Whether a command end the shell reported in a background tab marks it (R7).
    /// Absent means on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_notice: Option<bool>,
    /// The keepalive and connect timeout every host without its own values inherits
    /// (R20).
    ///
    /// Absent means the documented defaults: probe every 30 seconds, give up after 3
    /// unanswered probes, and 20 seconds for the machine part of an attempt. A stored
    /// value is validated as it is read, so a file carrying an unusable number is
    /// reported as unreadable instead of being applied or quietly corrected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<ConnectionDefaults>,
    /// Whether this computer looks for a new release a while after it starts (R2).
    /// Absent means on.
    ///
    /// A choice about this installation, not about the user's data: it is in neither
    /// the shared nor the per-platform part of a backup or sync document, so a pull or
    /// an import keeps this computer's value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_check_updates: Option<bool>,
    /// Whether a program's OSC 9 / OSC 777 request shows a desktop notification while
    /// its terminal is not in front (R2). Absent means on.
    ///
    /// Like the update check, a choice about this computer's desktop: it is in neither
    /// part of a backup or sync document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_program: Option<bool>,
    /// Whether a long command ending while its terminal is not in front shows a
    /// desktop notification (R2). Absent means on. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_long_command: Option<bool>,
    /// How many seconds a command must run to count as long (R2). Absent means 10;
    /// a value outside 1-3600 is clamped when read. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_command_secs: Option<u32>,
    /// Whether the Runbook Notes module is enabled (R1). Absent means on (`true`).
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_enabled: Option<bool>,
    /// Whether the Built-in AI Assistant module is enabled (R1). Absent means on (`true`).
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_enabled: Option<bool>,
    /// Custom width in logical pixels of the docked AI/Notes side panel (R1).
    /// Absent means the default width (360px). Local to this computer: excluded
    /// from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_panel_width: Option<f32>,
    /// Whether `Enter` sends AI messages (`Shift+Enter` for newline) instead of
    /// `Cmd/Ctrl+Enter` (R4). Absent means `false`. Local to this computer: excluded
    /// from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_send_on_enter: Option<bool>,
    /// Runbook Notes list sort order (`"updated"` default, or `"title"`) (R6).
    /// Absent means `"updated"`. Local to this computer: excluded from portable
    /// backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_sort: Option<String>,
    /// Global default SSH transport security profile (R2). Absent means `Modern`.
    /// Shared across devices in portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_security_profile: Option<SshSecurityProfile>,
    /// Global default SSH automatic reconnect policy (R10). Absent means disabled.
    /// Shared across devices in portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_reconnect: Option<AutoReconnectConfig>,
    /// Preferred monospace terminal font family (e.g. a Nerd Font) (R7).
    /// Absent means the platform default monospace font. Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_font_family: Option<String>,
    /// Optional CJK fallback font family for terminal rendering (R7).
    /// Absent means the platform default fallback. Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_cjk_font_family: Option<String>,
    /// Terminal line-height multiplier (`1.0..=1.8`, default `1.25`) (R7).
    /// Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_line_height: Option<f32>,
    /// Terminal cursor shape: `"block"` (default), `"beam"`, or `"underline"` (R7).
    /// Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_cursor_style: Option<String>,
    /// Whether the terminal cursor blinks (R7). Absent means `true`. Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_cursor_blink: Option<bool>,
    /// Terminal scrollback buffer line limit (`1_000..=100_000`, default `10_000`) (R7).
    /// Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_scrollback: Option<u32>,
    /// Whether dragging a selection in the terminal automatically copies to the clipboard (R7).
    /// Absent means `false`. Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_copy_on_select: Option<bool>,
    /// Terminal right-click action: `"context_menu"` (default) or `"paste"` (R7).
    /// Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_right_click: Option<String>,
    /// Persisted SFTP docked panel width in logical pixels (R9).
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_dock_width: Option<f32>,
    /// Optional manual override for SFTP single/dual-pane mode (`None` = auto) (R9).
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_dual_pane: Option<bool>,
    /// Whether SFTP local pane displays hidden files (R9). Absent means `true`.
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_show_hidden: Option<bool>,
    /// Whether SFTP remote pane displays hidden files (R9). Absent means `true`.
    /// Local to this computer: excluded from portable backups and WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_show_hidden: Option<bool>,
    /// Whether the terminal font shows programming ligatures (`liga`/`calt`) (R9).
    /// Absent means `false`: ligatures are explicitly off. Shared across devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_ligatures: Option<bool>,
    /// The shells the user configured in Settings, with their arguments, working
    /// directory and environment (R6). Absent means none.
    ///
    /// Local to this computer: a program path only means something on the machine
    /// that chose it, so the list is in neither part of a backup or sync document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_shells: Option<Vec<LocalShell>>,
    /// The name of the shell a new local tab starts (R6). Absent, or a name no
    /// discovered or configured shell has, means the platform default. Local to this
    /// computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_shell: Option<String>,
    /// The local directory the last in-band upload (ZMODEM/trzsz) picked files from
    /// (R8). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_upload_dir: Option<String>,
    /// The local directory the last in-band download saved into (R8). Local to this
    /// computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_download_dir: Option<String>,
    /// Whether local shells start with Shellune's shell integration injected (R1).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_integration: Option<bool>,
    /// Whether a failed command block offers the AI explain/fix hint (R2). Absent
    /// means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_failure_hint: Option<bool>,
    /// Whether terminal context attached to AI requests is scrubbed of secrets
    /// before sending (R5). Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_redact_context: Option<bool>,
    /// The capability grants and command allow/deny lists for AI and MCP tool calls
    /// (R4). Absent means the default policy: reads run, writes ask. Local to this
    /// computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<ToolPolicy>,
    /// Command template that opens a clicked file path in an external editor, such
    /// as `code -g {path}:{line}:{col}` (R6). Absent means the system default
    /// application. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_editor: Option<String>,
    /// Master switch for the SSH remote monitoring panel (R1, R2). Absent means
    /// on (`true`). Local to this computer: excluded from `SharedPreferences` and
    /// portable backups / WebDAV sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_enabled: Option<bool>,
    /// Whether the "Resources" tab of SSH remote monitoring is enabled (R1).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_resources_enabled: Option<bool>,
    /// Whether the "Processes" tab of SSH remote monitoring is enabled (R2).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_processes_enabled: Option<bool>,
    /// Whether the "Ports" tab of SSH remote monitoring is enabled (R9).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_ports_enabled: Option<bool>,
    /// Whether the "Containers" tab of SSH remote monitoring is enabled (R2).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_containers_enabled: Option<bool>,
    /// Whether the "Services" tab of SSH remote monitoring is enabled (R9).
    /// Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_services_enabled: Option<bool>,
    /// Polling interval in seconds for SSH remote monitoring (`1..=60`, default `3`, R1).
    /// Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_interval_secs: Option<u16>,
    /// Whether device-local cross-session command history recording and the
    /// command history overlay are enabled. Absent means on (`true`).
    /// Local to this computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_history_enabled: Option<bool>,
    /// Whether inline ghost command history suggestions in terminals are
    /// enabled. Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_history_suggestions_enabled: Option<bool>,
    /// Whether async local/SFTP path completion popups and ghost suffixes in
    /// terminals are enabled. Absent means on (`true`). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_completion_enabled: Option<bool>,
    /// Minimum command length (in characters) eligible for inline history
    /// suggestions (`1..=64`, default `2`, R5). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_suggest_min_len: Option<u16>,
    /// Maximum command length (in characters) eligible for inline history
    /// suggestions (`16..=2048`, default `256`, R5). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_suggest_max_len: Option<u16>,
    /// Global device-local custom terminal keyword highlight rules (R5).
    /// Local to this computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_highlight_rules: Option<Vec<CustomHighlightRule>>,
    /// Terminal viewport inner padding preset: `"compact"`, `"regular"` (default),
    /// or `"relaxed"` (R4). Stored in `PlatformData` beside `ui_density`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_padding: Option<String>,
    /// Whether the collapsible bottom workbench drawer is open (R3). Absent means `false`.
    /// Local to this computer: excluded from `SharedPreferences` and `PlatformData`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom_drawer_open: Option<bool>,
    /// Height in logical pixels of the collapsible bottom workbench drawer (R3).
    /// Absent means [`DEFAULT_BOTTOM_DRAWER_HEIGHT`]. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom_drawer_height: Option<f32>,
    /// Active tab in the collapsible bottom workbench drawer: `"transfers"` (default),
    /// `"forwards"`, `"blocks"`, or `"history"` (R3). Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom_drawer_tab: Option<String>,
    /// Whether the terminal unified bottom bar displays the live telemetry status pill
    /// when the monitor panel is closed (R8). Absent means `true`. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_status_pill: Option<bool>,
}

impl Preferences {
    /// Whether Runbook Notes is enabled (defaults to `true` per R1).
    #[must_use]
    pub fn notes_enabled(&self) -> bool {
        self.notes_enabled.unwrap_or(true)
    }

    /// Whether the Built-in AI Assistant is enabled (defaults to `true` per R1).
    #[must_use]
    pub fn ai_enabled(&self) -> bool {
        self.ai_enabled.unwrap_or(true)
    }

    /// Whether `Enter` sends in the AI composer (defaults to `false`: `Cmd/Ctrl+Enter` sends).
    #[must_use]
    pub fn ai_send_on_enter(&self) -> bool {
        self.ai_send_on_enter.unwrap_or(false)
    }

    /// Runbook Notes sort key (defaults to `"updated"`).
    #[must_use]
    pub fn notes_sort(&self) -> &str {
        self.notes_sort.as_deref().unwrap_or("updated")
    }

    /// Effective global SSH transport security profile (defaults to `Modern`).
    #[must_use]
    pub fn ssh_security_profile(&self) -> SshSecurityProfile {
        self.ssh_security_profile.unwrap_or_default()
    }

    /// Effective global SSH automatic reconnect policy (defaults to disabled, bounds normalized).
    #[must_use]
    pub fn auto_reconnect(&self) -> AutoReconnectConfig {
        self.auto_reconnect.unwrap_or_default().normalized()
    }

    /// Effective terminal line-height ratio, clamped to `1.0..=1.8` (defaults to `1.25`).
    #[must_use]
    pub fn terminal_line_height(&self) -> f32 {
        match self.terminal_line_height {
            Some(value) if value.is_finite() => {
                value.clamp(MIN_TERMINAL_LINE_HEIGHT, MAX_TERMINAL_LINE_HEIGHT)
            }
            _ => DEFAULT_TERMINAL_LINE_HEIGHT,
        }
    }

    /// Effective terminal cursor style (defaults to `"block"`).
    #[must_use]
    pub fn terminal_cursor_style(&self) -> &str {
        match self.terminal_cursor_style.as_deref() {
            Some("beam") => "beam",
            Some("underline") => "underline",
            _ => "block",
        }
    }

    /// Whether the terminal cursor blinks (defaults to `true`).
    #[must_use]
    pub fn terminal_cursor_blink(&self) -> bool {
        self.terminal_cursor_blink.unwrap_or(true)
    }

    /// Effective terminal scrollback line limit, clamped to `1_000..=100_000` (defaults to `10_000`).
    #[must_use]
    pub fn terminal_scrollback(&self) -> u32 {
        self.terminal_scrollback
            .unwrap_or(DEFAULT_TERMINAL_SCROLLBACK)
            .clamp(MIN_TERMINAL_SCROLLBACK, MAX_TERMINAL_SCROLLBACK)
    }

    /// Whether selecting text in the terminal automatically copies to clipboard (defaults to `false`).
    #[must_use]
    pub fn terminal_copy_on_select(&self) -> bool {
        self.terminal_copy_on_select.unwrap_or(false)
    }

    /// Effective terminal right-click action (defaults to `"context_menu"`).
    #[must_use]
    pub fn terminal_right_click(&self) -> &str {
        match self.terminal_right_click.as_deref() {
            Some("paste") => "paste",
            _ => "context_menu",
        }
    }

    /// Whether SFTP local listing shows hidden files (defaults to `true`).
    #[must_use]
    pub fn local_show_hidden(&self) -> bool {
        self.local_show_hidden.unwrap_or(true)
    }

    /// Whether SFTP remote listing shows hidden files (defaults to `true`).
    #[must_use]
    pub fn remote_show_hidden(&self) -> bool {
        self.remote_show_hidden.unwrap_or(true)
    }

    /// Whether the terminal font shows ligatures (defaults to `false`).
    #[must_use]
    pub fn terminal_ligatures(&self) -> bool {
        self.terminal_ligatures.unwrap_or(false)
    }

    /// The shells the user configured (defaults to none).
    #[must_use]
    pub fn local_shells(&self) -> &[LocalShell] {
        self.local_shells.as_deref().unwrap_or_default()
    }

    /// Whether local shells get the shell integration injected (defaults to `true`).
    #[must_use]
    pub fn shell_integration(&self) -> bool {
        self.shell_integration.unwrap_or(true)
    }

    /// Whether failed command blocks offer the AI hint (defaults to `true`).
    #[must_use]
    pub fn ai_failure_hint(&self) -> bool {
        self.ai_failure_hint.unwrap_or(true)
    }

    /// Whether AI terminal context is redacted before sending (defaults to `true`).
    #[must_use]
    pub fn ai_redact_context(&self) -> bool {
        self.ai_redact_context.unwrap_or(true)
    }

    /// The effective tool policy (defaults to [`ToolPolicy::default`]).
    #[must_use]
    pub fn tool_policy(&self) -> ToolPolicy {
        self.tool_policy.clone().unwrap_or_default()
    }

    /// The external editor command template, when one is set and not blank.
    #[must_use]
    pub fn external_editor(&self) -> Option<&str> {
        self.external_editor
            .as_deref()
            .map(str::trim)
            .filter(|template| !template.is_empty())
    }

    /// Whether the SSH remote monitor master toggle is enabled (defaults to `true`, R1).
    #[must_use]
    pub fn monitor_enabled(&self) -> bool {
        self.monitor_enabled.unwrap_or(true)
    }

    /// Whether the SSH remote monitor "Resources" sub-toggle is enabled (defaults to `true`, R1).
    #[must_use]
    pub fn monitor_resources_enabled(&self) -> bool {
        self.monitor_resources_enabled.unwrap_or(true)
    }

    /// Whether the SSH remote monitor "Processes" sub-toggle is enabled (defaults to `true`, R2).
    #[must_use]
    pub fn monitor_processes_enabled(&self) -> bool {
        self.monitor_processes_enabled.unwrap_or(true)
    }

    /// Whether the SSH remote monitor "Ports" sub-toggle is enabled (defaults to `true`, R9).
    #[must_use]
    pub fn monitor_ports_enabled(&self) -> bool {
        self.monitor_ports_enabled.unwrap_or(true)
    }

    /// Whether the SSH remote monitor "Containers" sub-toggle is enabled (defaults to `true`, R2).
    #[must_use]
    pub fn monitor_containers_enabled(&self) -> bool {
        self.monitor_containers_enabled.unwrap_or(true)
    }

    /// Whether the SSH remote monitor "Services" sub-toggle is enabled (defaults to `true`, R9).
    #[must_use]
    pub fn monitor_services_enabled(&self) -> bool {
        self.monitor_services_enabled.unwrap_or(true)
    }

    /// Whether SSH remote monitoring has at least one active sub-module (R1, R2, R9).
    #[must_use]
    pub fn monitor_any_enabled(&self) -> bool {
        self.monitor_enabled()
            && (self.monitor_resources_enabled()
                || self.monitor_processes_enabled()
                || self.monitor_ports_enabled()
                || self.monitor_containers_enabled()
                || self.monitor_services_enabled())
    }

    /// Effective SSH remote monitor polling interval, clamped to `1..=60` seconds (default `3`, R1).
    #[must_use]
    pub fn monitor_interval_secs(&self) -> u16 {
        self.monitor_interval_secs
            .unwrap_or(DEFAULT_MONITOR_INTERVAL_SECS)
            .clamp(MIN_MONITOR_INTERVAL_SECS, MAX_MONITOR_INTERVAL_SECS)
    }

    /// Whether device-local cross-session command history recording and overlay are enabled (defaults to `true`).
    #[must_use]
    pub fn command_history_enabled(&self) -> bool {
        self.command_history_enabled.unwrap_or(true)
    }

    /// Whether inline ghost command history suggestions in terminals are enabled (defaults to `true`).
    #[must_use]
    pub fn inline_history_suggestions_enabled(&self) -> bool {
        self.inline_history_suggestions_enabled.unwrap_or(true)
    }

    /// Whether async local/SFTP path completion suggestions in terminals are enabled (defaults to `true`).
    #[must_use]
    pub fn path_completion_enabled(&self) -> bool {
        self.path_completion_enabled.unwrap_or(true)
    }

    /// Effective minimum command length for inline history suggestions (default `2`, R5).
    #[must_use]
    pub fn history_suggest_min_len(&self) -> u16 {
        self.history_suggest_min_len
            .unwrap_or(DEFAULT_HISTORY_SUGGEST_MIN_LEN)
            .clamp(MIN_HISTORY_SUGGEST_MIN_LEN, MAX_HISTORY_SUGGEST_MIN_LEN)
    }

    /// Effective maximum command length for inline history suggestions (default `256`, R5).
    /// Always at least [`Self::history_suggest_min_len`].
    #[must_use]
    pub fn history_suggest_max_len(&self) -> u16 {
        self.history_suggest_max_len
            .unwrap_or(DEFAULT_HISTORY_SUGGEST_MAX_LEN)
            .clamp(MIN_HISTORY_SUGGEST_MAX_LEN, MAX_HISTORY_SUGGEST_MAX_LEN)
            .max(self.history_suggest_min_len())
    }

    /// Device-local global custom terminal highlight rules (defaults to empty, R5).
    #[must_use]
    pub fn custom_highlight_rules(&self) -> &[CustomHighlightRule] {
        self.custom_highlight_rules.as_deref().unwrap_or_default()
    }

    /// Effective interface density mode (defaults to `"auto"`, R1).
    #[must_use]
    pub fn ui_density(&self) -> &str {
        match self.ui_density.as_deref() {
            Some("compact") => "compact",
            Some("regular") => "regular",
            Some("comfortable") => "comfortable",
            _ => "auto",
        }
    }

    /// Effective unified left workbench sidebar mode (defaults to `"expanded"`,
    /// or `"rail"` if legacy `sidebar_collapsed == Some(true)`, R2).
    #[must_use]
    pub fn workbench_left_mode(&self) -> &str {
        match self.workbench_left_mode.as_deref() {
            Some("expanded") => "expanded",
            Some("rail") => "rail",
            Some("hidden") => "hidden",
            _ if self.sidebar_collapsed == Some(true) => "rail",
            _ => "expanded",
        }
    }

    /// Effective terminal inner padding preset (defaults to `"regular"`, R4).
    #[must_use]
    pub fn terminal_padding(&self) -> &str {
        match self.terminal_padding.as_deref() {
            Some("compact") => "compact",
            Some("relaxed") => "relaxed",
            _ => "regular",
        }
    }

    /// Whether the collapsible bottom workbench drawer is open (defaults to `false`, R3).
    #[must_use]
    pub fn bottom_drawer_open(&self) -> bool {
        self.bottom_drawer_open.unwrap_or(false)
    }

    /// Effective collapsible bottom drawer height, clamped to
    /// `MIN_BOTTOM_DRAWER_HEIGHT..=MAX_BOTTOM_DRAWER_HEIGHT` (defaults to [`DEFAULT_BOTTOM_DRAWER_HEIGHT`], R3).
    #[must_use]
    pub fn bottom_drawer_height(&self) -> f32 {
        match self.bottom_drawer_height {
            Some(value) if value.is_finite() => {
                value.clamp(MIN_BOTTOM_DRAWER_HEIGHT, MAX_BOTTOM_DRAWER_HEIGHT)
            }
            _ => DEFAULT_BOTTOM_DRAWER_HEIGHT,
        }
    }

    /// Effective active tab in the collapsible bottom drawer (defaults to `"transfers"`, R3).
    #[must_use]
    pub fn bottom_drawer_tab(&self) -> &str {
        match self.bottom_drawer_tab.as_deref() {
            Some("forwards") => "forwards",
            Some("blocks") => "blocks",
            Some("history") => "history",
            _ => "transfers",
        }
    }

    /// Whether the terminal bottom bar shows the live telemetry status pill (defaults to `true`, R8).
    #[must_use]
    pub fn monitor_status_pill(&self) -> bool {
        self.monitor_status_pill.unwrap_or(true)
    }

    /// Saved linked shell+terminal theme preset identifier, trimmed when non-empty (R1).
    #[must_use]
    pub fn ui_theme_preset(&self) -> Option<&str> {
        self.ui_theme_preset
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// A preferences file at a known location.
#[derive(Clone, Debug)]
pub struct PreferencesStore {
    root: PathBuf,
}

impl PreferencesStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The preferences file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Reads the preferences. Anything unreadable gives the defaults.
    #[must_use]
    pub fn load(&self) -> Preferences {
        self.load_reported().0
    }

    /// Reads the preferences and says whether the saved document could be used.
    ///
    /// A missing file is not a problem: it is simply nothing saved yet. A file that
    /// cannot be parsed is reported with the defaults, so the caller can tell the
    /// user that their choices were not applied rather than let them believe the
    /// defaults are what they chose.
    #[must_use]
    pub fn load_reported(&self) -> (Preferences, Option<PreferencesProblem>) {
        match std::fs::read(self.path()) {
            Err(_) => (Preferences::default(), None),
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(preferences) => (preferences, None),
                Err(_) => (Preferences::default(), Some(PreferencesProblem::Unreadable)),
            },
        }
    }

    /// Writes the preferences atomically.
    ///
    /// # Errors
    ///
    /// Returns a directory, write, replace or encode failure. The previous file
    /// stays in place.
    pub fn save(&self, preferences: &Preferences) -> Result<(), PersistError> {
        let bytes =
            serde_json::to_vec_pretty(preferences).map_err(|error| PersistError::Encode {
                label: LABEL,
                reason: error.to_string(),
            })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shellune-preferences-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_missing_file_gives_defaults() {
        let store = PreferencesStore::at(scratch("missing"));
        assert_eq!(store.load(), Preferences::default());
    }

    #[test]
    fn saved_preferences_load_back() {
        let dir = scratch("round-trip");
        let store = PreferencesStore::at(&dir);
        let preferences = Preferences {
            theme: Some("dark".to_owned()),
            ui_theme_preset: Some("tokyo_night".to_owned()),
            language: Some("zh".to_owned()),
            text_size: Some(115),
            ui_density: Some("compact".to_owned()),
            motion: Some("reduced".to_owned()),
            sidebar_collapsed: Some(true),
            workbench_left_mode: Some("rail".to_owned()),
            host_layout: Some("list".to_owned()),
            terminal_font_size: Some(15.0),
            terminal_scheme: Some("dark".to_owned()),
            keymap: Some(KeymapPreferences {
                windows: vec![
                    KeymapEntry::new("palette.open", "shell", Some("ctrl-alt-p".to_owned())),
                    KeymapEntry::new("terminal.copy", "terminal", None),
                ],
                macos: Vec::new(),
                linux: Vec::new(),
            }),
            bell_notice: Some(false),
            highlight_output: Some(false),
            os_icons: Some(false),
            command_notice: Some(true),
            connection: Some(ConnectionDefaults::new(45, 4, 12).expect("valid defaults")),
            auto_check_updates: Some(false),
            notify_program: Some(false),
            notify_long_command: Some(true),
            long_command_secs: Some(45),
            notes_enabled: Some(false),
            ai_enabled: Some(false),
            side_panel_width: Some(420.0),
            ai_send_on_enter: Some(true),
            notes_sort: Some("title".to_owned()),
            ssh_security_profile: Some(SshSecurityProfile::StrictPostQuantum),
            auto_reconnect: Some(AutoReconnectConfig {
                enabled: true,
                max_attempts: 4,
                initial_delay_secs: 3,
                max_delay_secs: 25,
            }),
            terminal_font_family: Some("JetBrains Mono".to_owned()),
            terminal_cjk_font_family: Some("Noto Sans CJK SC".to_owned()),
            terminal_line_height: Some(1.35),
            terminal_cursor_style: Some("beam".to_owned()),
            terminal_cursor_blink: Some(false),
            terminal_scrollback: Some(25_000),
            terminal_copy_on_select: Some(true),
            terminal_right_click: Some("paste".to_owned()),
            files_dock_width: Some(380.0),
            files_dual_pane: Some(false),
            local_show_hidden: Some(false),
            remote_show_hidden: Some(false),
            terminal_ligatures: Some(true),
            local_shells: Some(vec![
                LocalShell::new("Git Bash", r"C:\Program Files\Git\bin\bash.exe")
                    .with_args(["--login", "-i"])
                    .with_kind(shellune_core::LocalShellKind::GitBash),
            ]),
            default_shell: Some("Git Bash".to_owned()),
            last_upload_dir: Some("/home/me/up".to_owned()),
            last_download_dir: Some("/home/me/down".to_owned()),
            shell_integration: Some(false),
            ai_failure_hint: Some(false),
            ai_redact_context: Some(false),
            tool_policy: Some({
                let mut policy = ToolPolicy::default();
                policy.set_grant(
                    shellune_core::tool_policy::Capability::ExecuteCommand,
                    shellune_core::tool_policy::Grant::Always,
                );
                policy.deny.push("rm -rf".to_owned());
                policy
            }),
            external_editor: Some("code -g {path}:{line}:{col}".to_owned()),
            monitor_enabled: Some(false),
            monitor_resources_enabled: Some(true),
            monitor_processes_enabled: Some(false),
            monitor_ports_enabled: Some(false),
            monitor_containers_enabled: Some(false),
            monitor_services_enabled: Some(false),
            monitor_interval_secs: Some(5),
            command_history_enabled: Some(false),
            inline_history_suggestions_enabled: Some(false),
            path_completion_enabled: Some(false),
            history_suggest_min_len: Some(3),
            history_suggest_max_len: Some(120),
            custom_highlight_rules: Some(vec![
                CustomHighlightRule::new(
                    "Fatal",
                    "FATAL",
                    false,
                    shellune_core::HighlightColorSlot::Red,
                    shellune_core::HighlightScope::Global,
                )
                .expect("valid rule"),
            ]),
            terminal_padding: Some("compact".to_owned()),
            bottom_drawer_open: Some(true),
            bottom_drawer_height: Some(280.0),
            bottom_drawer_tab: Some("forwards".to_owned()),
            monitor_status_pill: Some(false),
        };
        store.save(&preferences).expect("saves");
        assert_eq!(store.load(), preferences);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_linkage_fields_default_and_leave_older_files_byte_identical() {
        let defaults = Preferences::default();
        assert!(defaults.shell_integration());
        assert!(defaults.ai_failure_hint());
        assert!(defaults.ai_redact_context());
        assert!(defaults.tool_policy().is_default());
        assert_eq!(defaults.external_editor(), None);

        let older = Preferences {
            theme: Some("dark".to_owned()),
            ai_enabled: Some(true),
            terminal_scrollback: Some(20_000),
            ..Preferences::default()
        };
        let dir = scratch("linkage-legacy");
        let store = PreferencesStore::at(&dir);
        store.save(&older).expect("saves");
        let before = std::fs::read(store.path()).expect("reads");
        let text = String::from_utf8(before.clone()).expect("utf-8");
        for field in [
            "shell_integration",
            "ai_failure_hint",
            "ai_redact_context",
            "tool_policy",
            "external_editor",
        ] {
            assert!(!text.contains(field), "{field} leaked into {text}");
        }
        let loaded = store.load();
        assert_eq!(loaded, older);
        store.save(&loaded).expect("saves again");
        assert_eq!(std::fs::read(store.path()).expect("reads"), before);

        // A file written by an earlier build, byte for byte.
        let legacy = "{\n  \"theme\": \"light\",\n  \"language\": \"zh\",\n  \"ai_enabled\": false,\n  \"terminal_ligatures\": true\n}";
        std::fs::write(store.path(), legacy).expect("writes legacy");
        let (from_legacy, problem) = store.load_reported();
        assert_eq!(problem, None);
        assert!(from_legacy.tool_policy.is_none());
        store.save(&from_legacy).expect("rewrites");
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("reads"),
            legacy
        );

        let blank_editor = Preferences {
            external_editor: Some("   ".to_owned()),
            ..Preferences::default()
        };
        assert_eq!(blank_editor.external_editor(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn r1_feature_toggles_default_to_on_and_stay_device_local() {
        let defaults = Preferences::default();
        assert!(defaults.notes_enabled());
        assert!(defaults.ai_enabled());

        let local = Preferences {
            theme: Some("light".to_owned()),
            notes_enabled: Some(false),
            ai_enabled: Some(false),
            ..Preferences::default()
        };
        let remote = Preferences {
            theme: Some("dark".to_owned()),
            notes_enabled: Some(true),
            ai_enabled: Some(true),
            ..Preferences::default()
        };
        let shared = crate::portable::SharedPreferences::from_preferences(&remote);
        let json = serde_json::to_string(&shared).expect("encodes");
        assert!(!json.contains("notes_enabled"), "{json}");
        assert!(!json.contains("ai_enabled"), "{json}");

        for only_set in [true, false] {
            let mut applied = local.clone();
            shared.apply_to(&mut applied, only_set);
            assert_eq!(applied.theme.as_deref(), Some("dark"));
            assert_eq!(applied.notes_enabled, Some(false));
            assert_eq!(applied.ai_enabled, Some(false));
        }
    }

    #[test]
    fn side_panel_width_ai_send_on_enter_and_notes_sort_default_and_stay_device_local() {
        let defaults = Preferences::default();
        assert_eq!(defaults.side_panel_width, None);
        assert!(!defaults.ai_send_on_enter());
        assert_eq!(defaults.notes_sort(), "updated");

        let local = Preferences {
            theme: Some("light".to_owned()),
            side_panel_width: Some(440.0),
            ai_send_on_enter: Some(true),
            notes_sort: Some("title".to_owned()),
            ..Preferences::default()
        };
        let remote = Preferences {
            theme: Some("dark".to_owned()),
            side_panel_width: Some(320.0),
            ai_send_on_enter: Some(false),
            notes_sort: Some("updated".to_owned()),
            ..Preferences::default()
        };
        let shared = crate::portable::SharedPreferences::from_preferences(&remote);
        let shared_json = serde_json::to_string(&shared).expect("encodes shared");
        assert!(!shared_json.contains("side_panel_width"), "{shared_json}");
        assert!(!shared_json.contains("ai_send_on_enter"), "{shared_json}");
        assert!(!shared_json.contains("notes_sort"), "{shared_json}");

        let platform = crate::portable::PlatformData::default();
        let platform_json = serde_json::to_string(&platform).expect("encodes platform");
        assert!(
            !platform_json.contains("side_panel_width"),
            "{platform_json}"
        );
        assert!(
            !platform_json.contains("ai_send_on_enter"),
            "{platform_json}"
        );
        assert!(!platform_json.contains("notes_sort"), "{platform_json}");

        for only_set in [true, false] {
            let mut applied = local.clone();
            shared.apply_to(&mut applied, only_set);
            assert_eq!(applied.theme.as_deref(), Some("dark"));
            assert_eq!(applied.side_panel_width, Some(440.0));
            assert_eq!(applied.ai_send_on_enter, Some(true));
            assert_eq!(applied.notes_sort.as_deref(), Some("title"));
        }
    }

    #[test]
    fn the_update_check_choice_stays_on_this_computer() {
        // A file written before the field existed says nothing, which means on.
        let dir = scratch("auto-check");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = PreferencesStore::at(&dir);
        std::fs::write(store.path(), br#"{"theme":"dark"}"#).expect("write");
        assert_eq!(store.load().auto_check_updates, None);

        // The choice is not part of what a backup or a sync carries, and applying such a
        // document - merged or replacing - keeps this computer's value.
        let local = Preferences {
            theme: Some("light".to_owned()),
            auto_check_updates: Some(false),
            ..Preferences::default()
        };
        let shared = crate::portable::SharedPreferences::from_preferences(&Preferences {
            theme: Some("dark".to_owned()),
            auto_check_updates: Some(true),
            ..Preferences::default()
        });
        let json = serde_json::to_string(&shared).expect("encodes");
        assert!(!json.contains("auto_check"), "{json}");
        for only_set in [true, false] {
            let mut applied = local.clone();
            shared.apply_to(&mut applied, only_set);
            assert_eq!(applied.theme.as_deref(), Some("dark"));
            assert_eq!(applied.auto_check_updates, Some(false));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_file_gives_defaults_and_unknown_fields_are_ignored() {
        let dir = scratch("damaged");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = PreferencesStore::at(&dir);
        std::fs::write(store.path(), b"{not json").expect("write");
        assert_eq!(store.load(), Preferences::default());
        let (damaged, problem) = store.load_reported();
        assert_eq!(damaged, Preferences::default());
        assert_eq!(problem, Some(PreferencesProblem::Unreadable));
        std::fs::write(store.path(), br#"{"theme":"dark","future":1}"#).expect("write");
        let (unknown, problem) = store.load_reported();
        assert_eq!(unknown.theme.as_deref(), Some("dark"));
        assert_eq!(
            problem, None,
            "a field this build does not know is not damage"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_file_is_not_reported_as_a_problem() {
        let store = PreferencesStore::at(scratch("absent"));
        let (preferences, problem) = store.load_reported();
        assert_eq!(preferences, Preferences::default());
        assert_eq!(problem, None);
    }

    #[test]
    fn a_keymap_of_the_wrong_shape_is_reported_rather_than_guessed_at() {
        let dir = scratch("keymap-damaged");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = PreferencesStore::at(&dir);
        std::fs::write(
            store.path(),
            br#"{"theme":"light","keymap":{"windows":[{"action":7}]}}"#,
        )
        .expect("write");
        let (preferences, problem) = store.load_reported();
        assert_eq!(problem, Some(PreferencesProblem::Unreadable));
        assert_eq!(preferences, Preferences::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keymaps_are_kept_per_platform() {
        let mut keymap = KeymapPreferences::default();
        assert!(keymap.is_empty());
        keymap.set_for_platform(
            "macos",
            vec![KeymapEntry::new(
                "palette.open",
                "shell",
                Some("cmd-shift-k".to_owned()),
            )],
        );
        keymap.set_for_platform("linux", Vec::new());
        assert!(!keymap.is_empty());
        assert_eq!(keymap.for_platform("macos").len(), 1);
        assert_eq!(
            keymap.for_platform("macos")[0].keystroke.as_deref(),
            Some("cmd-shift-k")
        );
        assert!(keymap.for_platform("linux").is_empty());
        assert!(
            keymap.for_platform("windows").is_empty(),
            "another platform's bindings are not leaked"
        );
        keymap.set_for_platform("macos", Vec::new());
        assert!(keymap.is_empty());
    }

    #[test]
    fn connection_defaults_are_absent_until_the_user_changes_one() {
        // Nothing saved: the documented 30 seconds / 3 probes / 20 seconds apply, and
        // the file says nothing rather than restating them.
        let store = PreferencesStore::at(scratch("connection-missing"));
        let preferences = store.load();
        assert_eq!(preferences.connection, None);
        let defaults = preferences.connection.unwrap_or_default();
        assert_eq!(defaults.keepalive_interval_secs(), 30);
        assert_eq!(defaults.keepalive_max_misses(), 3);
        assert_eq!(defaults.connect_timeout_secs(), 20);
        let policy = defaults.policy();
        assert_eq!(
            policy.keepalive_interval(),
            Some(std::time::Duration::from_secs(30))
        );
        assert_eq!(policy.keepalive_max(), 3);
        assert_eq!(policy.connect_timeout(), std::time::Duration::from_secs(20));
        assert_eq!(
            policy.inactivity_timeout(),
            None,
            "a healthy idle session is not closed for silence"
        );
    }

    #[test]
    fn connection_defaults_round_trip_and_a_host_without_one_inherits_them() {
        let dir = scratch("connection-round-trip");
        let store = PreferencesStore::at(&dir);
        let defaults = ConnectionDefaults::new(90, 6, 45).expect("valid defaults");
        store
            .save(&Preferences {
                connection: Some(defaults),
                ..Preferences::default()
            })
            .expect("saves");
        let loaded = store.load();
        assert_eq!(loaded.connection, Some(defaults));
        let json = std::fs::read_to_string(store.path()).expect("the file is readable");
        assert!(json.contains("\"keepalive_interval_secs\": 90"), "{json}");

        // A host record that states nothing is dialled with these values.
        let host =
            shellune_core::HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("valid host");
        let policy = host.connection_policy(defaults);
        assert_eq!(
            policy.keepalive_interval(),
            Some(std::time::Duration::from_secs(90))
        );
        assert_eq!(policy.keepalive_max(), 6);
        assert_eq!(policy.connect_timeout(), std::time::Duration::from_secs(45));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unusable_connection_default_is_reported_rather_than_applied() {
        let dir = scratch("connection-damaged");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = PreferencesStore::at(&dir);
        for text in [
            // A probe count of 0 would mean no silent connection is ever noticed.
            br#"{"connection":{"keepalive_max_misses":0}}"#.as_slice(),
            // A deadline of 0 would leave every attempt without one.
            br#"{"connection":{"connect_timeout_secs":0}}"#.as_slice(),
            // An interval this build cannot honour is not clamped into something else.
            br#"{"connection":{"keepalive_interval_secs":99999}}"#.as_slice(),
            // A value that is not a number at all.
            br#"{"connection":{"keepalive_interval_secs":"soon"}}"#.as_slice(),
        ] {
            std::fs::write(store.path(), text).expect("write");
            let (preferences, problem) = store.load_reported();
            assert_eq!(
                preferences,
                Preferences::default(),
                "the file is not half applied: {}",
                String::from_utf8_lossy(text)
            );
            assert_eq!(
                problem,
                Some(PreferencesProblem::Unreadable),
                "the user is told their connection defaults were not applied: {}",
                String::from_utf8_lossy(text)
            );
        }

        // A missing field inside the record keeps the documented default for that field.
        std::fs::write(
            store.path(),
            br#"{"connection":{"keepalive_interval_secs":0}}"#,
        )
        .expect("write");
        let (preferences, problem) = store.load_reported();
        assert_eq!(problem, None);
        let defaults = preferences.connection.expect("the record was read");
        assert_eq!(defaults.keepalive_interval_secs(), 0);
        assert_eq!(defaults.keepalive_max_misses(), 3);
        assert_eq!(defaults.connect_timeout_secs(), 20);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_security_and_auto_reconnect_preferences_sync_while_sftp_layout_stays_local() {
        let defaults = Preferences::default();
        assert_eq!(defaults.ssh_security_profile(), SshSecurityProfile::Modern);
        assert!(!defaults.auto_reconnect().enabled);
        assert!((defaults.terminal_line_height() - DEFAULT_TERMINAL_LINE_HEIGHT).abs() < 1e-6);
        assert_eq!(defaults.terminal_cursor_style(), "block");
        assert!(defaults.terminal_cursor_blink());
        assert_eq!(defaults.terminal_scrollback(), DEFAULT_TERMINAL_SCROLLBACK);
        assert!(!defaults.terminal_copy_on_select());
        assert_eq!(defaults.terminal_right_click(), "context_menu");
        assert!(defaults.local_show_hidden());
        assert!(defaults.remote_show_hidden());

        let local = Preferences {
            files_dock_width: Some(460.0),
            files_dual_pane: Some(true),
            local_show_hidden: Some(false),
            remote_show_hidden: Some(false),
            ..Preferences::default()
        };
        let remote = Preferences {
            ssh_security_profile: Some(SshSecurityProfile::StrictPostQuantum),
            auto_reconnect: Some(AutoReconnectConfig {
                enabled: true,
                max_attempts: 6,
                initial_delay_secs: 2,
                max_delay_secs: 30,
            }),
            terminal_font_family: Some("Fira Code".to_owned()),
            terminal_cjk_font_family: Some("PingFang SC".to_owned()),
            terminal_line_height: Some(1.4),
            terminal_cursor_style: Some("underline".to_owned()),
            terminal_cursor_blink: Some(false),
            terminal_scrollback: Some(50_000),
            terminal_copy_on_select: Some(true),
            terminal_right_click: Some("paste".to_owned()),
            files_dock_width: Some(300.0),
            files_dual_pane: Some(false),
            local_show_hidden: Some(true),
            remote_show_hidden: Some(true),
            ..Preferences::default()
        };

        let shared = crate::portable::SharedPreferences::from_preferences(&remote);
        let shared_json = serde_json::to_string(&shared).expect("encodes shared");
        assert!(
            shared_json.contains("ssh_security_profile"),
            "{shared_json}"
        );
        assert!(shared_json.contains("auto_reconnect"), "{shared_json}");
        assert!(
            shared_json.contains("terminal_font_family"),
            "{shared_json}"
        );
        assert!(
            shared_json.contains("terminal_copy_on_select"),
            "{shared_json}"
        );
        assert!(!shared_json.contains("files_dock_width"), "{shared_json}");
        assert!(!shared_json.contains("files_dual_pane"), "{shared_json}");
        assert!(!shared_json.contains("local_show_hidden"), "{shared_json}");
        assert!(!shared_json.contains("remote_show_hidden"), "{shared_json}");

        for only_set in [true, false] {
            let mut applied = local.clone();
            shared.apply_to(&mut applied, only_set);
            assert_eq!(
                applied.ssh_security_profile,
                Some(SshSecurityProfile::StrictPostQuantum)
            );
            assert_eq!(applied.terminal_font_family.as_deref(), Some("Fira Code"));
            assert_eq!(applied.terminal_copy_on_select, Some(true));
            assert_eq!(applied.files_dock_width, Some(460.0));
            assert_eq!(applied.files_dual_pane, Some(true));
            assert_eq!(applied.local_show_hidden, Some(false));
            assert_eq!(applied.remote_show_hidden, Some(false));
        }
    }

    #[test]
    fn monitor_history_and_highlight_preferences_default_clamp_and_stay_device_local() {
        let defaults = Preferences::default();
        assert!(defaults.monitor_enabled());
        assert!(defaults.monitor_resources_enabled());
        assert!(defaults.monitor_processes_enabled());
        assert!(defaults.monitor_ports_enabled());
        assert!(defaults.monitor_containers_enabled());
        assert!(defaults.monitor_services_enabled());
        assert!(defaults.monitor_any_enabled());
        assert_eq!(
            defaults.monitor_interval_secs(),
            DEFAULT_MONITOR_INTERVAL_SECS
        );
        assert!(defaults.command_history_enabled());
        assert!(defaults.inline_history_suggestions_enabled());
        assert!(defaults.path_completion_enabled());
        assert_eq!(
            defaults.history_suggest_min_len(),
            DEFAULT_HISTORY_SUGGEST_MIN_LEN
        );
        assert_eq!(
            defaults.history_suggest_max_len(),
            DEFAULT_HISTORY_SUGGEST_MAX_LEN
        );
        assert!(defaults.custom_highlight_rules().is_empty());

        // Master switch off disables monitor_any_enabled even if sub-toggles stay on.
        let master_off = Preferences {
            monitor_enabled: Some(false),
            monitor_resources_enabled: Some(true),
            monitor_interval_secs: Some(0),
            history_suggest_min_len: Some(0),
            history_suggest_max_len: Some(9_999),
            ..Preferences::default()
        };
        assert!(!master_off.monitor_any_enabled());
        assert!(master_off.monitor_resources_enabled());
        assert_eq!(
            master_off.monitor_interval_secs(),
            MIN_MONITOR_INTERVAL_SECS
        );
        assert_eq!(
            master_off.history_suggest_min_len(),
            MIN_HISTORY_SUGGEST_MIN_LEN
        );
        assert_eq!(
            master_off.history_suggest_max_len(),
            MAX_HISTORY_SUGGEST_MAX_LEN
        );

        // All sub-toggles off disables monitor_any_enabled even if master switch is on.
        let all_sub_off = Preferences {
            monitor_enabled: Some(true),
            monitor_resources_enabled: Some(false),
            monitor_processes_enabled: Some(false),
            monitor_ports_enabled: Some(false),
            monitor_containers_enabled: Some(false),
            monitor_services_enabled: Some(false),
            monitor_interval_secs: Some(999),
            ..Preferences::default()
        };
        assert!(!all_sub_off.monitor_any_enabled());
        assert_eq!(
            all_sub_off.monitor_interval_secs(),
            MAX_MONITOR_INTERVAL_SECS
        );

        // Device-local: never exported into SharedPreferences and never overwritten by sync.
        let rule = CustomHighlightRule::new(
            "Timeout",
            "ETIMEDOUT",
            false,
            shellune_core::HighlightColorSlot::Yellow,
            shellune_core::HighlightScope::Global,
        )
        .expect("rule");
        let local = Preferences {
            theme: Some("light".to_owned()),
            monitor_enabled: Some(false),
            monitor_resources_enabled: Some(false),
            monitor_processes_enabled: Some(true),
            monitor_ports_enabled: Some(false),
            monitor_containers_enabled: Some(false),
            monitor_services_enabled: Some(true),
            monitor_interval_secs: Some(10),
            command_history_enabled: Some(false),
            inline_history_suggestions_enabled: Some(false),
            path_completion_enabled: Some(false),
            history_suggest_min_len: Some(4),
            history_suggest_max_len: Some(128),
            custom_highlight_rules: Some(vec![rule.clone()]),
            ..Preferences::default()
        };
        let remote = Preferences {
            theme: Some("dark".to_owned()),
            monitor_enabled: Some(true),
            monitor_resources_enabled: Some(true),
            monitor_processes_enabled: Some(false),
            monitor_ports_enabled: Some(true),
            monitor_containers_enabled: Some(true),
            monitor_services_enabled: Some(false),
            monitor_interval_secs: Some(2),
            command_history_enabled: Some(true),
            inline_history_suggestions_enabled: Some(true),
            path_completion_enabled: Some(true),
            history_suggest_min_len: Some(1),
            history_suggest_max_len: Some(512),
            custom_highlight_rules: Some(Vec::new()),
            ..Preferences::default()
        };

        let shared = crate::portable::SharedPreferences::from_preferences(&remote);
        let shared_json = serde_json::to_string(&shared).expect("encodes shared");
        for field in [
            "monitor_enabled",
            "monitor_resources_enabled",
            "monitor_processes_enabled",
            "monitor_ports_enabled",
            "monitor_containers_enabled",
            "monitor_services_enabled",
            "monitor_interval_secs",
            "command_history_enabled",
            "inline_history_suggestions_enabled",
            "path_completion_enabled",
            "history_suggest_min_len",
            "history_suggest_max_len",
            "custom_highlight_rules",
        ] {
            assert!(
                !shared_json.contains(field),
                "{field} leaked into SharedPreferences: {shared_json}"
            );
        }

        for only_set in [true, false] {
            let mut applied = local.clone();
            shared.apply_to(&mut applied, only_set);
            assert_eq!(applied.theme.as_deref(), Some("dark"));
            assert_eq!(applied.monitor_enabled, Some(false));
            assert_eq!(applied.monitor_resources_enabled, Some(false));
            assert_eq!(applied.monitor_processes_enabled, Some(true));
            assert_eq!(applied.monitor_ports_enabled, Some(false));
            assert_eq!(applied.monitor_containers_enabled, Some(false));
            assert_eq!(applied.monitor_services_enabled, Some(true));
            assert_eq!(applied.monitor_interval_secs, Some(10));
            assert_eq!(applied.command_history_enabled, Some(false));
            assert_eq!(applied.inline_history_suggestions_enabled, Some(false));
            assert_eq!(applied.path_completion_enabled, Some(false));
            assert_eq!(applied.history_suggest_min_len, Some(4));
            assert_eq!(applied.history_suggest_max_len, Some(128));
            assert_eq!(
                applied.custom_highlight_rules(),
                std::slice::from_ref(&rule)
            );
        }
    }

    #[test]
    fn workbench_density_drawer_and_pill_preferences_default_preserve_legacy_and_classify_correctly()
     {
        let defaults = Preferences::default();
        assert_eq!(defaults.ui_density(), "auto");
        assert_eq!(defaults.workbench_left_mode(), "expanded");
        assert_eq!(defaults.terminal_padding(), "regular");
        assert!(!defaults.bottom_drawer_open());
        assert!((defaults.bottom_drawer_height() - DEFAULT_BOTTOM_DRAWER_HEIGHT).abs() < 1e-6);
        assert_eq!(defaults.bottom_drawer_tab(), "transfers");
        assert!(defaults.monitor_status_pill());

        // Clamping and legacy sidebar_collapsed fallback.
        let clamped = Preferences {
            sidebar_collapsed: Some(true),
            bottom_drawer_height: Some(10.0),
            ..Preferences::default()
        };
        assert_eq!(clamped.workbench_left_mode(), "rail");
        assert!((clamped.bottom_drawer_height() - MIN_BOTTOM_DRAWER_HEIGHT).abs() < 1e-6);

        let too_tall = Preferences {
            bottom_drawer_height: Some(9_999.0),
            ..Preferences::default()
        };
        assert!((too_tall.bottom_drawer_height() - MAX_BOTTOM_DRAWER_HEIGHT).abs() < 1e-6);

        // Existing Preferences JSON without the 7 new fields loads cleanly and preserves text_size.
        let dir = scratch("workbench-legacy");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = PreferencesStore::at(&dir);
        let legacy =
            "{\n  \"theme\": \"dark\",\n  \"text_size\": 115,\n  \"sidebar_collapsed\": true\n}";
        std::fs::write(store.path(), legacy).expect("writes legacy");
        let (loaded, problem) = store.load_reported();
        assert_eq!(problem, None);
        assert_eq!(loaded.text_size, Some(115));
        assert_eq!(loaded.ui_density, None);
        assert_eq!(loaded.ui_density(), "auto");
        assert_eq!(loaded.workbench_left_mode, None);
        assert_eq!(loaded.workbench_left_mode(), "rail");
        assert_eq!(loaded.terminal_padding, None);
        assert_eq!(loaded.terminal_padding(), "regular");
        assert_eq!(loaded.bottom_drawer_open, None);
        assert_eq!(loaded.bottom_drawer_height, None);
        assert_eq!(loaded.bottom_drawer_tab, None);
        assert_eq!(loaded.monitor_status_pill, None);
        assert!(loaded.monitor_status_pill());
        store.save(&loaded).expect("rewrites unchanged");
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("reads"),
            legacy
        );
        let _ = std::fs::remove_dir_all(dir);

        // Portable vs device-local classification:
        // - ui_density and terminal_padding travel in PlatformData (not SharedPreferences).
        // - workbench_left_mode, bottom_drawer_*, monitor_status_pill stay device-local
        //   (excluded from both SharedPreferences and PlatformData).
        let remote = Preferences {
            theme: Some("dark".to_owned()),
            text_size: Some(115),
            ui_density: Some("compact".to_owned()),
            terminal_padding: Some("relaxed".to_owned()),
            workbench_left_mode: Some("hidden".to_owned()),
            bottom_drawer_open: Some(true),
            bottom_drawer_height: Some(300.0),
            bottom_drawer_tab: Some("history".to_owned()),
            monitor_status_pill: Some(false),
            ..Preferences::default()
        };
        let shared = crate::portable::SharedPreferences::from_preferences(&remote);
        let shared_json = serde_json::to_string(&shared).expect("encodes shared");
        for field in [
            "ui_density",
            "terminal_padding",
            "workbench_left_mode",
            "bottom_drawer_open",
            "bottom_drawer_height",
            "bottom_drawer_tab",
            "monitor_status_pill",
        ] {
            assert!(
                !shared_json.contains(field),
                "{field} leaked into SharedPreferences: {shared_json}"
            );
        }

        let platform_state = crate::portable::LocalState {
            preferences: remote.clone(),
            ..crate::portable::LocalState::default()
        };
        let platform = crate::portable::PlatformData::from_local(
            &platform_state,
            crate::portable::Platform::Windows,
        );
        assert_eq!(platform.ui_density.as_deref(), Some("compact"));
        assert_eq!(platform.terminal_padding.as_deref(), Some("relaxed"));
        let platform_json = serde_json::to_string(&platform).expect("encodes platform");
        assert!(platform_json.contains("ui_density"), "{platform_json}");
        assert!(
            platform_json.contains("terminal_padding"),
            "{platform_json}"
        );
        for device_local in [
            "workbench_left_mode",
            "bottom_drawer_open",
            "bottom_drawer_height",
            "bottom_drawer_tab",
            "monitor_status_pill",
        ] {
            assert!(
                !platform_json.contains(device_local),
                "{device_local} leaked into PlatformData: {platform_json}"
            );
        }
    }

    #[test]
    fn ui_theme_preset_round_trips_and_syncs_via_shared_preferences() {
        let dir = scratch("ui-theme-preset");
        let store = PreferencesStore::at(&dir);
        let prefs = Preferences {
            theme: Some("system".to_owned()),
            ui_theme_preset: Some("catppuccin_mocha".to_owned()),
            ..Preferences::default()
        };
        store.save(&prefs).expect("saves preferences");
        let (loaded, problem) = store.load_reported();
        assert_eq!(problem, None);
        assert_eq!(loaded.ui_theme_preset(), Some("catppuccin_mocha"));
        let _ = std::fs::remove_dir_all(&dir);

        // SharedPreferences carries ui_theme_preset across devices.
        let shared = crate::portable::SharedPreferences::from_preferences(&prefs);
        assert_eq!(shared.ui_theme_preset.as_deref(), Some("catppuccin_mocha"));
        let shared_json = serde_json::to_string(&shared).expect("encodes shared");
        assert!(shared_json.contains("ui_theme_preset"), "{shared_json}");

        let mut target = Preferences::default();
        shared.apply_to(&mut target, true);
        assert_eq!(target.ui_theme_preset(), Some("catppuccin_mocha"));

        // Merge with unset ui_theme_preset preserves local choice; replacement clears it.
        let empty_shared = crate::portable::SharedPreferences::default();
        empty_shared.apply_to(&mut target, true);
        assert_eq!(target.ui_theme_preset(), Some("catppuccin_mocha"));
        empty_shared.apply_to(&mut target, false);
        assert_eq!(target.ui_theme_preset(), None);

        // Legacy preferences without ui_theme_preset default cleanly to None.
        let legacy: Preferences =
            serde_json::from_str(r#"{"theme":"light"}"#).expect("parses legacy");
        assert_eq!(legacy.ui_theme_preset, None);
        assert_eq!(legacy.ui_theme_preset(), None);
    }
}
