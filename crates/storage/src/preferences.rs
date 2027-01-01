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

use std::collections::BTreeMap;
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
/// Minimum configurable hover-to-switch tab delay in milliseconds (R7).
pub const MIN_TAB_HOVER_SWITCH_MS: u16 = 100;
/// Maximum configurable hover-to-switch tab delay in milliseconds (R7).
pub const MAX_TAB_HOVER_SWITCH_MS: u16 = 5_000;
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
    /// Interface text size in percent: 90, 100, 115, 125, 135 or 150.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_size: Option<u16>,
    /// Hosts page view mode: `"list"` (default) or `"grid"` (spacious 2–3 column view, R2).
    /// Local to this computer: excluded from `SharedPreferences` and `PlatformData`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosts_view_mode: Option<String>,
    /// Whether host search requires whole-word literal matches instead of the default
    /// fuzzy substring and pinyin matching (R1). Absent means off. Local to this computer:
    /// excluded from `SharedPreferences` and `PlatformData`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_search_exact: Option<bool>,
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
    /// The last local directory browsed for each saved host id (R4). Local to this
    /// computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_local_dirs: Option<BTreeMap<String, String>>,
    /// The last remote directory browsed for each saved host id (R4). Local to this
    /// computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_remote_dirs: Option<BTreeMap<String, String>>,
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
    /// What double-clicking a tab does: `"rename"` (default), `"duplicate"`, or `"close"`
    /// (R7). Local to this computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_double_click: Option<String>,
    /// Delay in milliseconds before hovering an inactive tab switches to it (R7).
    /// Absent or zero means off. Local to this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_hover_switch_ms: Option<u16>,
    /// What to do with saved windows on startup: `"keep"` (default), `"ask"`, or
    /// `"discard"` (R7). Local to this computer: excluded from `SharedPreferences` and sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_windows: Option<String>,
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

    /// Effective hosts page view mode: `"list"` (default) or `"grid"` (R2).
    #[must_use]
    pub fn hosts_view_mode(&self) -> &str {
        match self.hosts_view_mode.as_deref() {
            Some("grid") => "grid",
            _ => "list",
        }
    }

    /// Whether host search is in exact literal mode (defaults to `false`, R1).
    #[must_use]
    pub fn host_search_exact(&self) -> bool {
        self.host_search_exact.unwrap_or(false)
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

    /// What double-clicking a tab does (defaults to `"rename"`, R7).
    #[must_use]
    pub fn tab_double_click(&self) -> &str {
        match self.tab_double_click.as_deref() {
            Some("duplicate") => "duplicate",
            Some("close") => "close",
            _ => "rename",
        }
    }

    /// Effective hover-to-switch tab delay in milliseconds, or `None` when off (R7).
    ///
    /// A stored value outside [`MIN_TAB_HOVER_SWITCH_MS`]..=[`MAX_TAB_HOVER_SWITCH_MS`]
    /// is treated as off instead of applied.
    #[must_use]
    pub fn tab_hover_switch_ms(&self) -> Option<u16> {
        self.tab_hover_switch_ms
            .filter(|ms| (MIN_TAB_HOVER_SWITCH_MS..=MAX_TAB_HOVER_SWITCH_MS).contains(ms))
    }

    /// What startup does with saved windows: `"keep"` (default), `"ask"` or `"discard"` (R7).
    #[must_use]
    pub fn restore_windows(&self) -> &str {
        match self.restore_windows.as_deref() {
            Some("ask") => "ask",
            Some("discard") => "discard",
            _ => "keep",
        }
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
