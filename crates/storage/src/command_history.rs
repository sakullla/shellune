//! Device-local cross-session command history (`command-history.json`, R5).
//!
//! Command history stays strictly on this machine and is deliberately excluded
//! from [`crate::LocalState`], [`crate::SharedData`], portable backups, and
//! WebDAV sync. Callers are responsible for filtering out password prompts,
//! login-script secrets, and alternate-screen sessions before calling
//! [`CommandHistoryBook::record`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::HostId;

use crate::error::PersistError;
use crate::store::{StorageLock, load_versioned, save_versioned};

/// Name of the device-local command history file inside the data directory.
pub const FILE_NAME: &str = "command-history.json";

/// Format version written for `command-history.json`.
pub const COMMAND_HISTORY_FORMAT_VERSION: u32 = 1;

/// Maximum number of deduplicated entries retained on disk.
pub const MAX_COMMAND_HISTORY_ENTRIES: usize = 5_000;

/// Maximum characters stored for a single command entry.
pub const MAX_COMMAND_HISTORY_CHARS: usize = 8_000;

/// Maximum characters stored for a cached host display label.
pub const MAX_COMMAND_HISTORY_HOST_LABEL_CHARS: usize = 128;

/// Maximum characters stored for a working directory hint.
pub const MAX_COMMAND_HISTORY_CWD_CHARS: usize = 512;

const LABEL: &str = "command history";

const fn default_count() -> u32 {
    1
}

fn clamp_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() > max_chars {
        raw.chars().take(max_chars).collect()
    } else {
        raw.to_owned()
    }
}

fn sanitize_optional_line(raw: Option<String>, max_chars: usize) -> Option<String> {
    raw.and_then(|value| {
        let mut out = String::new();
        let mut prev_space = true;
        for ch in value.chars() {
            if ch.is_control() || ch.is_whitespace() {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(ch);
                prev_space = false;
            }
        }
        let trimmed = out.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(clamp_chars(trimmed, max_chars))
        }
    })
}

/// Origin of a recorded command entry (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandHistorySource {
    /// Executed directly by the user in a terminal session.
    #[default]
    Manual,
    /// Approved and executed through the built-in AI assistant.
    Ai,
    /// Approved and executed through the local MCP server.
    Mcp,
}

impl CommandHistorySource {
    /// Whether this command was initiated by AI or MCP automation.
    #[must_use]
    pub const fn is_automated(self) -> bool {
        matches!(self, Self::Ai | Self::Mcp)
    }
}

/// One deduplicated executed command entry stored in `command-history.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandHistoryEntry {
    /// Executed command text (trimmed, never empty).
    pub command: String,
    /// Saved host identifier when run on a saved host (`None` for local/temporary sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    /// Human-readable host or local shell label at execution time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// Whether this command came from manual input, AI, or MCP.
    #[serde(default)]
    pub source: CommandHistorySource,
    /// Working directory reported by the shell, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Exit status reported by shell integration, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix timestamp in seconds when this command was last executed.
    pub executed_unix: u64,
    /// How many times this `(command, host_id, source)` entry was recorded.
    #[serde(default = "default_count")]
    pub count: u32,
}

impl CommandHistoryEntry {
    /// Constructs a new history entry with `count = 1`.
    #[must_use]
    pub fn new(
        command: impl Into<String>,
        host_id: Option<HostId>,
        host_label: Option<String>,
        source: CommandHistorySource,
        executed_unix: u64,
    ) -> Self {
        Self {
            command: command.into(),
            host_id,
            host_label,
            source,
            cwd: None,
            exit_code: None,
            executed_unix,
            count: 1,
        }
    }

    /// Attaches an optional working directory hint.
    #[must_use]
    pub fn with_cwd(mut self, cwd: Option<String>) -> Self {
        self.cwd = cwd;
        self
    }

    /// Attaches an optional exit code.
    #[must_use]
    pub fn with_exit_code(mut self, exit_code: Option<i32>) -> Self {
        self.exit_code = exit_code;
        self
    }

    /// Whether the shell reported a non-zero exit code. A command whose result is not
    /// known did not fail.
    #[must_use]
    pub const fn failed(&self) -> bool {
        matches!(self.exit_code, Some(code) if code != 0)
    }

    /// Whether both are the same `(command, host_id, source)` entry of the book. The
    /// command is compared as [`CommandHistoryBook::record`] keeps it.
    #[must_use]
    pub fn same_key(&self, other: &Self) -> bool {
        self.host_id == other.host_id
            && self.source == other.source
            && clamp_chars(self.command.trim(), MAX_COMMAND_HISTORY_CHARS)
                == clamp_chars(other.command.trim(), MAX_COMMAND_HISTORY_CHARS)
    }
}

/// Versioned in-memory collection of device-local command history entries,
/// ordered newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandHistoryBook {
    version: u32,
    #[serde(default)]
    entries: Vec<CommandHistoryEntry>,
}

impl Default for CommandHistoryBook {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandHistoryBook {
    /// An empty command history book at the current format version.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: COMMAND_HISTORY_FORMAT_VERSION,
            entries: Vec::new(),
        }
    }

    /// The format version read from disk (or the current version when new).
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// All retained entries, ordered newest first.
    #[must_use]
    pub fn entries(&self) -> &[CommandHistoryEntry] {
        &self.entries
    }

    /// Number of retained entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no command history is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Records a command, deduplicating on `(command, host_id, source)` to keep
    /// the newest timestamp at the front and enforcing [`MAX_COMMAND_HISTORY_ENTRIES`].
    ///
    /// Returns `false` when the command is blank or contains disallowed control
    /// characters (such as NUL or ESC) and was ignored.
    pub fn record(&mut self, mut entry: CommandHistoryEntry) -> bool {
        let trimmed = entry.command.trim();
        if trimmed.is_empty()
            || trimmed
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        {
            return false;
        }
        entry.command = clamp_chars(trimmed, MAX_COMMAND_HISTORY_CHARS);
        entry.host_label =
            sanitize_optional_line(entry.host_label, MAX_COMMAND_HISTORY_HOST_LABEL_CHARS);
        entry.cwd = sanitize_optional_line(entry.cwd, MAX_COMMAND_HISTORY_CWD_CHARS);
        entry.count = entry.count.max(1);

        if let Some(existing_idx) = self.position(&entry) {
            let previous = self.entries.remove(existing_idx);
            entry.count = previous.count.saturating_add(entry.count);
            if entry.host_label.is_none() {
                entry.host_label = previous.host_label;
            }
            if entry.cwd.is_none() {
                entry.cwd = previous.cwd;
            }
            if entry.executed_unix < previous.executed_unix {
                entry.executed_unix = previous.executed_unix;
            }
        }

        self.entries.insert(0, entry);
        if self.entries.len() > MAX_COMMAND_HISTORY_ENTRIES {
            self.entries.truncate(MAX_COMMAND_HISTORY_ENTRIES);
        }
        true
    }

    fn position(&self, key: &CommandHistoryEntry) -> Option<usize> {
        let command = clamp_chars(key.command.trim(), MAX_COMMAND_HISTORY_CHARS);
        self.entries.iter().position(|saved| {
            saved.host_id == key.host_id && saved.source == key.source && saved.command == command
        })
    }

    /// Filters entries by optional query tokens, optional host filter, and, with
    /// `failed_only`, a known non-zero exit code, keeping newest-first order.
    ///
    /// `host_filter`:
    /// - `None`: include entries from every host and local shell;
    /// - `Some(Some(id))`: include only entries from saved host `id`;
    /// - `Some(None)`: include only entries without a saved host id.
    #[must_use]
    pub fn query(
        &self,
        phrase: &str,
        host_filter: Option<Option<HostId>>,
        failed_only: bool,
    ) -> Vec<&CommandHistoryEntry> {
        self.matching_indices(phrase, host_filter, failed_only)
            .map(|index| &self.entries[index])
            .collect()
    }

    /// A virtual list can cache indices instead of duplicating thousands of
    /// commands. Rebuild them whenever the book or the filter changes.
    pub fn matching_indices(
        &self,
        phrase: &str,
        host_filter: Option<Option<HostId>>,
        failed_only: bool,
    ) -> impl Iterator<Item = usize> + '_ {
        let tokens: Vec<String> = phrase
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|token| !token.is_empty())
            .collect();
        self.entries
            .iter()
            .enumerate()
            .filter(move |(_, entry)| {
                if let Some(expected_host) = host_filter
                    && entry.host_id != expected_host
                {
                    return false;
                }
                if failed_only && !entry.failed() {
                    return false;
                }
                if tokens.is_empty() {
                    return true;
                }
                let cmd_lower = entry.command.to_lowercase();
                let host_lower = entry
                    .host_label
                    .as_deref()
                    .map(str::to_lowercase)
                    .unwrap_or_default();
                tokens
                    .iter()
                    .all(|token| cmd_lower.contains(token) || host_lower.contains(token))
            })
            .map(|(index, _)| index)
    }

    /// Removes the entry with the `(command, host_id, source)` of `key`.
    pub fn remove(&mut self, key: &CommandHistoryEntry) -> Option<CommandHistoryEntry> {
        self.position(key).map(|index| self.entries.remove(index))
    }

    /// Fills in how the latest run of the entry with the `(command, host_id, source)` of
    /// `key` ended. Its count, time and place stay what they are.
    ///
    /// Returns `false` when the entry is gone: a result never brings one back.
    pub fn set_exit_code(&mut self, key: &CommandHistoryEntry, exit_code: i32) -> bool {
        let Some(index) = self.position(key) else {
            return false;
        };
        self.entries[index].exit_code = Some(exit_code);
        true
    }

    /// Clears all recorded entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Validates a deserialized command history document.
    ///
    /// # Errors
    ///
    /// Returns a human-readable explanation if the format version is invalid,
    /// the entry count exceeds [`MAX_COMMAND_HISTORY_ENTRIES`], or an entry has
    /// an empty command.
    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 || self.version > COMMAND_HISTORY_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not a version this build reads ({COMMAND_HISTORY_FORMAT_VERSION})",
                self.version
            ));
        }
        if self.entries.len() > MAX_COMMAND_HISTORY_ENTRIES {
            return Err(format!(
                "command history contains {} entries, exceeding the limit of {MAX_COMMAND_HISTORY_ENTRIES}",
                self.entries.len()
            ));
        }
        for entry in &self.entries {
            if entry.command.trim().is_empty() {
                return Err("command history contains an entry with an empty command".to_owned());
            }
            if entry.command.chars().count() > MAX_COMMAND_HISTORY_CHARS {
                return Err(format!(
                    "command history contains a command longer than {MAX_COMMAND_HISTORY_CHARS} characters"
                ));
            }
            if entry.count == 0 {
                return Err("command history contains an entry with count 0".to_owned());
            }
        }
        Ok(())
    }
}

/// Which `command-history.json` was on disk at some moment; `None` for no file.
type SeenFile = Option<FileStamp>;

/// What sets one written file apart from another. Every save puts a new file in place,
/// so on Unix its inode differs even when size and time happen to agree; the change
/// time also covers permissions.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    inode: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileStamp {
    fn of(metadata: &std::fs::Metadata) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

/// Atomic file store for device-local `command-history.json`.
#[derive(Clone, Debug)]
pub struct CommandHistoryStore {
    root: PathBuf,
    /// The file last loaded or written, when known.
    seen: Option<SeenFile>,
}

impl CommandHistoryStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            seen: None,
        }
    }

    /// A store inside the platform's per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory holding the history file.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Full path to `command-history.json`.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Loads the command history file. Missing files return an empty book.
    ///
    /// # Errors
    ///
    /// Returns read, parse, corruption, or unsupported-version errors without
    /// modifying the on-disk file.
    pub fn load(&self) -> Result<CommandHistoryBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            COMMAND_HISTORY_FORMAT_VERSION,
            LABEL,
            CommandHistoryBook::validate,
        )
    }

    /// The file as it is on disk now; an outer `None` when that cannot be told.
    fn on_disk(&self) -> Option<SeenFile> {
        match std::fs::metadata(self.path()) {
            Ok(metadata) => FileStamp::of(&metadata).ok().map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        }
    }

    /// Loads the file like [`Self::load`], or returns `None` without reading it when it
    /// is still the one this store last loaded here or wrote with [`Self::save_seen`].
    ///
    /// # Errors
    ///
    /// The errors of [`Self::load`]. The next call then reads the file again.
    pub fn load_if_changed(&mut self) -> Result<Option<CommandHistoryBook>, PersistError> {
        // Taken before reading: a file put in place meanwhile then counts as changed.
        let on_disk = self.on_disk();
        if on_disk.is_some() && on_disk == self.seen {
            return Ok(None);
        }
        self.seen = None;
        let book = self.load()?;
        self.seen = on_disk;
        Ok(Some(book))
    }

    /// Writes the file like [`Self::save`] and remembers it for [`Self::load_if_changed`].
    ///
    /// # Errors
    ///
    /// The errors of [`Self::save`].
    pub fn save_seen(&mut self, book: &CommandHistoryBook) -> Result<(), PersistError> {
        // Held until the file is noted, so it is never one another window just wrote.
        let _lock = StorageLock::acquire(&self.root).map_err(|error| PersistError::Write {
            label: LABEL,
            path: self.path(),
            reason: error.to_string(),
        })?;
        self.save(book)?;
        self.seen = self.on_disk();
        Ok(())
    }

    /// Atomically writes `command-history.json` with private permissions.
    ///
    /// # Errors
    ///
    /// Returns encode, directory, write, or rename errors while keeping any
    /// previous file intact.
    pub fn save(&self, book: &CommandHistoryBook) -> Result<(), PersistError> {
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shellune-cmd-history-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_loads_empty_and_atomic_save_round_trips() {
        let dir = scratch("round-trip");
        let store = CommandHistoryStore::at(&dir);
        assert!(store.load().expect("missing is empty").is_empty());

        let host_a = HostId::new();
        let host_b = HostId::new();
        let mut book = CommandHistoryBook::new();
        assert!(
            book.record(
                CommandHistoryEntry::new(
                    "  systemctl status nginx  ",
                    Some(host_a),
                    Some("prod-web".to_owned()),
                    CommandHistorySource::Manual,
                    1_700_000_100,
                )
                .with_cwd(Some("/var/log".to_owned()))
                .with_exit_code(Some(0))
            )
        );
        assert!(book.record(CommandHistoryEntry::new(
            "journalctl -u nginx -n 50",
            Some(host_a),
            Some("prod-web".to_owned()),
            CommandHistorySource::Ai,
            1_700_000_200,
        )));
        assert!(book.record(CommandHistoryEntry::new(
            "df -h",
            Some(host_b),
            Some("db-1".to_owned()),
            CommandHistorySource::Mcp,
            1_700_000_300,
        )));
        assert!(!book.record(CommandHistoryEntry::new(
            "   ",
            None,
            None,
            CommandHistorySource::Manual,
            1_700_000_400,
        )));
        assert!(!book.record(CommandHistoryEntry::new(
            "echo \x1b[31mhi",
            None,
            None,
            CommandHistorySource::Manual,
            1_700_000_401,
        )));

        store.save(&book).expect("saves");
        store.save(&book).expect("saves again atomically");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != FILE_NAME)
            .collect();
        assert!(leftovers.is_empty(), "no temp leftovers: {leftovers:?}");

        let loaded = store.load().expect("loads");
        assert_eq!(loaded, book);
        assert_eq!(loaded.entries()[0].command, "df -h");
        assert_eq!(loaded.entries()[0].source, CommandHistorySource::Mcp);
        assert_eq!(loaded.entries()[1].source, CommandHistorySource::Ai);
        assert_eq!(loaded.entries()[2].command, "systemctl status nginx");
        assert_eq!(loaded.entries()[2].source, CommandHistorySource::Manual);
        assert_eq!(loaded.entries()[2].cwd.as_deref(), Some("/var/log"));
        assert_eq!(loaded.entries()[2].exit_code, Some(0));

        // Query filtering by host and multi-token phrase.
        let host_a_only = loaded.query("", Some(Some(host_a)), false);
        assert_eq!(host_a_only.len(), 2);
        let fuzzy = loaded.query("nginx 50", Some(Some(host_a)), false);
        assert_eq!(fuzzy.len(), 1);
        assert_eq!(fuzzy[0].command, "journalctl -u nginx -n 50");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_file_another_writer_put_in_place_is_read_again() {
        let dir = scratch("stamp");
        let mut store = CommandHistoryStore::at(&dir);
        let book = |command: &str| {
            let mut book = CommandHistoryBook::new();
            book.record(CommandHistoryEntry::new(
                command,
                None,
                None,
                CommandHistorySource::Manual,
                1,
            ));
            book
        };
        let load = |store: &mut CommandHistoryStore| store.load_if_changed().expect("loads");
        assert_eq!(load(&mut store), Some(CommandHistoryBook::new()));
        assert_eq!(load(&mut store), None, "still no file");

        store.save_seen(&book("aaaa")).expect("saves");
        assert_eq!(load(&mut store), None, "its own file");

        // Another window replaces it with a file of the same size and the same time.
        // Only Unix can tell these apart, so elsewhere the size differs: two writes may
        // fall within one tick of the file system's clock.
        let other = if cfg!(unix) { "bbbb" } else { "bbbbb" };
        let written = std::fs::metadata(store.path())
            .and_then(|metadata| metadata.modified())
            .expect("time");
        CommandHistoryStore::at(&dir)
            .save(&book(other))
            .expect("saves");
        if cfg!(unix) {
            std::fs::File::options()
                .write(true)
                .open(store.path())
                .and_then(|file| file.set_modified(written))
                .expect("sets the time");
        }
        assert_eq!(load(&mut store), Some(book(other)));
        assert_eq!(load(&mut store), None);

        // A file that cannot be read is reported every time, not once.
        std::fs::write(store.path(), "damaged").expect("writes");
        for _ in 0..2 {
            assert!(store.load_if_changed().is_err());
        }
        std::fs::remove_file(store.path()).expect("removes");
        assert_eq!(load(&mut store), Some(CommandHistoryBook::new()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_result_is_filled_in_and_an_entry_removed_by_its_key() {
        let dir = scratch("by-key");
        let store = CommandHistoryStore::at(&dir);
        let host = HostId::new();
        let entry = |command: &str, source, at| {
            CommandHistoryEntry::new(command, Some(host), Some("web".to_owned()), source, at)
        };
        let ai = entry("make test", CommandHistorySource::Ai, 10);
        let manual = entry("make test", CommandHistorySource::Manual, 20);
        let mut book = CommandHistoryBook::new();
        book.record(ai.clone());
        book.record(manual.clone().with_exit_code(Some(0)));
        book.record(entry("uptime", CommandHistorySource::Mcp, 30));
        assert!(
            book.query("", None, true).is_empty(),
            "an unknown result is not a failure"
        );

        assert!(book.set_exit_code(&ai, 2));
        let failed = book.query("", None, true);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].source, CommandHistorySource::Ai);
        assert_eq!((failed[0].count, failed[0].executed_unix), (1, 10));
        assert_eq!(book.len(), 3);
        assert_eq!(book.entries()[1].exit_code, Some(0), "the manual one stays");

        // Running it again makes the result unknown until it ends.
        book.record(entry("make test", CommandHistorySource::Ai, 40));
        assert!(book.query("", None, true).is_empty());
        assert_eq!(book.entries()[0].count, 2);

        assert!(book.remove(&ai).is_some());
        assert!(book.remove(&ai).is_none());
        assert!(!book.set_exit_code(&ai, 1), "a result brings nothing back");
        store.save(&book).expect("saves");
        let loaded = store.load().expect("loads");
        assert_eq!(loaded.len(), 2);
        assert!(loaded.entries().iter().any(|saved| saved.same_key(&manual)));
        assert!(!loaded.entries().iter().any(|saved| saved.same_key(&ai)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn deduplication_promotes_latest_and_cap_evicts_oldest_past_5000() {
        let host = HostId::new();
        let mut book = CommandHistoryBook::new();
        book.record(CommandHistoryEntry::new(
            "git status",
            Some(host),
            Some("dev".to_owned()),
            CommandHistorySource::Manual,
            100,
        ));
        book.record(CommandHistoryEntry::new(
            "git diff",
            Some(host),
            Some("dev".to_owned()),
            CommandHistorySource::Manual,
            200,
        ));
        // Same command & host & source deduplicates, increments count, and moves to front.
        book.record(CommandHistoryEntry::new(
            "git status",
            Some(host),
            Some("dev".to_owned()),
            CommandHistorySource::Manual,
            300,
        ));
        assert_eq!(book.len(), 2);
        assert_eq!(book.entries()[0].command, "git status");
        assert_eq!(book.entries()[0].executed_unix, 300);
        assert_eq!(book.entries()[0].count, 2);

        // Same command from AI stays distinct so source filter finds it.
        book.record(CommandHistoryEntry::new(
            "git status",
            Some(host),
            Some("dev".to_owned()),
            CommandHistorySource::Ai,
            400,
        ));
        assert_eq!(book.len(), 3);

        // Exceeding 5,000 entries evicts the oldest entries.
        let mut capped = CommandHistoryBook::new();
        for i in 0..(MAX_COMMAND_HISTORY_ENTRIES + 25) {
            capped.record(CommandHistoryEntry::new(
                format!("cmd-{i}"),
                None,
                None,
                CommandHistorySource::Manual,
                i as u64,
            ));
        }
        assert_eq!(capped.len(), MAX_COMMAND_HISTORY_ENTRIES);
        assert_eq!(
            capped.entries()[0].command,
            format!("cmd-{}", MAX_COMMAND_HISTORY_ENTRIES + 24)
        );
        assert_eq!(capped.entries().last().expect("last").command, "cmd-25");
        assert_eq!(capped.validate(), Ok(()));
    }

    #[test]
    fn damaged_newer_and_secret_bearing_files_are_refused_untouched() {
        let dir = scratch("refused");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = CommandHistoryStore::at(&dir);

        let newer = r#"{"version":2,"entries":[]}"#;
        std::fs::write(store.path(), newer).expect("write");
        let err = store.load().expect_err("newer refused");
        assert!(matches!(
            err,
            PersistError::UnsupportedVersion {
                found: 2,
                supported: COMMAND_HISTORY_FORMAT_VERSION,
                ..
            }
        ));
        assert_eq!(std::fs::read_to_string(store.path()).expect("read"), newer);

        let with_secret = r#"{"version":1,"entries":[{"command":"ls","executed_unix":1,"password":"leaked-value"}]}"#;
        std::fs::write(store.path(), with_secret).expect("write");
        let err = store.load().expect_err("secret refused");
        assert!(err.to_string().contains("password"), "{err}");
        assert!(!err.to_string().contains("leaked-value"), "{err}");

        let _ = std::fs::remove_dir_all(dir);
    }
}
