//! Runbook notes in the window: library persistence, search/scope filtering,
//! editor drafts, and dangling-scope rebinding (R2, R3, R4).
//!
//! Like [`crate::app::snippets`], this module owns state and persistence rules
//! without drawing GPUI views:
//!
//! * writes reach `notes.json` atomically before in-memory state updates;
//! * a corrupt, secret-bearing, or unsupported-version file on disk is reported
//!   and never overwritten while `read_problem` is set;
//! * writes can be held during backup import / WebDAV sync and rebased cleanly.

use gpui::{App, Entity, FocusHandle, ScrollHandle};

use shellune_core::{GroupPath, HostId, Note, NoteBook, NoteId, NoteProblem, NoteScope, SessionId};
use shellune_storage::NoteStore;

use crate::app::copy::{self, Locale};
use crate::app::nav::Destination;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;

/// Why a change to the Runbook notes library was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteSaveError {
    /// Validation failed on title, tags, body, or unknown note id.
    Problem(NoteProblem),
    /// Atomic persistence failed or an unreadable file was protected from overwrite.
    Write(String),
}

impl NoteSaveError {
    /// Localized explanation suitable for inline banners and toasts.
    #[must_use]
    pub fn text(&self, locale: Locale) -> String {
        match self {
            Self::Problem(problem) => copy::note_problem_text(problem, locale),
            Self::Write(reason) => {
                let strings = copy::notes_for(locale);
                copy::fill(strings.save_failed, &[("reason", reason)])
            }
        }
    }
}

/// Parses a comma-separated tag string entered by the user.
#[must_use]
pub fn parse_tags_input(raw: &str) -> Vec<String> {
    raw.split([',', '，'])
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Formats a note's tags for editing in a single-line text field.
#[must_use]
pub fn format_tags_input(tags: &[String]) -> String {
    tags.join(", ")
}

/// Current Unix timestamp in seconds.
#[must_use]
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// The saved Runbook notes as the window holds them.
#[derive(Clone, Debug)]
pub struct NoteLibrary {
    store: NoteStore,
    book: NoteBook,
    /// Why `notes.json` could not be read. While set, every save is refused so
    /// the original file on disk is never overwritten (R4).
    read_problem: Option<String>,
    /// Why the most recent save failed.
    write_problem: Option<String>,
    /// Writes are held while backup import / WebDAV sync owns the data files.
    hold: bool,
    /// Whether the library mutated while writes were held.
    held: bool,
}

impl NoteLibrary {
    /// Reads `notes.json` strictly from `store`.
    #[must_use]
    pub fn load(store: NoteStore) -> Self {
        match store.load() {
            Ok(book) => Self {
                store,
                book,
                read_problem: None,
                write_problem: None,
                hold: false,
                held: false,
            },
            Err(error) => Self {
                read_problem: Some(error.to_string()),
                store,
                book: NoteBook::new(),
                write_problem: None,
                hold: false,
                held: false,
            },
        }
    }

    /// Current in-memory note book.
    #[must_use]
    pub fn book(&self) -> &NoteBook {
        &self.book
    }

    /// Holds disk writes until [`Self::release_writes`].
    pub fn hold_writes(&mut self) {
        self.hold = true;
    }

    /// Whether a change is being held back and is not on disk yet.
    #[must_use]
    pub fn has_held_writes(&self) -> bool {
        self.hold && self.held
    }

    /// Releases held writes and reports whether notes changed meanwhile.
    pub fn release_writes(&mut self) -> bool {
        self.hold = false;
        std::mem::take(&mut self.held)
    }

    /// Every saved note.
    #[must_use]
    pub fn notes(&self) -> &[Note] {
        self.book.notes()
    }

    /// Looks up one note by id.
    #[must_use]
    pub fn get(&self, id: NoteId) -> Option<&Note> {
        self.book.get(id)
    }

    /// Whether writes are allowed (false when the on-disk file could not be read).
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.read_problem.is_none()
    }

    /// Load error message, if `notes.json` was corrupt or newer.
    #[must_use]
    pub fn read_problem(&self) -> Option<&str> {
        self.read_problem.as_deref()
    }

    /// Most recent save error, if any.
    #[must_use]
    pub fn write_problem(&self) -> Option<&str> {
        self.write_problem.as_deref()
    }

    /// Creates a new note and commits it atomically.
    pub fn create(
        &mut self,
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
    ) -> Result<NoteId, NoteSaveError> {
        let mut next = self.book.clone();
        let id = next
            .create(title, tags, scope, body, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)?;
        Ok(id)
    }

    /// Updates an existing note in place and commits it atomically.
    pub fn update(
        &mut self,
        id: NoteId,
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
    ) -> Result<(), NoteSaveError> {
        let mut next = self.book.clone();
        next.update(id, title, tags, scope, body, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)
    }

    /// Appends Markdown text to an existing note (R3).
    pub fn append_body(&mut self, id: NoteId, addition: &str) -> Result<(), NoteSaveError> {
        let mut next = self.book.clone();
        next.append_body(id, addition, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)
    }

    /// Rebinds a note's scope without modifying its title, tags, or body (R2).
    pub fn rebind_scope(&mut self, id: NoteId, scope: NoteScope) -> Result<(), NoteSaveError> {
        let mut next = self.book.clone();
        next.rebind_scope(id, scope, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)
    }

    /// Updates group-scoped notes when a group is renamed or moved (R2).
    pub fn rename_group(
        &mut self,
        from: &GroupPath,
        to: &GroupPath,
    ) -> Result<usize, NoteSaveError> {
        let mut next = self.book.clone();
        let updated = next.rename_group(from, to, now_unix());
        if updated > 0 {
            self.commit(next)?;
        }
        Ok(updated)
    }

    /// Removes one note by id.
    pub fn remove(&mut self, id: NoteId) -> Result<bool, NoteSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove(id).is_some();
        if removed {
            self.commit(next)?;
        }
        Ok(removed)
    }

    fn commit(&mut self, next: NoteBook) -> Result<(), NoteSaveError> {
        if let Some(problem) = self.read_problem.clone() {
            let reason = format!("{} · {}", self.store.path().display(), problem.trim());
            self.write_problem = Some(reason.clone());
            return Err(NoteSaveError::Write(reason));
        }
        if self.hold {
            self.book = next;
            self.held = true;
            self.write_problem = None;
            return Ok(());
        }
        match self.store.save(&next) {
            Ok(()) => {
                self.book = next;
                self.write_problem = None;
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                self.write_problem = Some(reason.clone());
                Err(NoteSaveError::Write(reason))
            }
        }
    }
}

/// Active scope filter in the Runbook notes view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NotesFilter {
    /// Show all notes.
    #[default]
    All,
    /// Show notes relevant to the active session (host, group, global) in priority order.
    Session,
    /// Show only global notes.
    Global,
    /// Show notes bound to one specific host.
    Host(HostId),
    /// Show notes bound to one specific group.
    Group(GroupPath),
    /// Show notes whose bound host or group no longer exists.
    Dangling,
}

/// What an editor held when it opened: a draft that still matches it has nothing to
/// lose (ADR-5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorSnapshot {
    /// The title.
    pub title: String,
    /// The tags, as they would be saved.
    pub tags: Vec<String>,
    /// The scope.
    pub scope: NoteScope,
    /// The Markdown body.
    pub body: String,
}

/// Where the note editor is being left for. While its draft holds unsaved changes the
/// way out waits behind an inline question; only the first way out asked for waits,
/// so a second click never replaces what "Discard" would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaveEditor {
    /// Back to the notes list and the note's detail.
    ToList,
    /// Close the notes dialog.
    CloseTool,
    /// Close the session's notes side panel.
    CloseSidePanel,
    /// Show another note, as a toast's "Open note" asks.
    RevealNote(NoteId),
    /// Open the notes list fresh: the dialog (narrowed to a host when one is given)
    /// or, from the AI panel, the session's notes side panel.
    OpenList(NotesEntry),
    /// Start a blank note in the notes dialog.
    NewNote,
    /// Swap the notes for the AI assistant.
    OpenAi,
    /// Show another session's terminal.
    ActivateSession(SessionId),
    /// Go to another page or tool of the main navigation, which would hide the
    /// editor.
    Destination(Destination),
    /// Pre-fill the Note Editor with an AI reply for review before saving (R5).
    PrefillAiNote {
        title: String,
        body: String,
        in_side_panel: bool,
    },
}

/// Which notes list an entry point opens once an edited draft is out of the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesEntry {
    /// The notes dialog with every note.
    Tool,
    /// The notes dialog narrowed to one saved host.
    Host(HostId),
    /// The session's notes side panel, narrowed to the session.
    SidePanel,
}

/// Draft editor state for creating or editing a Runbook note.
pub struct NoteEditor {
    /// Note being edited, or `None` when creating a new note.
    pub id: Option<NoteId>,
    /// Title field.
    pub title: Entity<TextField>,
    /// Comma-separated tags field.
    pub tags: Entity<TextField>,
    /// Selected scope (Global, Host, or Group).
    pub scope: NoteScope,
    /// Multi-line Markdown body editor.
    pub body: Entity<TextArea>,
    /// Inline validation or write error.
    pub problem: Option<String>,
    /// What the draft held when the editor opened.
    pub original: EditorSnapshot,
    /// A save was refused because the title is blank; the title field says so.
    pub title_missing: bool,
    /// The way out that waits for "Discard" while the draft has unsaved changes.
    pub confirm_leave: Option<LeaveEditor>,
    /// Scroll of the title, tags and scope rows when the editor is too short for them.
    pub fields_scroll: ScrollHandle,
    /// The field row last brought into view for the keyboard focus or an open scope
    /// picker, so the reveal happens once per change.
    pub fields_revealed: std::rc::Rc<std::cell::Cell<Option<usize>>>,
}

impl NoteEditor {
    /// What the draft holds now.
    #[must_use]
    pub fn snapshot(&self, cx: &App) -> EditorSnapshot {
        EditorSnapshot {
            title: self.title.read(cx).text().to_owned(),
            tags: parse_tags_input(self.tags.read(cx).text()),
            scope: self.scope.clone(),
            body: self.body.read(cx).text().to_owned(),
        }
    }

    /// Whether the draft differs from what the editor opened with.
    #[must_use]
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.snapshot(cx) != self.original
    }
}

/// Static Runbook surfaces available to the hidden-window capture tool.
#[cfg(feature = "ui-capture")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesCaptureState {
    Empty,
    Browse,
    Edit,
    Dirty,
    Dangling,
    /// The longest note open unchanged in the dialog's editor.
    LongEdit,
    /// The longest note open unchanged in the session's side panel.
    SideLongEdit,
}

/// Interactive UI state for both the Runbook notes modal tool and session side panel.
#[derive(Default)]
pub struct NotesPanelState {
    /// Search input field (lazily created with GPUI context).
    pub search: Option<Entity<TextField>>,
    /// Current search query mirror.
    pub query: String,
    /// Active tag filter, if any.
    pub tag_filter: Option<String>,
    /// Active scope filter.
    pub scope_filter: NotesFilter,
    /// Currently selected note for reading.
    pub selected: Option<NoteId>,
    /// Open note editor, if creating or editing.
    pub editor: Option<NoteEditor>,
    /// Note awaiting delete confirmation.
    pub pending_delete: Option<NoteId>,
    /// Holds the keyboard for the list's Up and Down when no field inside has it.
    pub focus: Option<FocusHandle>,
    /// List scroll handle.
    pub list_scroll: ScrollHandle,
    /// Reader scroll handle.
    pub detail_scroll: ScrollHandle,
    /// The reader title's text as last drawn, for a test to read its wrapped lines.
    #[cfg(test)]
    pub detail_title_layout: std::cell::RefCell<Option<gpui::TextLayout>>,
}

impl NotesPanelState {
    /// Creates an empty panel state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels any in-progress edit or delete confirmation.
    pub fn reset_transient(&mut self) {
        self.editor = None;
        self.pending_delete = None;
    }
}
