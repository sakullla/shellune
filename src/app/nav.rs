//! Destination model for the navigation rail (R12).
//!
//! Three pages are navigated: the hosts home (local shells and saved servers are
//! one list, they only connect differently), the open terminals, and the settings.
//! Transfers and forwards remain destinations of the model but open as tools of a
//! host or a session. The list is a model, not a layout: a future layout can render it
//! as a rail, a tab strip or a palette without touching the destinations.
//!
//! Shortcut labels are platform-specific on purpose: a macOS build shows and
//! binds ⌘1 while Windows and Linux show Ctrl+1, which is the convention users of
//! each system expect.

use crate::app::copy::Strings;

/// The platforms whose keyboard convention the shell follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// Windows.
    Windows,
    /// macOS.
    MacOs,
    /// Linux.
    Linux,
}

impl Platform {
    /// The platform this binary was built for.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// Stable identifier of the platform, written next to saved key bindings.
    ///
    /// Bindings are kept per platform because Ctrl and Cmd are different keys: a
    /// combination that is free on Windows may belong to the system on macOS.
    pub fn id(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
        }
    }

    /// Prefix accepted by the GPUI keymap for this platform.
    pub fn keystroke_modifier(self) -> &'static str {
        match self {
            Self::MacOs => "cmd",
            Self::Windows | Self::Linux => "ctrl",
        }
    }

    /// Keystroke that opens a new local shell, in the GPUI keymap syntax.
    ///
    /// Ctrl+T alone belongs to programs running in the terminal on Windows and
    /// Linux, so the shifted form is used there, as other terminals do.
    pub fn new_shell_keystroke(self) -> &'static str {
        match self {
            Self::MacOs => "cmd-t",
            Self::Windows | Self::Linux => "ctrl-shift-t",
        }
    }

    /// Keystroke that opens the command palette.
    ///
    /// Shifted on every platform: Ctrl+P is the shell's "previous command".
    pub fn palette_keystroke(self) -> &'static str {
        match self {
            Self::MacOs => "cmd-shift-p",
            Self::Windows | Self::Linux => "ctrl-shift-p",
        }
    }

    /// Keystroke that closes the session on screen.
    ///
    /// Ctrl+W alone deletes a word in the shell, so the shifted form is used outside
    /// macOS, as other terminals do.
    pub fn close_tab_keystroke(self) -> &'static str {
        match self {
            Self::MacOs => "cmd-w",
            Self::Windows | Self::Linux => "ctrl-shift-w",
        }
    }

    /// Keystrokes that select the next and the previous tab.
    pub fn tab_cycle_keystrokes(self) -> (&'static str, &'static str) {
        match self {
            Self::MacOs => ("cmd-shift-]", "cmd-shift-["),
            Self::Windows | Self::Linux => ("ctrl-tab", "ctrl-shift-tab"),
        }
    }

    /// Keystroke that searches the pane that has the keyboard (R1).
    ///
    /// ⌘F is the find shortcut a macOS user already knows and no shell program reads
    /// it. Ctrl+F moves the cursor forward in a shell, so Windows and Linux take the
    /// shifted form, as their other terminals do.
    pub fn search_keystroke(self) -> &'static str {
        match self {
            Self::MacOs => "cmd-f",
            Self::Windows | Self::Linux => "ctrl-shift-f",
        }
    }

    /// Modifier of the shortcuts that jump straight to tab 1-9 (R6).
    ///
    /// Top-level pages live on the shifted command digits (`Cmd/Ctrl+Shift+1..3`),
    /// leaving `Cmd+1..9` (macOS) and `Ctrl+1..9` (Windows/Linux) for tabs like
    /// browsers and modern terminals.
    pub fn tab_jump_modifier(self) -> &'static str {
        match self {
            Self::MacOs => "cmd",
            Self::Windows | Self::Linux => "ctrl",
        }
    }
}

/// One top-level place in the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    /// Shells running on this machine.
    LocalShells,
    /// Saved SSH hosts and their settings.
    Hosts,
    /// Every open terminal, local or remote.
    Sessions,
    /// Upload and download tasks.
    Transfers,
    /// Local, remote and dynamic forwarding rules.
    Forwards,
    /// Appearance, language, terminal and data settings.
    Settings,
    /// Full-screen AI chat and troubleshooting workspace (R1).
    Ai,
    /// Full-screen Runbook notes knowledge workspace (R1, R5).
    Notes,
    /// Full-screen monitor of the active session. Reached from its side panel, never
    /// listed among the pages (R8).
    Monitor,
    /// Non-blocking Batch task center workspace (R2).
    Batch,
    /// Non-blocking Session Logs workspace (R2).
    Logs,
}

impl Destination {
    /// Every destination. Each has its own focus handle.
    pub const ALL: [Self; 11] = [
        Self::LocalShells,
        Self::Hosts,
        Self::Sessions,
        Self::Transfers,
        Self::Forwards,
        Self::Settings,
        Self::Ai,
        Self::Notes,
        Self::Monitor,
        Self::Batch,
        Self::Logs,
    ];

    /// The pages a user moves between: the hosts home (local shells and saved
    /// servers in one list), the open terminals, and the settings. Transfers and
    /// forwards are tools of a host or a session, opened from there; the old session
    /// list repeated the terminal tabs and is gone.
    pub const PAGES: [Self; 3] = [Self::Hosts, Self::LocalShells, Self::Settings];

    /// Top-level pages visible to navigation surfaces such as the Command Palette,
    /// including full-screen AI and Notes workspaces only when their modules are enabled.
    #[must_use]
    pub fn visible_pages(ai_enabled: bool, notes_enabled: bool) -> Vec<Self> {
        let mut pages = Vec::with_capacity(5);
        pages.push(Self::Hosts);
        pages.push(Self::LocalShells);
        if ai_enabled {
            pages.push(Self::Ai);
        }
        if notes_enabled {
            pages.push(Self::Notes);
        }
        pages.push(Self::Settings);
        pages
    }

    /// Position in [`Destination::ALL`].
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|destination| *destination == self)
            .unwrap_or(0)
    }

    /// Whether this destination is one of [`Destination::PAGES`].
    #[cfg(test)]
    pub fn is_page(self) -> bool {
        Self::PAGES.contains(&self)
    }

    /// Destination name in the current language.
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::LocalShells => strings.nav_local,
            Self::Hosts => strings.nav_hosts,
            Self::Sessions => strings.nav_sessions,
            Self::Transfers => strings.nav_transfers,
            Self::Forwards => strings.nav_forwards,
            Self::Settings => crate::app::copy::ux().settings_title,
            Self::Ai => crate::app::copy::shared().nav_ai,
            Self::Notes => crate::app::copy::shared().nav_notes,
            Self::Monitor => {
                crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::current())
                    .panel_title
            }
            Self::Batch => {
                crate::app::copy::ux_for(crate::app::copy::Locale::current()).batch_center_open
            }
            Self::Logs => crate::app::copy::workbench_ux::workbench_ux_for(
                crate::app::copy::Locale::current(),
            )
            .nav_logs_label,
        }
    }

    /// One-line description of what the destination holds.
    pub fn summary(self, strings: &Strings) -> &'static str {
        match self {
            Self::LocalShells => strings.nav_local_summary,
            Self::Hosts => strings.nav_hosts_summary,
            Self::Sessions => strings.nav_sessions_summary,
            Self::Transfers => strings.nav_transfers_summary,
            Self::Forwards => strings.nav_forwards_summary,
            Self::Settings => crate::app::copy::ux().settings_summary,
            Self::Ai => crate::app::copy::shared().nav_ai_summary,
            Self::Notes => crate::app::copy::shared().nav_notes_summary,
            Self::Monitor => {
                crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::current())
                    .palette_open_monitor_detail
            }
            Self::Batch => {
                crate::app::copy::ux_for(crate::app::copy::Locale::current()).batch_center_open_hint
            }
            Self::Logs => crate::app::copy::workbench_ux::workbench_ux_for(
                crate::app::copy::Locale::current(),
            )
            .nav_logs_summary,
        }
    }

    /// Debug selector of the navigation entry, used by the layout tests.
    #[cfg(test)]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::LocalShells => "nav.local",
            Self::Hosts => "nav.hosts",
            Self::Sessions => "nav.sessions",
            Self::Transfers => "nav.transfers",
            Self::Forwards => "nav.forwards",
            Self::Settings => "nav.settings",
            Self::Ai => "nav.ai",
            Self::Notes => "nav.notes",
            Self::Monitor => "nav.monitor",
            Self::Batch => "nav.batch",
            Self::Logs => "nav.logs",
        }
    }

    /// Digit shown in the shortcut, one-based: the place among
    /// [`Destination::PAGES`]. A tool destination has none and reports 0.
    pub fn shortcut_digit(self) -> usize {
        Self::PAGES
            .iter()
            .position(|page| *page == self)
            .map_or(0, |index| index + 1)
    }

    /// Keystroke string accepted by [`gpui::KeyBinding::new`].
    ///
    /// Top-level destinations use `Cmd/Ctrl+Shift+1..3` so `Cmd/Ctrl+1..9` stay free
    /// for direct tab switching (R6). The readable label of the same shortcut is the
    /// key map's job: it knows the binding in force, which may no longer be this
    /// default (R5).
    pub fn keystroke(self, platform: Platform) -> String {
        format!(
            "{}-shift-{}",
            platform.keystroke_modifier(),
            self.shortcut_digit()
        )
    }

    fn page_index(self) -> usize {
        Self::PAGES
            .iter()
            .position(|page| *page == self)
            .unwrap_or(0)
    }

    /// The next page, wrapping around, for the "next section" shortcut.
    pub fn next(self) -> Self {
        Self::PAGES[(self.page_index() + 1) % Self::PAGES.len()]
    }

    /// The previous page, wrapping around.
    pub fn previous(self) -> Self {
        Self::PAGES[(self.page_index() + Self::PAGES.len() - 1) % Self::PAGES.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_destinations_have_unique_indices_and_selectors() {
        for (idx, dest) in Destination::ALL.iter().enumerate() {
            assert_eq!(dest.index(), idx);
            assert!(!dest.debug_selector().is_empty());
        }
        assert_eq!(
            Destination::PAGES,
            [
                Destination::Hosts,
                Destination::LocalShells,
                Destination::Settings,
            ]
        );
        assert_eq!(Destination::Ai.shortcut_digit(), 0);
        assert_eq!(Destination::Notes.shortcut_digit(), 0);
        assert_eq!(Destination::Monitor.shortcut_digit(), 0);
        assert_eq!(Destination::Batch.shortcut_digit(), 0);
        assert_eq!(Destination::Logs.shortcut_digit(), 0);
        assert!(
            !Destination::visible_pages(true, true).contains(&Destination::Monitor),
            "the monitor belongs to a session, so navigation never lists it"
        );
    }

    #[test]
    fn visible_pages_gates_ai_and_notes_by_module_flags() {
        assert_eq!(
            Destination::visible_pages(false, false),
            vec![
                Destination::Hosts,
                Destination::LocalShells,
                Destination::Settings,
            ]
        );
        assert_eq!(
            Destination::visible_pages(true, false),
            vec![
                Destination::Hosts,
                Destination::LocalShells,
                Destination::Ai,
                Destination::Settings,
            ]
        );
        assert_eq!(
            Destination::visible_pages(false, true),
            vec![
                Destination::Hosts,
                Destination::LocalShells,
                Destination::Notes,
                Destination::Settings,
            ]
        );
        assert_eq!(
            Destination::visible_pages(true, true),
            vec![
                Destination::Hosts,
                Destination::LocalShells,
                Destination::Ai,
                Destination::Notes,
                Destination::Settings,
            ]
        );
    }
}
