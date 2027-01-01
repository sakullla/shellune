//! Saved commands in the window: the library, the draft and the questions (R6).
//!
//! This module owns what a shortcut command is *in the shell*: the library read from its
//! file, the change that is waiting to be saved, and the record whose deletion is waiting
//! for an answer. It draws nothing and starts nothing; [`crate::app::view`] draws it, and
//! `TerminalPane` is the only place a body is ever written.
//!
//! Two rules are enforced here rather than in the drawing code:
//!
//! * a change reaches the file first and the screen second. A save that fails leaves the
//!   library exactly as the file has it, and reports why, so a list can never show a
//!   command that is not on disk;
//! * a file that could not be read is never written over. Every save is refused while the
//!   library is in that state, because an unreadable library is somebody's data, not an
//!   empty one.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use gpui::{Entity, ScrollStrategy, UniformListScrollHandle};

use std::path::Path;

use shellune_core::{
    GroupPath, GroupPathError, Snippet, SnippetBook, SnippetId, SnippetProblem, SnippetSendMode,
    Template, TemplateError, TemplatePart, TemplateVariable,
};
use shellune_storage::{SnippetExportFormat, SnippetImportReport, SnippetStore};

use crate::app::copy::{self, Locale};
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;

/// A shortcut command's body as it is offered to a terminal.
///
/// The body's own trailing line breaks are dropped: a body saved with a final newline
/// would otherwise submit itself the moment it was inserted. Whether the remaining text
/// needs a confirmation is the terminal's decision, not this module's.
#[must_use]
pub fn body_for_terminal(body: &str) -> &str {
    body.trim_end_matches(['\r', '\n'])
}

/// Why a change to the library did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetSaveError {
    /// The name or the body cannot be used. Nothing was written.
    Problem(SnippetProblem),
    /// An imported file could not be parsed. Nothing was changed.
    Format(String),
    /// The file could not be read or written. Nothing was changed.
    Write(String),
}

impl SnippetSaveError {
    /// The reason in the interface language.
    ///
    /// A refused name or body is worded here, because it is something the user can fix;
    /// a storage failure is shown in the words the storage layer used, like every other
    /// file failure in the window.
    #[must_use]
    pub fn text(&self, locale: Locale) -> String {
        match self {
            Self::Problem(problem) => copy::snippet_problem_text(problem, locale),
            Self::Format(reason) => copy::fill(
                copy::snippet_vars_for(locale).import_failed,
                &[("reason", reason)],
            ),
            Self::Write(reason) => {
                let ux = copy::ux_for(locale);
                copy::fill(ux.snippet_save_failed_detail, &[("reason", reason)])
            }
        }
    }
}

/// Device-local preferences contain only opaque command IDs. In particular they
/// never copy command bodies or expand the versioned, synced library format.
const FAVORITES_FILE: &str = "snippet-favorites.json";

fn load_favorites(store: &SnippetStore) -> Result<BTreeSet<SnippetId>, String> {
    match std::fs::read(store.root().join(FAVORITES_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Clone, Debug)]
struct SearchEntry {
    name: String,
    other: String,
    chat: std::sync::OnceLock<ChatPreview>,
}

/// This index is shared by both ways of adding a command to Chat. Redact
/// before indexing, so matching a query cannot reveal a hidden token.
#[derive(Clone, Debug)]
pub(crate) struct ChatPreview {
    pub line: String,
    pub search: String,
}

impl ChatPreview {
    fn new(snippet: &Snippet) -> Self {
        let line = snippet
            .body()
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        let line = shellune_core::redact::redact_sensitive_text(line, &[])
            .text
            .replace('\t', " ");
        let search = format!(
            "snippet 片段 快捷命令 {} {} {} {}",
            snippet.name(),
            snippet.tags().join(" "),
            snippet
                .folder()
                .map(ToString::to_string)
                .unwrap_or_default(),
            line
        )
        .to_lowercase();
        Self { line, search }
    }
}

impl SearchEntry {
    fn index(book: &SnippetBook) -> Vec<Self> {
        book.snippets().iter().map(Self::from_snippet).collect()
    }

    fn from_snippet(snippet: &Snippet) -> Self {
        let mut other = snippet.body().to_lowercase();
        for tag in snippet.tags() {
            other.push_str("\n#");
            other.push_str(&tag.to_lowercase());
        }
        if let Some(folder) = snippet.folder() {
            other.push('\n');
            other.push_str(&folder.to_canonical().to_lowercase());
        }
        Self {
            name: snippet.name().to_lowercase(),
            other,
            chat: std::sync::OnceLock::new(),
        }
    }

    fn rank(&self, query: &str, words: &[&str]) -> Option<usize> {
        if query.is_empty() || self.name == query {
            return Some(0);
        }
        let mut outside_name = 0;
        for &word in words {
            if !self.name.contains(word) {
                if !self.other.contains(word) {
                    return None;
                }
                outside_name += 1;
            }
        }
        Some(if self.name.starts_with(query) {
            1
        } else {
            2 + outside_name
        })
    }
}

/// Rebuild once per library change, not once per key or animation frame.
#[derive(Clone, Debug)]
struct SearchIndex {
    entries: Vec<SearchEntry>,
    tags: Vec<String>,
    folders: Vec<GroupPath>,
}

impl SearchIndex {
    fn new(book: &SnippetBook) -> Self {
        let mut tags = BTreeMap::new();
        for tag in book.snippets().iter().flat_map(Snippet::tags) {
            tags.entry(tag.to_lowercase())
                .or_insert_with(|| tag.clone());
        }
        Self {
            entries: SearchEntry::index(book),
            tags: tags.into_values().collect(),
            folders: browsable_folders(book),
        }
    }
}

/// The saved commands, as the window has them.
#[derive(Clone, Debug)]
pub struct SnippetLibrary {
    favorites: Result<BTreeSet<SnippetId>, String>,
    search: SearchIndex,
    store: SnippetStore,
    book: SnippetBook,
    /// Why the file could not be read. While this is set, nothing is saved over it.
    read_problem: Option<String>,
    /// Why the last write failed, for the line under the list.
    write_problem: Option<String>,
    /// Writes are held back while another writer replaces the data files; a change
    /// is kept in the list and written by the window once that writer is done.
    hold: bool,
    /// The list changed while writes were held back.
    held: bool,
}

impl SnippetLibrary {
    /// Reads the library beside the other files of the window.
    ///
    /// A damaged or newer file is reported and kept: the list starts empty, every save is
    /// refused, and the dialog names the file that needs repairing. Reading a library
    /// inserts nothing into a terminal and opens no session.
    #[must_use]
    pub fn load(store: SnippetStore) -> Self {
        let (book, read_problem) = match store.load() {
            Ok(book) => (book, None),
            Err(error) => (SnippetBook::new(), Some(error.to_string())),
        };
        Self {
            favorites: load_favorites(&store),
            search: SearchIndex::new(&book),
            store,
            book,
            read_problem,
            write_problem: None,
            hold: false,
            held: false,
        }
    }

    pub(crate) fn chat_sources(&self) -> impl Iterator<Item = (&Snippet, &ChatPreview)> {
        self.snippets()
            .iter()
            .zip(&self.search.entries)
            .map(|(snippet, entry)| {
                (
                    snippet,
                    entry.chat.get_or_init(|| ChatPreview::new(snippet)),
                )
            })
    }

    pub fn tags(&self) -> &[String] {
        &self.search.tags
    }
    pub fn folders(&self) -> &[GroupPath] {
        &self.search.folders
    }

    pub fn favorite(&self, id: SnippetId) -> bool {
        self.favorites.as_ref().is_ok_and(|ids| ids.contains(&id))
    }

    /// Favorite snippets in saved order, for the on-demand terminal quick bar (R6).
    #[must_use]
    pub fn favorite_snippets(&self) -> Vec<&Snippet> {
        self.snippets()
            .iter()
            .filter(|snippet| self.favorite(snippet.id()))
            .collect()
    }

    pub fn toggle_favorite(&mut self, id: SnippetId) -> Result<(), String> {
        if self.get(id).is_none() {
            return Err(copy::ux().snippet_problem_unknown.to_owned());
        }
        let mut next = load_favorites(&self.store)?;
        if !next.remove(&id) {
            next.insert(id);
        }
        next.retain(|id| self.get(*id).is_some());
        let bytes = serde_json::to_vec(&next).map_err(|err| err.to_string())?;
        shellune_storage::write_atomic_file(self.store.root(), FAVORITES_FILE, &bytes)
            .map_err(|err| err.to_string())?;
        self.favorites = Ok(next);
        Ok(())
    }

    /// Shared ranking for the manager, quick picker and batch step picker. Stable
    /// ordering preserves library order among matches of equal quality.
    pub fn search_indices(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let words = query.split_whitespace().collect::<Vec<_>>();
        let mut ranked = self
            .search
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let rank = entry.rank(&query, &words)?;
                Some((rank, !self.favorite(self.snippets()[index].id()), index))
            })
            .collect::<Vec<_>>();
        ranked.sort_unstable();
        ranked.into_iter().map(|(_, _, index)| index).collect()
    }

    /// Where the commands are saved.
    #[must_use]
    pub fn store(&self) -> &SnippetStore {
        &self.store
    }

    /// The saved commands as the window holds them.
    #[must_use]
    pub fn book(&self) -> &SnippetBook {
        &self.book
    }

    /// Holds writes back: a change is kept in the list but not written until
    /// [`Self::release_writes`]. Used while a sync or an import replaces the files.
    pub fn hold_writes(&mut self) {
        self.hold = true;
    }

    /// Whether a change is being held back and is not on disk yet.
    #[must_use]
    pub fn has_held_writes(&self) -> bool {
        self.hold && self.held
    }

    /// Stops holding writes back; returns whether the list changed meanwhile, so the
    /// caller writes it (merged with what is on disk now).
    pub fn release_writes(&mut self) -> bool {
        self.hold = false;
        std::mem::take(&mut self.held)
    }

    /// Every saved command, in the order the list shows them.
    #[must_use]
    pub fn snippets(&self) -> &[Snippet] {
        self.book.snippets()
    }

    /// One command by id.
    #[must_use]
    pub fn get(&self, id: SnippetId) -> Option<&Snippet> {
        self.book.get(id)
    }

    /// The snippet that already uses `shortcut`, ignoring an edited record (T4).
    #[must_use]
    pub fn shortcut_owner(&self, shortcut: &str, excluding: Option<SnippetId>) -> Option<&Snippet> {
        self.snippets().iter().find(|snippet| {
            Some(snippet.id()) != excluding
                && snippet
                    .shortcut()
                    .is_some_and(|own| own.eq_ignore_ascii_case(shortcut))
        })
    }

    /// The snippet bound to a canonical shortcut, if any (T4).
    #[must_use]
    pub fn snippet_with_shortcut(&self, shortcut: &str) -> Option<&Snippet> {
        self.snippets().iter().find(|snippet| {
            snippet
                .shortcut()
                .is_some_and(|own| own.eq_ignore_ascii_case(shortcut))
        })
    }

    /// Whether the file can be written at all.
    ///
    /// False only while the file that is there could not be read: writing an empty library
    /// over it would destroy whatever the user really had.
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.read_problem.is_none()
    }

    /// Why the saved file could not be read.
    #[must_use]
    pub fn read_problem(&self) -> Option<&str> {
        self.read_problem.as_deref()
    }

    /// Why the last write failed.
    #[must_use]
    pub fn write_problem(&self) -> Option<&str> {
        self.write_problem.as_deref()
    }

    /// Adds a command without tags or a folder and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when the name or body is unusable, or when the file
    /// could not be written. Nothing changes in either case.
    #[cfg(test)]
    pub fn create(&mut self, name: &str, body: &str) -> Result<SnippetId, SnippetSaveError> {
        self.create_labelled(name, body, &[], None)
    }

    /// Adds a command with its tags and folder in one write (R2).
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when the name, the body or a tag is unusable, or
    /// when the file could not be written. Nothing changes in either case.
    #[cfg(test)]
    pub fn create_labelled(
        &mut self,
        name: &str,
        body: &str,
        tags: &[String],
        folder: Option<GroupPath>,
    ) -> Result<SnippetId, SnippetSaveError> {
        self.create_with_options(
            name,
            body,
            tags,
            folder,
            SnippetSendMode::AllAtOnce,
            None,
            None,
        )
    }

    /// Adds a command with tags, folder, segmented send options and shortcut in one write (R2, R6, T4).
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when any field is invalid or the file could not be written.
    #[allow(clippy::too_many_arguments)]
    pub fn create_with_options(
        &mut self,
        name: &str,
        body: &str,
        tags: &[String],
        folder: Option<GroupPath>,
        send_mode: SnippetSendMode,
        line_delay_ms: Option<u32>,
        shortcut: Option<&str>,
    ) -> Result<SnippetId, SnippetSaveError> {
        let mut next = self.book.clone();
        let id = next.create(name, body).map_err(SnippetSaveError::Problem)?;
        next.set_labels(id, tags.iter().cloned(), folder)
            .map_err(SnippetSaveError::Problem)?;
        next.set_send_options(id, send_mode, line_delay_ms)
            .map_err(SnippetSaveError::Problem)?;
        next.set_shortcut(id, shortcut)
            .map_err(SnippetSaveError::Problem)?;
        self.commit(next)?;
        Ok(id)
    }

    /// Changes one command's name, body, tags, folder, send options and shortcut in one write (R2, R6, T4).
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when the record is gone, a field is unusable, or the
    /// file could not be written. Nothing changes in those cases.
    #[allow(clippy::too_many_arguments)]
    pub fn replace_with_options(
        &mut self,
        id: SnippetId,
        name: &str,
        body: &str,
        tags: &[String],
        folder: Option<GroupPath>,
        send_mode: SnippetSendMode,
        line_delay_ms: Option<u32>,
        shortcut: Option<&str>,
    ) -> Result<(), SnippetSaveError> {
        let mut next = self.book.clone();
        next.replace(id, name, body)
            .map_err(SnippetSaveError::Problem)?;
        next.set_labels(id, tags.iter().cloned(), folder)
            .map_err(SnippetSaveError::Problem)?;
        next.set_send_options(id, send_mode, line_delay_ms)
            .map_err(SnippetSaveError::Problem)?;
        next.set_shortcut(id, shortcut)
            .map_err(SnippetSaveError::Problem)?;
        self.commit(next)
    }

    /// Reads a JSON or text file and merges its commands into the library (T4/R3).
    ///
    /// `shortcut_problem` refuses an imported shortcut that would collide with a
    /// built-in action; the refused record is skipped and reported in the result.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError::Format`] for an unreadable or invalid file, or
    /// [`SnippetSaveError::Write`] when the merged library cannot be written.
    pub fn import_snippets_from_path(
        &mut self,
        path: &Path,
        shortcut_problem: impl FnMut(&str) -> Option<String>,
    ) -> Result<SnippetImportReport, SnippetSaveError> {
        let (next, report) =
            shellune_storage::import_snippets_from_path_with(self.book(), path, shortcut_problem)
                .map_err(SnippetSaveError::Format)?;
        if report.imported > 0 {
            self.commit(next)?;
        }
        Ok(report)
    }

    /// Writes the library to `path` as JSON or one command per line (T4/R3).
    ///
    /// # Errors
    ///
    /// Returns the serialisation or filesystem error.
    pub fn export_snippets_to_path(
        &self,
        path: &Path,
        format: SnippetExportFormat,
    ) -> Result<(), String> {
        shellune_storage::export_snippets_to_path(self.book(), path, format)
    }

    /// Removes one command. Returns whether there was one to remove.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when the file could not be written; the list then
    /// still holds the command, because the file still does.
    pub fn remove(&mut self, id: SnippetId) -> Result<bool, SnippetSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove(id).is_some();
        if removed {
            self.commit(next)?;
        }
        Ok(removed)
    }

    /// Writes `next`, and adopts it only once the file has it.
    fn commit(&mut self, next: SnippetBook) -> Result<(), SnippetSaveError> {
        if let Some(problem) = self.read_problem.clone() {
            let reason = format!("{} · {}", self.store.path().display(), problem.trim());
            self.write_problem = Some(reason.clone());
            return Err(SnippetSaveError::Write(reason));
        }
        if self.hold {
            self.search = SearchIndex::new(&next);
            self.book = next;
            self.held = true;
            self.write_problem = None;
            return Ok(());
        }
        match self.store.save(&next) {
            Ok(()) => {
                self.search = SearchIndex::new(&next);
                self.book = next;
                self.write_problem = None;
                Ok(())
            }
            Err(error) => {
                // The storage layer's own words: a path, a permission, a full disk. The
                // list keeps what it had, because the file still holds it.
                let reason = error.to_string();
                self.write_problem = Some(reason.clone());
                Err(SnippetSaveError::Write(reason))
            }
        }
    }
}

/// Values as typed. Keeping the initial form separate means that a new
/// copy can be closed without a prompt until the user changes something.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CommandDraft {
    pub name: String,
    pub body: String,
    pub tags: String,
    pub folder: String,
    pub send_mode: SnippetSendMode,
    pub line_delay: String,
    pub shortcut: String,
}

impl From<&Snippet> for CommandDraft {
    fn from(snippet: &Snippet) -> Self {
        Self {
            name: snippet.name().to_owned(),
            body: snippet.body().to_owned(),
            tags: snippet.tags().join(", "),
            folder: snippet
                .folder()
                .map(GroupPath::to_canonical)
                .unwrap_or_default(),
            send_mode: snippet.send_mode(),
            line_delay: snippet
                .line_delay_ms_option()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            shortcut: snippet.shortcut().unwrap_or_default().to_owned(),
        }
    }
}

/// Editable fields for a new command, a copy, or an existing saved command.
pub struct SnippetEditor {
    pub original: Option<Snippet>,
    pub initial: CommandDraft,
    pub name: Entity<TextField>,
    pub body: Entity<TextArea>,
    pub tags: Entity<TextField>,
    pub folder: Entity<TextField>,
    pub send_mode: SnippetSendMode,
    pub mode_focus: gpui::FocusHandle,
    pub line_delay: Entity<TextField>,
    pub shortcut: Entity<TextField>,
    pub problem: Option<String>,
    pub discarding: bool,
}

impl SnippetEditor {
    pub fn is_new(&self) -> bool {
        self.original.is_none()
    }

    pub fn changed(&self, cx: &gpui::App) -> bool {
        let initial = &self.initial;
        initial.name != self.name.read(cx).text()
            || initial.body != self.body.read(cx).text()
            || initial.tags != self.tags.read(cx).text()
            || initial.folder != self.folder.read(cx).text()
            || initial.shortcut != self.shortcut.read(cx).text()
            || initial.send_mode != self.send_mode
            || self.send_mode == SnippetSendMode::LineByLine
                && initial.line_delay != self.line_delay.read(cx).text()
    }

    pub fn source_changed(&self, library: &SnippetLibrary) -> bool {
        self.original
            .as_ref()
            .is_some_and(|old| library.get(old.id()) != Some(old))
    }

    pub fn focus_order(&self, cx: &gpui::App) -> Vec<gpui::FocusHandle> {
        let mut order = vec![
            self.name.read(cx).focus_handle().clone(),
            self.body.read(cx).focus_handle().clone(),
            self.tags.read(cx).focus_handle().clone(),
            self.folder.read(cx).focus_handle().clone(),
            self.mode_focus.clone(),
        ];
        if self.send_mode == SnippetSendMode::LineByLine {
            order.push(self.line_delay.read(cx).focus_handle().clone());
        }
        order.push(self.shortcut.read(cx).focus_handle().clone());
        order
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    Tag,
    Folder,
}

/// Bind keyboard and pointer actions to the connection and group the user saw.
/// A reconnect can reuse a session id with a different generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandTarget {
    pub source: shellune_core::EventTag,
    pub broadcast: Option<Vec<shellune_core::EventTag>>,
}

/// The manager's own state: the editor, the deletion question and the row the keyboard is
/// on. The library itself is [`SnippetLibrary`]; nothing here is saved.
#[derive(Default)]
pub struct SnippetsPanel {
    editor: Option<SnippetEditor>,
    pending_delete: Option<SnippetId>,
    pub destructive: bool,
    selected: usize,
    search: Option<Entity<TextField>>,
    query: String,
    scroll: UniformListScrollHandle,
    pub target: Option<CommandTarget>,
    pub preview: gpui::ScrollHandle,
    pub labels_scroll: gpui::ScrollHandle,
    pub filters_scroll: UniformListScrollHandle,
    pub filter_cursor: usize,
    pub favorites_only: bool,
    pub expanded_filter: Option<FilterKind>,

    /// The tag the list is narrowed to (R2).
    tag: Option<String>,
    /// The folder the list is browsing, with everything under it (R2).
    folder: Option<GroupPath>,
}

impl SnippetsPanel {
    /// An empty panel.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn reset_preview(&mut self) {
        self.preview = gpui::ScrollHandle::new();
        self.labels_scroll = gpui::ScrollHandle::new();
    }

    pub fn reset_selection(&mut self) {
        self.selected = 0;
        self.reset_preview();
        self.keep();
        self.scroll_to_selected();
    }

    /// The tag the list is narrowed to, if any (R2).
    #[must_use]
    pub fn tag_filter(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    /// Narrows the list to one tag, or shows every tag again with `None`.
    pub fn set_tag_filter(&mut self, tag: Option<String>) {
        if self.tag != tag {
            self.tag = tag;
            self.reset_selection();
        }
    }

    /// The folder the list is browsing, if any (R2).
    #[must_use]
    pub fn folder_filter(&self) -> Option<&GroupPath> {
        self.folder.as_ref()
    }

    /// Browses one folder (and its sub-folders), or every folder again with `None`.
    pub fn set_folder_filter(&mut self, folder: Option<GroupPath>) {
        if self.folder != folder {
            self.folder = folder;
            self.reset_selection();
        }
    }

    /// Scroll handle for the snippet list so keyboard navigation stays in view.
    #[must_use]
    pub fn scroll(&self) -> &UniformListScrollHandle {
        &self.scroll
    }

    /// Scrolls the list so the currently selected row is visible.
    pub fn scroll_to_selected(&self) {
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Center);
    }

    /// The search field that narrows the snippet list, while initialized.
    #[must_use]
    pub fn search_field(&self) -> Option<&Entity<TextField>> {
        self.search.as_ref()
    }

    /// Installs the search field for the manager dialog.
    pub fn set_search_field(&mut self, field: Entity<TextField>) {
        self.search = Some(field);
    }

    /// Replaces the search phrase, returning whether it changed.
    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        let query = query.into();
        if self.query == query {
            return false;
        }
        self.query = query;
        self.expanded_filter = None;
        self.reset_selection();
        true
    }

    fn includes(&self, snippet: &Snippet) -> bool {
        self.tag.as_deref().is_none_or(|tag| has_tag(snippet, tag))
            && self
                .folder
                .as_ref()
                .is_none_or(|folder| in_folder(snippet, folder))
    }

    pub fn results(&self, library: &SnippetLibrary) -> Vec<usize> {
        let mut matches = library.search_indices(&self.query);
        matches.retain(|&index| {
            let snippet = &library.snippets()[index];
            (!self.favorites_only || library.favorite(snippet.id())) && self.includes(snippet)
        });
        matches
    }

    /// The row the keyboard is on.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Moves the row highlight inside `len` rows.
    pub fn select(&mut self, index: usize, len: usize) {
        let selected = if len == 0 { 0 } else { index.min(len - 1) };
        if self.selected != selected {
            self.reset_preview();
            self.keep();
        }
        self.selected = selected;
    }

    /// Steps the highlighted row, wrapping at both ends.
    pub fn step(&mut self, delta: isize, len: usize) {
        self.select(crate::app::palette::step(self.selected, delta, len), len);
    }

    /// The command whose deletion is waiting for an answer.
    #[must_use]
    pub fn pending_delete(&self) -> Option<SnippetId> {
        self.pending_delete
    }

    /// Asks whether one command may be deleted.
    pub fn ask_delete(&mut self, id: SnippetId) {
        self.pending_delete = Some(id);
        self.destructive = false;
    }

    /// Drops the deletion question without deleting anything.
    pub fn keep(&mut self) {
        self.pending_delete = None;
    }

    /// The editor, while one is open.
    #[must_use]
    pub fn editor(&self) -> Option<&SnippetEditor> {
        self.editor.as_ref()
    }

    /// The editor, when the drawing code has to read what its fields hold.
    #[must_use]
    pub fn editor_mut(&mut self) -> Option<&mut SnippetEditor> {
        self.editor.as_mut()
    }

    /// Opens an editor, which answers any deletion question that was standing.
    pub fn begin_edit(&mut self, editor: SnippetEditor) {
        self.editor = Some(editor);
        self.pending_delete = None;
    }

    /// Closes the editor, keeping the row highlight where it was.
    pub fn end_edit(&mut self) -> Option<SnippetEditor> {
        self.editor.take()
    }

    /// Whether an editor is open.
    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.editor.is_some()
    }
}

/// The command body as one line, for a list row: breaks become a visible mark.
///
/// A row has one line's height, so the body is shown on one line; the break it contains is
/// still visible there rather than looking like a space that was typed.
#[must_use]
pub fn body_preview(body: &str, max_chars: usize) -> String {
    let flat = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut preview = String::new();
    let mut used = 0;
    for character in flat.chars() {
        let piece = if character == '\n' { "\\n" } else { "" };
        let added = if character == '\n' { 2 } else { 1 };
        if used + added > max_chars {
            preview.push('…');
            return preview;
        }
        used += added;
        if piece.is_empty() {
            preview.push(character);
        } else {
            preview.push_str(piece);
        }
    }
    preview
}

/// The hover preview of one command row or picker result: name, folder, shortcut
/// and the complete multi-line body, plus any keys the row adds (T4/R3).
#[must_use]
pub fn command_tooltip(snippet: &Snippet, keys: Option<&str>) -> String {
    let mut tip = snippet.name().to_owned();
    if let Some(folder) = snippet.folder() {
        tip.push_str("  ");
        tip.push_str(&folder.to_canonical());
    }
    if let Some(shortcut) = snippet.shortcut() {
        tip.push('\n');
        tip.push_str(&crate::app::keymap::keystroke_label(
            shortcut,
            crate::app::nav::Platform::current(),
        ));
    }
    tip.push('\n');
    tip.push_str(snippet.body());
    if let Some(keys) = keys {
        tip.push('\n');
        tip.push_str(keys);
    }
    tip
}

/// Whether `snippet` carries `tag`, compared without regard to case (R2).
#[must_use]
pub fn has_tag(snippet: &Snippet, tag: &str) -> bool {
    let tag = tag.to_lowercase();
    snippet.tags().iter().any(|own| own.to_lowercase() == tag)
}

/// Whether `snippet` is filed in `folder` or in a folder under it (R2).
#[must_use]
pub fn in_folder(snippet: &Snippet, folder: &GroupPath) -> bool {
    snippet.folder().is_some_and(|own| own.starts_with(folder))
}

/// Every folder the list can browse: each folder in use and every folder above one,
/// sorted so a folder comes right before what is inside it (R2).
#[must_use]
pub fn browsable_folders(book: &SnippetBook) -> Vec<GroupPath> {
    let mut folders = BTreeSet::new();
    for folder in book.folders() {
        let mut current = Some(folder);
        while let Some(path) = current {
            current = path.parent();
            folders.insert(path);
        }
    }
    folders.into_iter().collect()
}

/// The tags typed into the editor: separated by commas (`,` or `，`), trimmed, blanks
/// dropped. The library still checks and de-duplicates them on save.
#[must_use]
pub fn parse_tags(text: &str) -> Vec<String> {
    text.split([',', '，'])
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The folder typed into the editor: empty means none, otherwise a `/` separated path
/// checked by the same rule as a host group.
///
/// # Errors
///
/// Returns the reason the path is refused.
pub fn parse_folder(text: &str) -> Result<Option<GroupPath>, GroupPathError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    GroupPath::parse(text).map(Some)
}

/// The first problem in a body's variables, which the editor shows under the body (R2).
#[must_use]
pub fn template_problem(body: &str) -> Option<TemplateError> {
    Template::parse_lenient(body).errors().first().cloned()
}

/// The variables a body asks for, once each, in the order they first appear (R2).
#[must_use]
pub fn template_variables(body: &str) -> Vec<TemplateVariable> {
    Template::parse_lenient(body).variables()
}

/// Substitution reports byte ranges in the rendered text, so the UI can
/// highlight values without looking for them in unrelated parts of the script.
pub fn preview_values(
    body: &str,
    values: &HashMap<String, String>,
    mut slot: impl FnMut(&str, std::ops::Range<usize>),
) -> String {
    let template = Template::parse_lenient(body);
    let mut out = String::new();
    for part in template.parts() {
        match part {
            TemplatePart::Text(text) => out.push_str(text),
            TemplatePart::Variable { name, .. } => {
                let start = out.len();
                match values.get(name) {
                    Some(value) => out.push_str(value),
                    None => {
                        out.push_str("{{");
                        out.push_str(name);
                        out.push_str("}}");
                    }
                }
                slot(name, start..out.len());
            }
        }
    }
    out
}

/// Resolve escapes in a template that doesn't ask for any values. The
/// underlying command stays untouched when copying the original template.
pub fn static_command(body: &str) -> std::borrow::Cow<'_, str> {
    if body.contains("\\{{") {
        std::borrow::Cow::Owned(preview_values(body, &HashMap::new(), |_, _| {}))
    } else {
        std::borrow::Cow::Borrowed(body)
    }
}

/// Whether a field holding `text` leaves `variable` without a value (R2): only a
/// variable with no default can be missing, and only while its field is empty.
#[must_use]
pub fn value_missing(variable: &TemplateVariable, text: &str) -> bool {
    text.is_empty() && variable.default.is_none()
}

/// The values `variables` are filled in with (R2): what each field holds, or the
/// variable's default for a field left empty. A variable with neither is left out, so
/// it reads as missing. A default may itself be empty (`{{flags:}}`).
#[must_use]
pub fn filled_values(
    variables: &[TemplateVariable],
    typed: &HashMap<String, String>,
) -> HashMap<String, String> {
    variables
        .iter()
        .filter_map(|variable| {
            let value = typed
                .get(&variable.name)
                .filter(|value| !value.is_empty())
                .or(variable.default.as_ref())?;
            Some((variable.name.clone(), value.clone()))
        })
        .collect()
}

/// The body with every variable replaced by the value filled in for it (R2).
///
/// A value left empty falls back to the variable's default, as R2 asks: only a
/// variable that has neither a value nor a default stops the command. Values are
/// inserted as typed and are not read again. A broken `{{...}}` is kept as written, as
/// the editor warned.
///
/// # Errors
///
/// Returns the first variable that has no value and no default.
pub fn render_template(
    body: &str,
    values: &HashMap<String, String>,
) -> Result<String, TemplateError> {
    let template = Template::parse_lenient(body);
    let filled = filled_values(&template.variables(), values);
    template.render(&filled)
}

/// Checks a command as the editor would, without saving it.
///
/// The dialog asks this before it builds a picture of what will be saved, so the same rule
/// that refuses a save is the one that draws the warning.
#[must_use]
pub fn draft_problem(name: &str, body: &str) -> Option<SnippetProblem> {
    shellune_core::check_snippet_name(name)
        .and_then(|()| shellune_core::check_snippet_body(body))
        .err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shellune-app-snippets-{}-{}-{tag}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_damaged_library_is_never_written_over_and_closes_every_save() {
        let dir = scratch("damaged");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = SnippetStore::at(&dir);
        std::fs::write(store.path(), b"{not json").expect("write");
        let mut library = SnippetLibrary::load(store.clone());
        assert!(!library.can_write());
        assert!(library.read_problem().is_some());
        assert!(library.snippets().is_empty());

        let error = library
            .create("deploy", "make deploy")
            .expect_err("nothing may be written over an unreadable file");
        assert!(matches!(error, SnippetSaveError::Write(_)));
        assert_eq!(
            std::fs::read(store.path()).expect("the file is still there"),
            b"{not json".to_vec(),
            "the unreadable file is exactly as it was"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
