//! The command palette: one searchable list of everything the window can do.
//!
//! A terminal user spends most of the time with the keyboard on a shell; going to the
//! sidebar to switch a session, start another shell or connect to a saved host breaks
//! that. The palette gathers those destinations behind one shortcut, the way other
//! terminals offer a profile or connection selector: open sessions, local shells,
//! saved hosts, the five pages and the window settings, filtered as the user types.
//!
//! This module is render-independent: it holds the entries and the ranking, so the
//! matching rules can be tested without a window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use shellune_core::{HostId, NoteId, SessionId, SnippetId};

use crate::app::icons::Icon;
use crate::app::nav::Destination;

/// Device-local file name for palette usage frequency/recency ranking (R11, R12).
/// Never included in portable backups or WebDAV sync.
pub const FRECENCY_FILE_NAME: &str = "palette-frecency.tsv";
const FRECENCY_MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FrecencyRecord {
    uses: u32,
    last_used_secs: u64,
}

/// Device-local frequency + recency tracker for command palette ranking (R11, R12).
#[derive(Clone, Debug, Default)]
pub struct FrecencyStore {
    path: Option<PathBuf>,
    entries: HashMap<String, FrecencyRecord>,
}

impl FrecencyStore {
    /// Loads or initializes the device-local frecency store inside `root`.
    #[must_use]
    pub fn load_from_dir(root: &Path) -> Self {
        let path = root.join(FRECENCY_FILE_NAME);
        let mut entries = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                let mut parts = line.split('\t');
                let (Some(key), Some(uses_str), Some(last_str)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                if key.is_empty() {
                    continue;
                }
                let Ok(uses) = uses_str.parse::<u32>() else {
                    continue;
                };
                let Ok(last_used_secs) = last_str.parse::<u64>() else {
                    continue;
                };
                if uses > 0 {
                    entries.insert(
                        key.to_owned(),
                        FrecencyRecord {
                            uses,
                            last_used_secs,
                        },
                    );
                }
            }
        }
        Self {
            path: Some(path),
            entries,
        }
    }

    /// Records one execution of `command` at the current system timestamp and persists
    /// best-effort to the device-local file.
    pub fn record(&mut self, command: Command) {
        self.record_at(command, now_unix_secs());
    }

    /// Records one execution of `command` at an explicit timestamp (deterministic for tests).
    pub fn record_at(&mut self, command: Command, now_secs: u64) {
        let Some(key) = frecency_key(command) else {
            return;
        };
        let entry = self.entries.entry(key).or_default();
        entry.uses = entry.uses.saturating_add(1);
        entry.last_used_secs = entry.last_used_secs.max(now_secs);
        self.trim();
        self.save();
    }

    /// Returns a bounded frecency boost (`0..=15`) for `command` at `now_secs`.
    #[must_use]
    pub fn boost_at(&self, command: Command, now_secs: u64) -> u32 {
        if self.entries.is_empty() {
            return 0;
        }
        let Some(key) = frecency_key(command) else {
            return 0;
        };
        let Some(record) = self.entries.get(&key) else {
            return 0;
        };
        if record.uses == 0 {
            return 0;
        }
        let age_secs = now_secs.saturating_sub(record.last_used_secs);
        let recency = if age_secs <= 3_600 {
            6
        } else if age_secs <= 86_400 {
            4
        } else if age_secs <= 7 * 86_400 {
            2
        } else {
            1
        };
        let freq = record.uses.min(9);
        (recency + freq).min(15)
    }

    fn trim(&mut self) {
        if self.entries.len() <= FRECENCY_MAX_ENTRIES {
            return;
        }
        let mut keys: Vec<(String, u64, u32)> = self
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.last_used_secs, v.uses))
            .collect();
        keys.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
        let drop_count = self.entries.len().saturating_sub(FRECENCY_MAX_ENTRIES);
        for (key, _, _) in keys.into_iter().take(drop_count) {
            self.entries.remove(&key);
        }
    }

    fn save(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let mut out = String::new();
        for (k, v) in &self.entries {
            if k.contains('\t') || k.contains('\n') || k.contains('\r') {
                continue;
            }
            out.push_str(k);
            out.push('\t');
            out.push_str(&v.uses.to_string());
            out.push('\t');
            out.push_str(&v.last_used_secs.to_string());
            out.push('\n');
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("tsv.tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Stable device-local key representing a palette command for frecency tracking.
#[must_use]
pub fn frecency_key(command: Command) -> Option<String> {
    Some(match command {
        Command::Connect(id) => format!("host:{id}"),
        Command::InsertSnippet(id) | Command::RunSnippet(id) => format!("snippet:{id}"),
        Command::OpenNote(id) => format!("note:{id}"),
        Command::Shell(idx) => format!("shell:{idx}"),
        Command::GoTo(dest) => format!("goto:{dest:?}"),
        Command::ToggleFavorite(id) => format!("fav:{id}"),
        Command::NewHost => "action:new_host".to_owned(),
        Command::NewWindow => "action:new_window".to_owned(),
        Command::ImportSshConfig => "action:import_ssh_config".to_owned(),
        Command::OpenVault => "action:open_vault".to_owned(),
        Command::NewVaultCredential => "action:new_vault_credential".to_owned(),
        Command::GenerateSshKey => "action:generate_ssh_key".to_owned(),
        Command::ImportSshKey => "action:import_ssh_key".to_owned(),
        Command::OpenHostTrust => "action:open_host_trust".to_owned(),
        Command::LockVault => "action:lock_vault".to_owned(),
        Command::UnlockVault => "action:unlock_vault".to_owned(),
        Command::QuickConnect => "action:quick_connect".to_owned(),
        Command::ManageSnippets => "action:manage_snippets".to_owned(),
        Command::NewSnippet => "action:new_snippet".to_owned(),
        Command::OpenNotes => "action:open_notes".to_owned(),
        Command::NewNote => "action:new_note".to_owned(),
        Command::ToggleNotesPanel => "action:toggle_notes_panel".to_owned(),
        Command::ToggleMonitorPanel => "action:toggle_monitor_panel".to_owned(),
        Command::OpenCommandHistory => "action:command_history".to_owned(),
        Command::CustomHighlights => "action:custom_highlights".to_owned(),
        Command::ToggleSnippetQuickBar => "action:toggle_snippet_quick_bar".to_owned(),
        Command::OpenAiAssistant => "action:open_ai".to_owned(),
        Command::AskAiWithSelection => "action:ask_ai_selection".to_owned(),
        Command::OpenMcpSettings => "action:open_mcp_settings".to_owned(),
        Command::ToggleMcpServer => "action:toggle_mcp_server".to_owned(),
        Command::CopyMcpConfig => "action:copy_mcp_config".to_owned(),
        Command::OpenTransfers => "action:open_transfers".to_owned(),
        Command::OpenLayoutTemplates => "action:layout_templates".to_owned(),
        Command::OpenBatchTasks => "action:open_batch_tasks".to_owned(),
        Command::SplitRight => "action:split_right".to_owned(),
        Command::SplitDown => "action:split_down".to_owned(),
        Command::TogglePaneZoom => "action:toggle_pane_zoom".to_owned(),
        Command::ToggleBroadcast => "action:toggle_broadcast".to_owned(),
        Command::ChooseBroadcast => "action:choose_broadcast_panes".to_owned(),
        Command::ToggleFocusMode => "action:toggle_focus_mode".to_owned(),
        Command::ToggleSidebar => "action:toggle_sidebar".to_owned(),
        Command::ToggleBottomDrawer => "action:toggle_bottom_drawer".to_owned(),
        Command::OpenCommandBlocks => "action:open_command_blocks".to_owned(),
        Command::ToggleLanguage => "action:toggle_language".to_owned(),
        Command::CycleTextSize => "action:cycle_text_size".to_owned(),
        Command::CycleTheme => "action:cycle_theme".to_owned(),
        Command::CycleMotion => "action:cycle_motion".to_owned(),
        Command::PreviewBatchTemplate(_)
        | Command::Switch(_)
        | Command::QuickConnectDirect
        | Command::CloseTab(_)
        | Command::Reconnect(_)
        | Command::RenameTab(_)
        | Command::RestoreTabTitle(_)
        | Command::CycleTabAccent(_)
        | Command::ClearTabAccent(_)
        | Command::SearchTerminal(_)
        | Command::StartSessionLog(_)
        | Command::SessionLogs(_)
        | Command::StopSessionLog(_)
        | Command::EndLoginScript(_)
        | Command::StepTerminalFont(_, _)
        | Command::ResetTerminalFont(_) => return None,
    })
}

/// Preset keys survive catalogue refreshes and cannot shadow a stored UUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchTemplateKey {
    BuiltIn(&'static str),
    Personal(shellune_core::batch_templates::TemplateId),
}

/// What choosing an entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Shows the terminal of an open session.
    Switch(SessionId),
    /// Opens one of the detected shells in a new tab.
    Shell(usize),
    /// Opens the connection form of a saved host.
    Connect(HostId),
    /// Marks a saved record of any protocol as a favourite, or clears the mark (R1).
    ToggleFavorite(HostId),
    /// Opens another Shellune window (R5).
    NewWindow,
    /// Goes to one page.
    GoTo(Destination),
    /// Opens the form for a new saved host.
    NewHost,
    /// Opens the SSH configuration import.
    ImportSshConfig,
    /// Opens the vault workbench on the home page.
    OpenVault,
    /// Opens the new shared password dialog in the vault.
    NewVaultCredential,
    /// Opens the SSH key generation dialog in the vault.
    GenerateSshKey,
    /// Opens the SSH private key import dialog in the vault.
    ImportSshKey,
    /// Opens the host trust settings page.
    OpenHostTrust,
    /// Locks the device vault immediately.
    LockVault,
    /// Unlocks the device vault.
    UnlockVault,
    /// Connects with an address that is not saved as a host first.
    QuickConnect,
    /// Connects directly to the quick-connect target typed into the palette query.
    QuickConnectDirect,
    /// Types a saved command into the terminal on screen, without running it (R6).
    InsertSnippet(SnippetId),
    /// Types a saved command into the terminal on screen and submits it (R6).
    RunSnippet(SnippetId),
    /// Opens the manager of the saved commands.
    ManageSnippets,
    /// Opens the manager on a command that has not been written yet.
    NewSnippet,
    /// Opens the standalone Runbook notes manager (R1, R2).
    OpenNotes,
    /// Opens one specific Runbook note directly (R2).
    OpenNote(NoteId),
    /// Opens the Runbook notes manager directly on a new note draft (R1, R2).
    NewNote,
    /// Toggles the Runbook notes session side panel (R1, R2).
    ToggleNotesPanel,
    /// Toggles the SSH remote monitoring side panel (R1, R2).
    ToggleMonitorPanel,
    /// Opens the device-local cross-session command history overlay (R5).
    OpenCommandHistory,
    /// Opens the custom keyword highlight rules manager (R5).
    CustomHighlights,
    /// Toggles the on-demand Favorite Snippets quick bar inside terminals (R6).
    ToggleSnippetQuickBar,
    /// Opens or focuses the Built-in AI Assistant panel (R1, R5).
    OpenAiAssistant,
    /// Attaches the active terminal's selected text to the AI assistant (R1, R6).
    AskAiWithSelection,
    /// Opens Local MCP Server settings (R2, R7).
    OpenMcpSettings,
    /// Starts or stops the Local MCP Server (R2, R7).
    ToggleMcpServer,
    /// Copies the Local MCP Server client configuration snippet (R2, R7).
    CopyMcpConfig,
    /// Opens the global file transfers dialog.
    OpenTransfers,
    /// Opens the layout manager without restoring any sessions.
    OpenLayoutTemplates,
    /// Opens the batch tasks centre.
    OpenBatchTasks,
    /// Opens a preview of the template snapshot taken when the palette opened.
    PreviewBatchTemplate(BatchTemplateKey),
    /// Closes the session on screen.
    CloseTab(SessionId),
    /// Starts the ended session of the pane on screen again, in its own tab (R8).
    Reconnect(SessionId),
    /// Gives the tab of an open session a name of its own.
    RenameTab(SessionId),
    /// Drops the name of an open session's tab and shows its automatic title again.
    RestoreTabTitle(SessionId),
    /// Steps the distinguishing colour of an open session's tab.
    CycleTabAccent(SessionId),
    /// Clears the distinguishing colour of an open session's tab.
    ClearTabAccent(SessionId),
    /// Splits the pane on screen to the right, the way the shortcut does.
    SplitRight,
    /// Splits the pane on screen downwards.
    SplitDown,
    /// Lets the active pane fill its tab, or shows every pane again.
    TogglePaneZoom,
    /// Starts broadcast input in the tab on screen, or stops it (R1).
    ToggleBroadcast,
    /// Opens the member picker of the broadcast in the tab on screen (R1).
    ChooseBroadcast,
    /// Hides the window chrome around the session on screen, or brings it back.
    ToggleFocusMode,
    /// Collapses the sidebar to its icons, or expands it.
    ToggleSidebar,
    /// Toggles the collapsible bottom workbench drawer (R3).
    ToggleBottomDrawer,
    /// Opens the Command Blocks tab in the bottom workbench drawer (R3, R4).
    OpenCommandBlocks,
    /// Opens the search bar of the terminal on screen.
    SearchTerminal(SessionId),
    /// Starts logging the output of the terminal on screen (R3).
    StartSessionLog(SessionId),
    /// Browse records for the current target or all local records.
    SessionLogs(Option<SessionId>),
    /// Stops logging the output of the terminal on screen (R3).
    StopSessionLog(SessionId),
    /// Cancels the running login script of the terminal on screen, or hides the line
    /// that says why it stopped (R3).
    EndLoginScript(SessionId),
    /// Steps the font of the terminal on screen up (`true`) or down (`false`).
    StepTerminalFont(SessionId, bool),
    /// Puts the font of the terminal on screen back to its default size.
    ResetTerminalFont(SessionId),
    /// Switches the interface language.
    ToggleLanguage,
    /// Steps the interface text size.
    CycleTextSize,
    /// Steps the theme.
    CycleTheme,
    /// Switches short interface motion off or on.
    CycleMotion,
}

/// The section an entry is listed under when nothing is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Open sessions.
    Sessions,
    /// Hosts that were reached, newest first.
    Recent,
    /// Shells that can be started.
    Shells,
    /// Saved hosts.
    Hosts,
    /// Saved shortcut commands (R6).
    Snippets,
    /// Saved Runbook notes (R2).
    Notes,
    /// The pages of the window.
    Navigate,
    /// Window actions and settings.
    Actions,
}

/// One line of the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// What choosing it does.
    pub command: Command,
    /// Where it is listed.
    pub group: Group,
    /// The name the user searches for.
    pub title: String,
    /// A second, quieter line: a program, an address, a state.
    pub detail: String,
    /// The shortcut that does the same thing, when there is one.
    pub shortcut: Option<String>,
    /// The drawing in front of it.
    pub icon: Icon,
    /// Whether this is the session already on screen.
    pub current: bool,
}

/// The most entries a search lists; the rest are one more letter away.
pub const MAX_RESULTS: usize = 60;

/// Active filter mode parsed from a leading prefix in the command palette query (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryMode {
    /// Global mixed search across all categories.
    All,
    /// `>` prefix: commands, actions, and workspace navigation only.
    Commands,
    /// `@` prefix: open sessions, recent connections, saved hosts, and local shells only.
    Connections,
    /// `#` prefix: snippets and Runbook notes only.
    Library,
}

impl QueryMode {
    /// Change just the scope, leaving the user's search words in the field.
    #[must_use]
    pub fn apply(self, raw: &str) -> String {
        let (_, query) = parse_query(raw);
        let query = query.trim_start();
        match self {
            // A second leading prefix would immediately re-enter another
            // scope when the new field value is parsed.
            Self::All => query
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '#' | '@' | '>'))
                .to_owned(),
            Self::Connections => format!("@ {query}"),
            Self::Commands => format!("> {query}"),
            Self::Library => format!("# {query}"),
        }
    }

    /// Whether `group` belongs to this mode.
    #[must_use]
    pub fn matches_group(self, group: Group) -> bool {
        match self {
            Self::All => true,
            Self::Commands => matches!(group, Group::Navigate | Group::Actions),
            Self::Connections => matches!(
                group,
                Group::Sessions | Group::Recent | Group::Shells | Group::Hosts
            ),
            Self::Library => matches!(group, Group::Snippets | Group::Notes),
        }
    }
}

/// Parses an optional leading mode prefix (`>`, `@`, `#`) from the palette query (R5).
#[must_use]
pub fn parse_query(raw: &str) -> (QueryMode, &str) {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('>') {
        (QueryMode::Commands, rest.trim_start())
    } else if let Some(rest) = trimmed.strip_prefix('@') {
        (QueryMode::Connections, rest.trim_start())
    } else if let Some(rest) = trimmed.strip_prefix('#') {
        (QueryMode::Library, rest.trim_start())
    } else {
        (QueryMode::All, raw)
    }
}

/// The entries that match `query`, best first.
///
/// With nothing typed every entry is listed in its group order, so the palette reads
/// as a menu. Otherwise each word of the query has to be found in the title (letters
/// in order, not necessarily adjacent, once the word has two letters) or in the
/// detail (as typed), and the entries are ordered by how well the title matched; ties
/// keep the group order.
#[cfg(test)]
#[must_use]
pub fn rank(entries: &[Entry], query: &str) -> Vec<Entry> {
    rank_with_frecency_at(entries, query, None, 0).entries
}

/// One search snapshot for rendering, scrolling and execution. Keep the full
/// match count even when only a subset is displayed.
#[derive(Default)]
pub struct Matches {
    pub entries: Vec<Entry>,
    pub total: usize,
}

/// Ranks palette entries with device-local frecency boosts.
#[must_use]
pub fn rank_with_frecency(entries: &[Entry], query: &str, frecency: &FrecencyStore) -> Matches {
    rank_with_frecency_at(entries, query, Some(frecency), now_unix_secs())
}

fn rank_with_frecency_at(
    entries: &[Entry],
    query: &str,
    frecency: Option<&FrecencyStore>,
    now_secs: u64,
) -> Matches {
    let (mode, effective) = parse_query(query);
    let words: Vec<String> = effective
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        // Sorting references avoids cloning an entire host book. A stable
        // sort preserves session order and the most recent connections.
        let mut all: Vec<&Entry> = entries
            .iter()
            .filter(|entry| mode.matches_group(entry.group))
            .collect();
        all.sort_by_cached_key(|entry| {
            let weight = if matches!(entry.group, Group::Hosts | Group::Snippets | Group::Notes) {
                frecency.map_or(0, |store| store.boost_at(entry.command, now_secs))
            } else {
                0
            };
            (entry.group, std::cmp::Reverse(weight))
        });
        return Matches {
            total: all.len(),
            entries: if all.len() <= MAX_RESULTS {
                all.into_iter().cloned().collect()
            } else {
                balanced_unfiltered(&all)
            },
        };
    }
    let mut scored: Vec<(u32, u32, &Entry)> = entries
        .iter()
        .filter(|entry| mode.matches_group(entry.group))
        .filter_map(|entry| {
            let base = score(entry, &words)?;
            let bonus = frecency.map_or(0, |store| store.boost_at(entry.command, now_secs));
            Some((base, bonus, entry))
        })
        .collect();
    // Scale match score so a strong direct match (prefix/word-start/contains) is never
    // overturned by a weak subsequence match, while equal-tier or close matches naturally
    // promote frequently & recently used commands/hosts.
    scored.sort_by(|a, b| {
        let total_a = a.0.saturating_mul(10).saturating_add(a.1);
        let total_b = b.0.saturating_mul(10).saturating_add(b.1);
        total_b
            .cmp(&total_a)
            .then(b.1.cmp(&a.1))
            .then(a.2.group.cmp(&b.2.group))
    });
    Matches {
        total: scored.len(),
        entries: scored
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(_, _, entry)| entry.clone())
            .collect(),
    }
}

/// Share the available rows across non-empty groups. Small groups give their
/// surplus back to larger ones, including in a single-scope search.
fn balanced_unfiltered(sorted: &[&Entry]) -> Vec<Entry> {
    let mut groups: Vec<_> = sorted
        .chunk_by(|a, b| a.group == b.group)
        .map(|group| (group, 0))
        .collect();
    let mut available = MAX_RESULTS.min(sorted.len());
    while available > 0 {
        for (group, count) in &mut groups {
            if *count < group.len() {
                *count += 1;
                available -= 1;
                if available == 0 {
                    break;
                }
            }
        }
    }
    groups
        .into_iter()
        .flat_map(|(group, count)| group[..count].iter().copied().cloned())
        .collect()
}

fn extra_keywords(command: Command) -> [&'static str; 2] {
    match command {
        Command::ToggleMonitorPanel => [
            crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::English)
                .palette_open_monitor_keywords,
            crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::Chinese)
                .palette_open_monitor_keywords,
        ],
        Command::OpenCommandHistory => [
            "command history search recall cross session local",
            "命令历史 跨会话 检索 记录",
        ],
        Command::CustomHighlights => [
            "custom keyword highlight regex colour rules",
            "自定义 关键词 高亮 正则 规则 颜色",
        ],
        Command::ToggleSnippetQuickBar => [
            "favorite snippets quick bar toolbar commands",
            "收藏 快捷命令 快捷条 工具条",
        ],
        _ => ["", ""],
    }
}

/// How well an entry matches every word, or `None` when one word is missing.
fn score(entry: &Entry, words: &[String]) -> Option<u32> {
    let title = entry.title.to_lowercase();
    let detail = entry.detail.to_lowercase();
    let extra = extra_keywords(entry.command);
    let mut total = 0;
    for word in words {
        let word_len = word.chars().count();
        total += if title == word.as_str() {
            12
        } else if title.starts_with(word.as_str()) {
            10
        } else if title
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part.starts_with(word.as_str()))
        {
            8
        } else if title.contains(word.as_str()) {
            6
        } else if detail.contains(word.as_str()) {
            4
        } else if extra
            .iter()
            .any(|kw| !kw.is_empty() && kw.to_lowercase().contains(word.as_str()))
        {
            3
        } else if word_len >= 2 && is_subsequence(word, &title) {
            2
        // Abbreviations may span the parts of an address or path. Crossing
        // unrelated words in a full help sentence gives spurious matches.
        } else if word_len >= 2
            && detail
                .split_whitespace()
                .any(|part| is_subsequence(word, part))
        {
            1
        } else {
            return None;
        };
    }
    Some(total)
}

/// Where the words of `query` were found in `text`, as merged byte ranges, so the
/// palette can draw why an entry matched.
///
/// Each word is looked for case-insensitively: first at the start of a part of the
/// text ("web" in "prod-web-01"), then anywhere in it, and finally (for words of at
/// least three characters) as an in-order subsequence ("bsn" in "bastion"). The ranges
/// always fall on character boundaries, whatever script the text is in.
#[must_use]
pub fn highlights(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let (_, query) = parse_query(query);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let found_at = |start: usize, word: &[char]| {
        start + word.len() <= chars.len()
            && word
                .iter()
                .zip(&chars[start..])
                .all(|(wanted, (_, letter))| same(*wanted, *letter))
    };
    let byte_end = |end: usize| chars.get(end).map_or(text.len(), |(byte, _)| *byte);
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        let at_part = (0..chars.len()).find(|&start| {
            (start == 0 || !chars[start - 1].1.is_alphanumeric()) && found_at(start, &word)
        });
        if let Some(start) =
            at_part.or_else(|| (0..chars.len()).find(|&start| found_at(start, &word)))
        {
            ranges.push(chars[start].0..byte_end(start + word.len()));
        } else if word.len() >= 2 {
            let mut matched = Vec::with_capacity(word.len());
            let mut cursor = 0;
            let mut all_found = true;
            for &wanted in &word {
                if let Some(offset) = chars[cursor..]
                    .iter()
                    .position(|(_, letter)| same(wanted, *letter))
                {
                    let idx = cursor + offset;
                    matched.push(chars[idx].0..byte_end(idx + 1));
                    cursor = idx + 1;
                } else {
                    all_found = false;
                    break;
                }
            }
            if all_found {
                ranges.extend(matched);
            }
        }
    }
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Whether the letters of `needle` appear in `haystack` in the same order.
fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut letters = haystack.chars();
    needle
        .chars()
        .all(|wanted| letters.by_ref().any(|letter| letter == wanted))
}

/// The selection after a step of `delta`, wrapping at both ends.
#[must_use]
pub fn step(selected: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let len = isize::try_from(len).unwrap_or(isize::MAX);
    let current = isize::try_from(selected).unwrap_or(0).min(len - 1);
    usize::try_from((current + delta).rem_euclid(len)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, detail: &str, group: Group) -> Entry {
        Entry {
            command: Command::ToggleLanguage,
            group,
            title: title.to_owned(),
            detail: detail.to_owned(),
            shortcut: None,
            icon: Icon::Terminal,
            current: false,
        }
    }

    #[test]
    fn palette_scope_changes_keep_the_query_and_internal_at_signs() {
        let target = "dev@api-03:2222";
        assert_eq!(QueryMode::Connections.apply(target), format!("@ {target}"));
        assert_eq!(QueryMode::Commands.apply("@   new window"), "> new window");
        assert_eq!(QueryMode::Library.apply("  >  构建 生产"), "# 构建 生产");
        assert_eq!(QueryMode::All.apply("  #  cargo test"), "cargo test");
        assert_eq!(QueryMode::Library.apply(""), "# ");
        assert_eq!(QueryMode::All.apply("# @ > # deploy"), "deploy");
        assert_eq!(QueryMode::All.apply("@ user@host"), "user@host");
    }

    #[test]
    fn palette_shares_the_limit_without_hiding_entire_categories() {
        let mut entries = Vec::new();
        for group in [
            Group::Sessions,
            Group::Hosts,
            Group::Snippets,
            Group::Actions,
        ] {
            for index in 0..120 {
                entries.push(entry(&format!("Item {index}"), "", group));
            }
        }
        entries.push(entry("New note", "", Group::Notes));
        let all = rank_with_frecency_at(&entries, "", None, 0);
        assert_eq!(all.total, 481);
        assert_eq!(all.entries.len(), MAX_RESULTS);
        for group in [
            Group::Sessions,
            Group::Hosts,
            Group::Snippets,
            Group::Actions,
            Group::Notes,
        ] {
            assert!(all.entries.iter().any(|entry| entry.group == group));
        }
        let library = rank_with_frecency_at(&entries, "#", None, 0);
        assert_eq!(library.total, 121);
        assert_eq!(library.entries.len(), MAX_RESULTS);
        assert_eq!(library.entries[MAX_RESULTS - 2].title, "Item 58");
        assert_eq!(library.entries[MAX_RESULTS - 1].title, "New note");
        let search = rank_with_frecency_at(&entries, "# item", None, 0);
        assert_eq!(search.total, 120);
        assert_eq!(search.entries.len(), MAX_RESULTS);
        assert!(
            search
                .entries
                .iter()
                .all(|item| item.group == Group::Snippets)
        );
    }

    #[test]
    fn a_match_is_marked_where_each_word_was_found() {
        assert_eq!(highlights("prod-web-01", "web"), vec![5..8]);
        assert_eq!(highlights("Prod-Web-01", "WEB"), vec![5..8], "any case");
        // A part's start wins over an earlier match inside a word.
        assert_eq!(highlights("webweb web", "web"), vec![0..3]);
        assert_eq!(highlights("database db", "db"), vec![9..11]);
        // Several words, merged where they touch, in text order.
        assert_eq!(
            highlights("deploy@10.20.1.11", "10 deploy"),
            vec![0..6, 7..9]
        );
        assert_eq!(highlights("staging", "sta ging"), vec![0..7]);
        // A word of at least three letters matched as a subsequence marks its characters;
        // a word not present at all marks nothing.
        assert_eq!(highlights("bastion", "bsn"), vec![0..1, 2..3, 6..7]);
        assert!(highlights("bastion", "xyz").is_empty());
        assert!(highlights("bastion", "").is_empty());
        // Ranges fall on character boundaries in any script.
        let text = "新建本地终端";
        let ranges = highlights(text, "本地");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "本地");
    }

    #[test]
    fn search_abbreviations_do_not_stitch_together_unrelated_help_words() {
        let entries = [
            entry("Build", "cargo check", Group::Snippets),
            entry("Manage", "create a recipe given options", Group::Snippets),
        ];
        let matches = rank(&entries, "# cargo");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].title, "Build");
    }

    #[test]
    fn detail_subsequence_matches_and_ranks_below_title_subsequence() {
        let entries = [
            entry("gateway", "deploy@production-api.internal", Group::Hosts),
            entry("production-web", "root@10.0.0.1", Group::Hosts),
        ];
        let ranked = rank(&entries, "pdw");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "production-web");

        let detail_ranked = rank(&entries, "dpi");
        assert_eq!(detail_ranked.len(), 1);
        assert_eq!(detail_ranked[0].title, "gateway");
        assert!(
            !highlights(&detail_ranked[0].detail, "dpi").is_empty(),
            "detail subsequence match highlights its characters"
        );
    }

    #[test]
    fn an_empty_query_lists_everything_in_group_order() {
        let entries = [
            entry("Language", "", Group::Actions),
            entry("Bash", "bash", Group::Shells),
            entry("prod", "root@10.0.0.1", Group::Hosts),
        ];
        let titles: Vec<String> = rank(&entries, "  ")
            .into_iter()
            .map(|entry| entry.title)
            .collect();
        assert_eq!(titles, ["Bash", "prod", "Language"]);
    }

    #[test]
    fn a_title_prefix_beats_a_detail_match() {
        let entries = [
            entry("staging", "deploy@prod.example", Group::Hosts),
            entry("prod", "root@10.0.0.1", Group::Hosts),
        ];
        let ranked = rank(&entries, "prod");
        assert_eq!(ranked[0].title, "prod");
        assert_eq!(ranked.len(), 2, "the address match is still listed");
    }

    #[test]
    fn every_word_has_to_match() {
        let entries = [
            entry("web 1", "root@web1", Group::Hosts),
            entry("db 1", "root@db1", Group::Hosts),
        ];
        let ranked = rank(&entries, "web root");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].title, "web 1");
        assert!(rank(&entries, "web nothing").is_empty());
    }

    #[test]
    fn letters_in_order_match_loosely() {
        let entries = [entry("PowerShell", "", Group::Shells)];
        assert_eq!(rank(&entries, "pwsh").len(), 1);
        assert!(rank(&entries, "hsp").is_empty());
    }

    #[test]
    fn matching_ignores_case() {
        let entries = [entry("Bash", "/usr/bin/bash", Group::Shells)];
        assert_eq!(rank(&entries, "BASH").len(), 1);
    }

    #[test]
    fn chinese_titles_match_by_substring() {
        let entries = [entry("切换语言", "", Group::Actions)];
        assert_eq!(rank(&entries, "语言").len(), 1);
    }

    #[test]
    fn stepping_wraps_at_both_ends() {
        assert_eq!(step(0, -1, 3), 2);
        assert_eq!(step(2, 1, 3), 0);
        assert_eq!(step(1, 1, 3), 2);
        assert_eq!(step(5, 1, 3), 0, "a stale selection is clamped first");
        assert_eq!(step(0, 1, 0), 0);
    }

    #[test]
    fn two_char_subsequence_abbreviations_match_and_highlight() {
        let entries = [
            entry("prod-database", "root@10.0.0.1", Group::Hosts),
            entry("kube-node-8", "ops@k8s.internal", Group::Hosts),
            entry("github-runner", "ci@runner.local", Group::Hosts),
        ];
        let db = rank(&entries, "pd");
        assert_eq!(db.len(), 1);
        assert_eq!(db[0].title, "prod-database");
        assert_eq!(highlights("prod-database", "pd"), vec![0..1, 3..4]);

        let k8 = rank(&entries, "k8");
        assert_eq!(k8.len(), 1);
        assert_eq!(k8[0].title, "kube-node-8");
        assert_eq!(highlights("kube-node-8", "k8"), vec![0..1, 10..11]);

        let gh = rank(&entries, "gh");
        assert_eq!(gh.len(), 1);
        assert_eq!(gh[0].title, "github-runner");
    }

    #[test]
    fn frecency_promotes_frequently_used_hosts_and_persists_locally() {
        let dir =
            std::env::temp_dir().join(format!("shellune-frecency-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let h1 = HostId::new();
        let h2 = HostId::new();
        let mut store = FrecencyStore::load_from_dir(&dir);
        store.record_at(Command::Connect(h2), 1_000_000);
        store.record_at(Command::Connect(h2), 1_000_010);
        store.record_at(Command::Connect(h2), 1_000_020);
        assert!(dir.join(FRECENCY_FILE_NAME).exists());

        let reloaded = FrecencyStore::load_from_dir(&dir);
        let entries = [
            Entry {
                command: Command::Connect(h1),
                group: Group::Hosts,
                title: "db-alpha".to_owned(),
                detail: "root@10.0.0.1".to_owned(),
                shortcut: None,
                icon: Icon::Server,
                current: false,
            },
            Entry {
                command: Command::Connect(h2),
                group: Group::Hosts,
                title: "db-prod".to_owned(),
                detail: "root@10.0.0.2".to_owned(),
                shortcut: None,
                icon: Icon::Server,
                current: false,
            },
        ];
        let ranked = rank_with_frecency_at(&entries, "db", Some(&reloaded), 1_000_100).entries;
        assert_eq!(ranked[0].command, Command::Connect(h2));
        let empty_ranked = rank_with_frecency_at(&entries, "", Some(&reloaded), 1_000_100).entries;
        assert_eq!(empty_ranked[0].command, Command::Connect(h2));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_monitor_palette_entry_matches_secondary_bilingual_keywords() {
        let ux = crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::English);
        let entries = [Entry {
            command: Command::ToggleMonitorPanel,
            group: Group::Actions,
            title: ux.palette_open_monitor.to_owned(),
            detail: ux.palette_open_monitor_detail.to_owned(),
            shortcut: None,
            icon: Icon::Monitor,
            current: false,
        }];
        for query in ["docker", "podman", "cpu", "kill", "负载", "网卡"] {
            let hits = rank(&entries, query);
            assert_eq!(
                hits.len(),
                1,
                "query `{query}` should match ToggleMonitorPanel via secondary keywords"
            );
            assert_eq!(hits[0].command, Command::ToggleMonitorPanel);
        }
    }

    #[test]
    fn mode_prefixes_filter_groups_and_strip_prefix_from_highlights() {
        let entries = [
            entry("prod-web", "root@10.0.0.1", Group::Hosts),
            entry("Bash", "bash", Group::Shells),
            entry("Session 1", "prod-web", Group::Sessions),
            entry("Deploy script", "kubectl apply", Group::Snippets),
            entry("Incident runbook", "restart nginx", Group::Notes),
            entry("Workspace", "Active terminals", Group::Navigate),
            entry("Split right", "Split active pane", Group::Actions),
        ];

        assert_eq!(parse_query("  > split"), (QueryMode::Commands, "split"));
        assert_eq!(parse_query("@prod"), (QueryMode::Connections, "prod"));
        assert_eq!(parse_query("#deploy"), (QueryMode::Library, "deploy"));
        assert_eq!(parse_query("prod"), (QueryMode::All, "prod"));

        let commands_only = rank(&entries, ">");
        assert!(
            commands_only
                .iter()
                .all(|e| matches!(e.group, Group::Navigate | Group::Actions))
        );
        assert_eq!(commands_only.len(), 2);

        let split_cmd = rank(&entries, "> split");
        assert_eq!(split_cmd.len(), 1);
        assert_eq!(split_cmd[0].title, "Split right");
        assert_eq!(highlights("Split right", "> split"), vec![0..5]);

        let connections_only = rank(&entries, "@");
        assert!(connections_only.iter().all(|e| matches!(
            e.group,
            Group::Sessions | Group::Recent | Group::Shells | Group::Hosts
        )));
        assert_eq!(connections_only.len(), 3);

        let host_hit = rank(&entries, "@prod");
        assert_eq!(host_hit.len(), 2);
        assert_eq!(host_hit[0].title, "prod-web");
        assert_eq!(highlights("prod-web", "@prod"), vec![0..4]);

        let library_only = rank(&entries, "#");
        assert!(
            library_only
                .iter()
                .all(|e| matches!(e.group, Group::Snippets | Group::Notes))
        );
        assert_eq!(library_only.len(), 2);

        let runbook_hit = rank(&entries, "#runbook");
        assert_eq!(runbook_hit.len(), 1);
        assert_eq!(runbook_hit[0].title, "Incident runbook");
    }
}
