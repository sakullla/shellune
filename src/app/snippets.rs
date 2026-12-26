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

use shellune_core::{
    GroupPath, GroupPathError, Snippet, SnippetBook, SnippetId, SnippetProblem, SnippetSendMode,
    Template, TemplateError, TemplatePart, TemplateVariable,
};
use shellune_storage::SnippetStore;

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
        self.create_with_options(name, body, tags, folder, SnippetSendMode::AllAtOnce, None)
    }

    /// Adds a command with tags, folder, and segmented send options in one write (R2, R6).
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when any field is invalid or the file could not be written.
    pub fn create_with_options(
        &mut self,
        name: &str,
        body: &str,
        tags: &[String],
        folder: Option<GroupPath>,
        send_mode: SnippetSendMode,
        line_delay_ms: Option<u32>,
    ) -> Result<SnippetId, SnippetSaveError> {
        let mut next = self.book.clone();
        let id = next.create(name, body).map_err(SnippetSaveError::Problem)?;
        next.set_labels(id, tags.iter().cloned(), folder)
            .map_err(SnippetSaveError::Problem)?;
        next.set_send_options(id, send_mode, line_delay_ms)
            .map_err(SnippetSaveError::Problem)?;
        self.commit(next)?;
        Ok(id)
    }

    /// Changes one command's name, body, tags and folder in one write (R2).
    ///
    /// # Errors
    ///
    /// Returns [`SnippetSaveError`] when the record is gone, a field is unusable, or the
    /// file could not be written. Nothing changes in those cases.
    #[cfg(test)]
    pub fn replace_labelled(
        &mut self,
        id: SnippetId,
        name: &str,
        body: &str,
        tags: &[String],
        folder: Option<GroupPath>,
    ) -> Result<(), SnippetSaveError> {
        let (send_mode, line_delay_ms) = self
            .get(id)
            .map(|snippet| (snippet.send_mode(), snippet.line_delay_ms_option()))
            .unwrap_or((SnippetSendMode::AllAtOnce, None));
        self.replace_with_options(id, name, body, tags, folder, send_mode, line_delay_ms)
    }

    /// Changes one command's name, body, tags, folder, and segmented send options in one write (R2, R6).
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
    ) -> Result<(), SnippetSaveError> {
        let mut next = self.book.clone();
        next.replace(id, name, body)
            .map_err(SnippetSaveError::Problem)?;
        next.set_labels(id, tags.iter().cloned(), folder)
            .map_err(SnippetSaveError::Problem)?;
        next.set_send_options(id, send_mode, line_delay_ms)
            .map_err(SnippetSaveError::Problem)?;
        self.commit(next)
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

    /// Unranked selection used by the legacy filter tests.
    #[cfg(test)]
    pub fn filtered_indices(&self, snippets: &[Snippet]) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        let words = query.split_whitespace().collect::<Vec<_>>();
        snippets
            .iter()
            .enumerate()
            .filter_map(|(index, snippet)| {
                (self.includes(snippet)
                    && SearchEntry::from_snippet(snippet)
                        .rank(&query, &words)
                        .is_some())
                .then_some(index)
            })
            .collect()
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

#[cfg(test)]
fn template_preview(body: &str, values: &HashMap<String, String>) -> String {
    preview_values(body, values, |_, _| {})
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
    fn snippet_search_ranks_and_persists_favorites_without_changing_library_data() {
        let dir = scratch("favorites");
        let store = SnippetStore::at(&dir);
        let mut library = SnippetLibrary::load(store.clone());
        let favorite = library
            .create_labelled(
                "qa",
                "deploy",
                &["Service".to_owned()],
                parse_folder("运维/发布").unwrap(),
            )
            .unwrap();
        library.create("deploy", "other").unwrap();
        let third = library.create("check", "pwd").unwrap();
        let original = std::fs::read(store.path()).unwrap();
        library.toggle_favorite(third).unwrap();
        library.toggle_favorite(favorite).unwrap();
        let mut loaded = SnippetLibrary::load(store.clone());
        assert_eq!(loaded.search_indices(""), [0, 2, 1]);
        assert_eq!(loaded.search_indices("deploy"), [1, 0]);
        assert_eq!(loaded.search_indices("运维 #SERVICE deploy"), [0]);
        loaded.toggle_favorite(favorite).unwrap();
        assert_eq!(loaded.search_indices(""), [2, 0, 1]);
        assert_eq!(std::fs::read(store.path()).unwrap(), original);
        let file = dir.join(FAVORITES_FILE);
        std::fs::write(&file, "broken").unwrap();
        let mut damaged = SnippetLibrary::load(store);
        assert!(damaged.toggle_favorite(third).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "broken");
        assert_eq!(damaged.search_indices("运维 #Service"), [0]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    async fn unfavoriting_a_snippet_cancels_its_delete_question_before_showing_another(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::app::{ShelluneView, workspace::Workspace};
        use shellune_storage::{HostStore, TrustStore};
        let root = scratch("favorite-delete");
        let store = SnippetStore::at(&root);
        let mut library = SnippetLibrary::load(store.clone());
        let first = library.create("deploy", "echo A").unwrap();
        let second = library.create("deploy", "echo B").unwrap();
        library.toggle_favorite(first).unwrap();
        library.toggle_favorite(second).unwrap();
        let hosts = HostStore::at(&root);
        let trust = TrustStore::at(&root);
        let (view, cx) = cx.add_window_view(move |_, cx| {
            ShelluneView::with_store_and_trust(cx, Workspace::new(), hosts, trust)
        });
        cx.update(|_, app| view.update(app, |v, cx| v.open_snippets(false, cx)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"));
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };
        click(cx, "snippets.favorites");
        click(cx, "snippet.delete.0");
        assert!(cx.debug_bounds("snippet.delete.question").is_some());
        click(cx, "snippet.favorite.0");
        assert!(cx.debug_bounds("snippet.insert.1").is_some());
        // GPUI retains old selector bounds. Inspect the current selection
        // and confirmation state as well as the newly visible B action.
        cx.update(|_, app| {
            let view = view.read(app);
            let panel = view.snippet_panel();
            assert_eq!(panel.pending_delete(), None);
            assert_eq!(panel.results(view.snippets()), [1]);
        });
        assert_eq!(store.load().unwrap().len(), 2);
        click(cx, "snippet.delete.1");
        click(cx, "snippet.delete.yes");
        let remaining = store.load().unwrap();
        assert!(remaining.get(first).is_some());
        assert!(remaining.get(second).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    async fn snippet_detail_starts_only_a_draft_and_fills_parameters_before_handoff(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::app::{ShelluneView, workspace::Workspace};
        use shellune_storage::{HostStore, TrustStore};
        let root = scratch("batch-command");
        let mut book = SnippetBook::new();
        book.create("static", "uname -a").unwrap();
        book.create("release", "./copy_image.sh {{service}}:{{tag:stable}}")
            .unwrap();
        SnippetStore::at(&root).save(&book).unwrap();
        let store = HostStore::at(&root);
        let trust = TrustStore::at(&root);
        let (view, cx) = cx.add_window_view(move |_, cx| {
            ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
        });
        for (index, expected) in [(0, "uname -a"), (1, "./copy_image.sh web:stable")] {
            cx.update(|_, app| view.update(app, |v, cx| v.open_snippets(false, cx)));
            cx.run_until_parked();
            if index == 1 {
                cx.simulate_keystrokes("down");
                cx.run_until_parked();
            }
            let button = cx
                .debug_bounds(if index == 0 {
                    "snippet.batch.0"
                } else {
                    "snippet.batch.1"
                })
                .unwrap();
            cx.simulate_click(button.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            if index == 1 {
                assert!(cx.debug_bounds("snippet.fill").is_some());
                assert!(cx.debug_bounds("snippet.fill.batch").is_none());
                cx.simulate_input("web");
                cx.run_until_parked();
                let confirm = cx.debug_bounds("snippet.fill.confirm").unwrap();
                cx.simulate_click(confirm.center(), gpui::Modifiers::default());
                cx.run_until_parked();
            }
            cx.update(|_, app| {
                let panel = view.read(app).batch_panel();
                assert!(panel.view().is_editor());
                assert!(panel.active_run().is_none());
                assert_eq!(panel.steps()[0].read(app).text(), expected);
            });
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    async fn snippet_workspace_reaches_the_last_result_and_preserves_it_in_the_picker(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::app::{ShelluneView, copy::Locale, theme::ThemeChoice, workspace::Workspace};
        use gpui::{Modifiers, px, size};
        use shellune_storage::{HostStore, TrustStore};
        let dir = scratch("large-workspace");
        let mut book = SnippetBook::new();
        for i in 0..360 {
            let id = book
                .create(
                    format!("发布 {i:03}"),
                    format!("echo {i}\n./deploy {{{{service}}}}"),
                )
                .unwrap();
            book.set_labels(
                id,
                [format!("service{i}")],
                parse_folder(&format!("运维/项目{i}")).unwrap(),
            )
            .unwrap();
        }
        SnippetStore::at(&dir).save(&book).unwrap();
        let store = HostStore::at(&dir);
        let trust = TrustStore::at(&dir);
        let (view, cx) = cx.add_window_view(move |_, cx| {
            ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
        });
        cx.update(|_, app| {
            app.bind_keys(crate::app::key_bindings(
                crate::app::nav::Platform::current(),
            ))
        });
        for (width, height, theme, locale) in [
            (1120.0, 734.0, ThemeChoice::Light, Locale::Chinese),
            (720.0, 480.0, ThemeChoice::Dark, Locale::English),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme, cx);
                    view.set_capture_locale(locale, cx);
                    view.open_snippets(false, cx);
                })
            });

            cx.run_until_parked();
            cx.simulate_keystrokes("up");
            cx.run_until_parked();
            let list = cx.debug_bounds("snippets.list").expect("result list");
            let row = cx
                .debug_bounds("snippet.row.359")
                .expect("last row is visible");
            let detail = cx.debug_bounds("snippet.detail").expect("detail");
            assert!(
                row.top() >= list.top() - px(1.) && row.bottom() <= list.bottom() + px(1.),
                "{row:?} outside {list:?}"
            );
            assert!(
                detail.left() >= list.right() && detail.right() <= px(width),
                "{detail:?} overlaps {list:?}"
            );
            assert!(cx.debug_bounds("snippet.insert.359").unwrap().bottom() <= px(height));
            let duplicate = cx.debug_bounds("snippet.duplicate.359").unwrap();
            cx.simulate_click(duplicate.center(), Modifiers::default());
            cx.run_until_parked();
            cx.update(|_, app| {
                let editor = view.read(app).snippet_panel().editor().unwrap();
                assert!(editor.is_new());
                assert_eq!(editor.folder.read(app).text(), "运维/项目359");
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("snippet.duplicate.359").is_some());
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            cx.update(|_, app| view.update(app, |view, cx| view.open_snippet_picker(cx)));
            cx.run_until_parked();
            cx.simulate_keystrokes("up");
            cx.run_until_parked();
            let list = cx.debug_bounds("snippet.picker.list").unwrap();
            let row = cx
                .debug_bounds("snippet.picker.row.359")
                .expect("keyboard follows the cursor");
            assert!(
                row.top() >= list.top() - px(1.) && row.bottom() <= list.bottom() + px(1.),
                "{row:?} outside {list:?}"
            );
            cx.simulate_input("运维 #service359");
            cx.run_until_parked();
            assert_eq!(
                cx.update(|_, app| view.read(app).snippet_picker_names_for_test()),
                ["发布 359"]
            );
            cx.simulate_input(" missing");
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("snippet.picker.empty").is_some());
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_library_reads_its_file_and_saves_through_it() {
        let dir = scratch("round-trip");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        assert!(library.can_write());
        let id = library
            .create("deploy", "make deploy")
            .expect("the command is saved");
        assert_eq!(library.snippets().len(), 1);
        assert_eq!(library.get(id).map(Snippet::name), Some("deploy"));

        // The restart: a new library on the same directory.
        let restarted = SnippetLibrary::load(SnippetStore::at(&dir));
        assert_eq!(restarted.snippets().len(), 1);
        assert_eq!(restarted.snippets()[0].id(), id);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_refused_draft_changes_neither_the_list_nor_the_file() {
        let dir = scratch("refused");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        let error = library
            .create("  ", "ls")
            .expect_err("an empty name is refused");
        assert_eq!(error, SnippetSaveError::Problem(SnippetProblem::EmptyName));
        assert!(library.snippets().is_empty());
        assert!(
            !SnippetStore::at(&dir).path().exists(),
            "a refused draft writes no file"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chat_suggestions_refresh_their_redacted_index_after_editing() {
        let dir = scratch("chat-index");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        let id = library
            .create(
                "Login",
                "curl --api-key=sk-proj-AbCdEf0123456789XyZaBcDeF\nexit 0",
            )
            .unwrap();
        let (_, first) = library.chat_sources().next().unwrap();
        assert!(!first.line.contains("AbCdEf01"));
        assert!(!first.search.contains("abcdef01"));
        assert!(first.search.contains("login") && first.search.contains("curl"));
        assert!(!first.search.contains("exit 0"));
        assert!(std::ptr::eq(
            first,
            library.chat_sources().next().unwrap().1
        ));
        library
            .replace_labelled(id, "Check", "uname -a", &parse_tags("Status"), None)
            .unwrap();
        let (_, changed) = library.chat_sources().next().unwrap();
        assert!(!changed.search.contains("login"));
        assert!(changed.search.contains("status") && changed.search.contains("uname"));
        library.remove(id).unwrap();
        assert_eq!(library.chat_sources().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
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

    #[test]
    fn removing_a_command_removes_it_from_the_file_too() {
        let dir = scratch("remove");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        let id = library.create("one", "echo one").expect("saved");
        assert!(library.remove(id).expect("removed"));
        assert!(library.snippets().is_empty());
        assert!(!library.remove(id).expect("nothing to remove"));
        let restarted = SnippetLibrary::load(SnippetStore::at(&dir));
        assert!(restarted.snippets().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_inserted_body_drops_its_trailing_line_breaks() {
        assert_eq!(body_for_terminal("make deploy\n"), "make deploy");
        assert_eq!(body_for_terminal("one\ntwo\r\n"), "one\ntwo");
        assert_eq!(
            body_for_terminal("one\n\ntwo"),
            "one\n\ntwo",
            "a break inside the body is part of the command"
        );
    }

    #[test]
    fn a_preview_shows_line_breaks_and_stops_at_its_limit() {
        assert_eq!(
            body_preview("echo one\necho two", 40),
            "echo one\\necho two"
        );
        assert_eq!(body_preview("echo one", 7), "echo on…");
        assert_eq!(body_preview("你好", 40), "你好");
    }

    #[test]
    fn the_panel_keeps_its_row_inside_the_list() {
        let mut panel = SnippetsPanel::new();
        assert_eq!(panel.selected(), 0);
        panel.step(1, 3);
        assert_eq!(panel.selected(), 1);
        panel.step(-2, 3);
        assert_eq!(panel.selected(), 2, "stepping wraps");
        panel.select(9, 3);
        assert_eq!(panel.selected(), 2, "a stale row is clamped");
        panel.select(9, 0);
        assert_eq!(panel.selected(), 0);
    }

    #[test]
    fn a_deletion_question_is_answered_one_way_or_the_other() {
        let mut panel = SnippetsPanel::new();
        let id = SnippetId::new();
        panel.ask_delete(id);
        assert_eq!(panel.pending_delete(), Some(id));
        panel.keep();
        assert_eq!(panel.pending_delete(), None);
        panel.ask_delete(id);
        assert!(panel.editor().is_none());
        panel.end_edit();
        assert!(!panel.is_editing());
    }

    #[test]
    fn a_draft_is_checked_with_the_rule_the_library_uses() {
        assert_eq!(draft_problem(" ", "ls"), Some(SnippetProblem::EmptyName));
        assert_eq!(draft_problem("ls", "ls"), None);
    }

    #[test]
    fn body_preview_counts_cjk_characters_not_utf8_bytes() {
        let chinese = "一二三四五六七八九十";
        assert_eq!(body_preview(chinese, 10), chinese);
        assert_eq!(body_preview(chinese, 5), "一二三四五…");
        assert_eq!(body_preview("部署\n重启服务", 6), "部署\\n重启…");
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_labelled_command_is_saved_with_its_tags_and_folder_in_format_two() {
        let dir = scratch("labels");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        let folder = parse_folder("Ops/Deploy").expect("a usable folder");
        let id = library
            .create_labelled(
                "deploy",
                "ssh {{user:root}}@{{host}}",
                &parse_tags("web, prod， web"),
                folder.clone(),
            )
            .expect("saved");
        let restarted = SnippetLibrary::load(SnippetStore::at(&dir));
        let snippet = restarted.get(id).expect("read back");
        assert_eq!(snippet.tags(), ["web".to_owned(), "prod".to_owned()]);
        assert_eq!(snippet.folder(), folder.as_ref());
        assert_eq!(restarted.book().effective_version(), 2);

        // Clearing both labels writes the older format again.
        let mut library = restarted;
        library
            .replace_labelled(id, "deploy", "make deploy", &[], None)
            .expect("saved");
        let text = std::fs::read_to_string(SnippetStore::at(&dir).path()).expect("file");
        assert!(text.contains("\"version\": 1"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bad_tag_changes_neither_the_list_nor_the_file() {
        let dir = scratch("bad-tag");
        let mut library = SnippetLibrary::load(SnippetStore::at(&dir));
        let long = "t".repeat(shellune_core::MAX_SNIPPET_TAG_CHARS + 1);
        let error = library
            .create_labelled("deploy", "make deploy", &[long], None)
            .expect_err("a long tag is refused");
        assert!(matches!(
            error,
            SnippetSaveError::Problem(SnippetProblem::TagTooLong { .. })
        ));
        assert!(library.snippets().is_empty());
        assert!(!SnippetStore::at(&dir).path().exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tags_and_folders_are_read_from_what_the_editor_holds() {
        assert_eq!(parse_tags(" a ,, b，c "), ["a", "b", "c"]);
        assert!(parse_tags("  ").is_empty());
        assert_eq!(parse_folder("  "), Ok(None));
        let folder = parse_folder("Ops / Deploy").expect("usable").expect("some");
        assert_eq!(folder.segments(), ["Ops".to_owned(), "Deploy".to_owned()]);
        assert!(parse_folder("Ops//Deploy").is_err());
    }

    #[test]
    fn the_list_filters_by_tag_and_browses_a_folder_with_its_sub_folders() {
        let mut book = SnippetBook::new();
        let a = book
            .create("restart web", "systemctl restart web")
            .expect("a");
        let b = book.create("tail logs", "journalctl -f").expect("b");
        let c = book.create("plain", "ls").expect("c");
        book.set_labels(a, ["Web"], parse_folder("Ops/Web").expect("folder"))
            .expect("labels");
        book.set_labels(b, ["logs"], parse_folder("Ops").expect("folder"))
            .expect("labels");
        let _ = c;
        let snippets = book.snippets();
        let mut panel = SnippetsPanel::new();
        assert_eq!(panel.filtered_indices(snippets), [0, 1, 2]);
        panel.set_tag_filter(Some("web".to_owned()));
        assert_eq!(
            panel.filtered_indices(snippets),
            [0],
            "tags match without case"
        );
        panel.set_tag_filter(None);
        panel.set_folder_filter(parse_folder("Ops").expect("folder"));
        assert_eq!(
            panel.filtered_indices(snippets),
            [0, 1],
            "a folder shows what is under it too"
        );
        panel.set_folder_filter(parse_folder("Ops/Web").expect("folder"));
        assert_eq!(panel.filtered_indices(snippets), [0]);
        panel.set_folder_filter(None);
        panel.set_query("logs");
        assert_eq!(panel.filtered_indices(snippets), [1], "search reads tags");
        panel.set_query("ops web");
        assert_eq!(
            panel.filtered_indices(snippets),
            [0],
            "search reads folders, every word"
        );
        let folders: Vec<String> = browsable_folders(&book)
            .iter()
            .map(GroupPath::to_canonical)
            .collect();
        assert_eq!(folders, ["Ops", "Ops/Web"]);
    }

    #[test]
    fn a_body_is_filled_in_with_its_values_and_only_an_empty_value_without_a_default_is_missing() {
        let body = "ssh {{user:root}}@{{host}} && echo {{host}}";
        let variables = template_variables(body);
        assert_eq!(
            variables
                .iter()
                .map(|variable| (variable.name.as_str(), variable.default.as_deref()))
                .collect::<Vec<_>>(),
            [("user", Some("root")), ("host", None)],
            "a name used twice is asked for once"
        );
        assert_eq!(
            render_template(body, &values(&[("user", "root"), ("host", "web1")])),
            Ok("ssh root@web1 && echo web1".to_owned())
        );
        let missing = render_template(body, &values(&[("user", "root"), ("host", "")]))
            .expect_err("an empty host is missing");
        assert_eq!(
            missing.kind,
            shellune_core::TemplateErrorKind::MissingValue {
                name: "host".to_owned()
            }
        );
        assert_eq!(
            render_template(body, &values(&[("user", ""), ("host", "web1")])),
            Ok("ssh root@web1 && echo web1".to_owned()),
            "an emptied field falls back to the variable's default"
        );
        assert_eq!(
            render_template("ls {{flags:}} /srv", &values(&[("flags", "")])),
            Ok("ls  /srv".to_owned()),
            "an empty default is a value"
        );
        assert_eq!(
            render_template("ls {{flags:}} /srv", &values(&[("flags", "-la")])),
            Ok("ls -la /srv".to_owned())
        );
        let [user, host] = variables.as_slice() else {
            panic!("two variables");
        };
        assert!(!value_missing(user, ""), "a default answers an empty field");
        assert!(value_missing(host, ""));
        assert!(!value_missing(host, "web1"));
        let flags = &template_variables("ls {{flags:}}")[0];
        assert!(!value_missing(flags, ""), "so does an empty default");
        assert_eq!(
            filled_values(&variables, &values(&[("user", ""), ("host", "")])),
            values(&[("user", "root")]),
            "the default stands in for the user and the host stays missing"
        );
        assert_eq!(
            template_preview(body, &values(&[("user", "admin")])),
            "ssh admin@{{host}} && echo {{host}}"
        );
        assert_eq!(
            render_template("echo \\{{x}} {{x}}", &values(&[("x", "{{y}}")])),
            Ok("echo {{x}} {{y}}".to_owned()),
            "an escape is literal and a value is not read again"
        );
    }

    #[test]
    fn preview_offsets_follow_unicode_values_without_expanding_their_contents() {
        let mut positions = vec![];
        let preview = preview_values(
            "λ {{env}}<{{tag}}>{{env}}",
            &values(&[("env", "中国{{tag}}")]),
            |_, span| positions.push(span),
        );
        assert_eq!(
            positions
                .into_iter()
                .map(|r| &preview[r])
                .collect::<Vec<_>>(),
            ["中国{{tag}}", "{{tag}}", "中国{{tag}}"]
        );
        assert_eq!(static_command("echo \\{{text}}"), "echo {{text}}");
        assert_eq!(static_command("echo {{.Name}}"), "echo {{.Name}}");
    }

    #[test]
    fn a_broken_variable_is_reported_where_it_is() {
        let body = "echo ok\necho {{host";
        let problem = template_problem(body).expect("an unclosed variable");
        assert_eq!(problem.line_column(body), (2, 6));
        assert_eq!(template_problem("echo {{ok}}"), None);
        assert_eq!(
            render_template("echo {{9x}} {{a}}", &values(&[("a", "1")])),
            Ok("echo {{9x}} 1".to_owned()),
            "a broken variable is sent as typed"
        );
    }
}
