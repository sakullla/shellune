//! Runbook notes in the window: library persistence, search/scope/multi-tag
//! filtering, editor drafts, custom templates, multi-step Runbook run tracking,
//! per-session variable isolation, and dangling-scope rebinding (R1, R5, R6).
//!
//! Like [`crate::app::snippets`], this module owns state and persistence rules
//! without drawing GPUI views:
//!
//! * writes reach `notes.json` atomically before in-memory state updates;
//! * a corrupt, secret-bearing, or unsupported-version file on disk is reported
//!   and never overwritten while `read_problem` is set;
//! * writes can be held during backup import / WebDAV sync and rebased cleanly.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, Entity, FocusHandle, ScrollHandle};

use shellune_core::{
    GroupPath, HostId, Note, NoteBook, NoteId, NoteProblem, NoteScope, NoteTemplate,
    NoteTemplateProblem, SessionId, TemplateVarSpec,
};
use shellune_storage::NoteStore;

use crate::app::copy::{self, Locale};
use crate::app::markdown::MarkdownHeadingAnchors;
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

/// Why a change to the custom note templates inside `notes.json` was refused (R5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteTemplateSaveError {
    /// Validation failed on template name, title skeleton, tags, body, count, or id.
    Problem(NoteTemplateProblem),
    /// Atomic persistence failed or an unreadable file was protected from overwrite.
    Write(String),
}

impl NoteTemplateSaveError {
    /// Localized explanation suitable for inline banners and toasts.
    #[must_use]
    pub fn text(&self, locale: Locale) -> String {
        match self {
            Self::Problem(problem) => copy::note_template_problem_text(problem, locale),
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

/// Whether `name` is a live built-in session/host variable (`{{host}}`, `{{address}}`,
/// `{{port}}`, `{{cwd}}`, `{{user}}`, etc.) that must always be resolved live from the
/// active session and never cached across sessions or hosts (R6).
#[must_use]
pub fn is_builtin_template_var(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "host_name"
            | "address"
            | "host_address"
            | "port"
            | "host_port"
            | "cwd"
            | "session_cwd"
            | "user"
            | "username"
            | "host_user"
    )
}

/// Formats captured terminal selection text into a fenced Markdown code block safely
/// clamped to `max_chars`, returning `(markdown_body, was_truncated)` (R5).
#[must_use]
pub fn clamp_captured_terminal_selection(text: &str, max_chars: usize) -> (String, bool) {
    const PREFIX: &str = "```text\n";
    const SUFFIX: &str = "\n```";
    const TRUNCATED_SUFFIX: &str = "\n…[truncated]\n```";
    let trimmed = text.trim_end();
    let full = format!("{PREFIX}{trimmed}{SUFFIX}");
    if full.chars().count() <= max_chars {
        return (full, false);
    }
    let overhead = PREFIX.chars().count() + TRUNCATED_SUFFIX.chars().count();
    let budget = max_chars.saturating_sub(overhead);
    let kept: String = trimmed.chars().take(budget).collect();
    let mut out = format!("{PREFIX}{kept}{TRUNCATED_SUFFIX}");
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect();
    }
    (out, true)
}

/// Formats a captured OSC 133/633 command block into Markdown safely clamped to
/// `max_chars` (truncating output first, then command if needed while preserving
/// fenced code block structure), returning `(markdown_body, was_truncated)` (R5).
#[must_use]
pub fn clamp_captured_command_block(
    command: &str,
    output: &str,
    exit_code: Option<i32>,
    cwd: Option<&str>,
    max_chars: usize,
) -> (String, bool) {
    let mut header = String::new();
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        header.push_str(&format!("- Working directory: `{dir}`\n"));
    }
    if let Some(code) = exit_code {
        header.push_str(&format!("- Exit code: `{code}`\n"));
    }
    if !header.is_empty() {
        header.push('\n');
    }

    let cmd_trimmed = command.trim_end();
    let out_trimmed = output.trim_end();

    let build = |cmd: &str, out: &str, out_trunc: bool, cmd_trunc: bool| -> String {
        let mut body = header.clone();
        if !cmd.trim().is_empty() {
            body.push_str("```sh\n");
            body.push_str(cmd);
            if cmd_trunc {
                body.push_str("\n…[truncated]");
            }
            body.push_str("\n```\n");
        }
        if !out.trim().is_empty() {
            body.push_str("\n### Output\n\n```text\n");
            body.push_str(out);
            if out_trunc {
                body.push_str("\n…[truncated]");
            }
            body.push_str("\n```\n");
        }
        body.trim_end().to_owned()
    };

    let full = build(cmd_trimmed, out_trimmed, false, false);
    if full.chars().count() <= max_chars {
        return (full, false);
    }

    // First try clamping only the output while keeping the full command intact.
    if !out_trimmed.trim().is_empty() {
        let without_output = build(cmd_trimmed, "", false, false);
        let output_wrapper_chars = "\n\n### Output\n\n```text\n\n…[truncated]\n```"
            .chars()
            .count();
        let used = without_output.chars().count() + output_wrapper_chars;
        if used < max_chars {
            let budget = max_chars - used;
            let kept_out: String = out_trimmed.chars().take(budget).collect();
            let candidate = build(cmd_trimmed, kept_out.trim_end(), true, false);
            if candidate.chars().count() <= max_chars {
                return (candidate, true);
            }
        }
    }

    // If even the command + header exceeds max_chars, clamp command and drop output.
    let cmd_overhead = header.chars().count() + "```sh\n\n…[truncated]\n```".chars().count();
    if cmd_overhead < max_chars && !cmd_trimmed.trim().is_empty() {
        let budget = max_chars - cmd_overhead;
        let kept_cmd: String = cmd_trimmed.chars().take(budget).collect();
        let candidate = build(kept_cmd.trim_end(), "", false, true);
        if candidate.chars().count() <= max_chars {
            return (candidate, true);
        }
    }

    (full.chars().take(max_chars).collect(), true)
}

/// Safely clamps arbitrary Markdown text to `max_chars`, returning `(text, was_truncated)`.
#[must_use]
pub fn clamp_note_body(body: &str, max_chars: usize) -> (String, bool) {
    if body.chars().count() <= max_chars {
        return (body.to_owned(), false);
    }
    const MARKER: &str = "\n\n…[truncated]";
    let budget = max_chars.saturating_sub(MARKER.chars().count());
    let mut kept: String = body.chars().take(budget).collect();
    if budget > 0 {
        kept.push_str(MARKER);
    }
    if kept.chars().count() > max_chars {
        kept = kept.chars().take(max_chars).collect();
    }
    (kept, true)
}

/// Builds a filesystem-safe `.md` default filename from a note title.
#[must_use]
pub fn default_note_export_name(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            prev_dash = false;
        } else if (ch.is_whitespace() || matches!(ch, '/' | '\\' | ':' | '.')) && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "runbook-note.md".to_owned()
    } else {
        let bounded: String = trimmed.chars().take(64).collect();
        format!("{bounded}.md")
    }
}

/// Produces a collision-free `.md` filename within a bulk export directory, tracking
/// case-insensitively used names so Windows/macOS filesystems never overwrite siblings.
#[must_use]
pub fn unique_export_filename(title: &str, used_lower: &mut HashSet<String>) -> String {
    let base = default_note_export_name(title);
    let stem = base.strip_suffix(".md").unwrap_or(&base);
    if used_lower.insert(base.to_ascii_lowercase()) {
        return base;
    }
    for n in 2usize.. {
        let candidate = format!("{stem}-{n}.md");
        if used_lower.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!("unbounded suffix sequence always finds a free filename")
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

    /// Reads `notes.json` again after it could not be read, in place: writes a sync or an
    /// import holds back stay held. Every save was refused meanwhile, so the empty book
    /// kept in its place holds nothing to lose. Returns whether the file is readable now.
    pub fn reload_after_read_problem(&mut self) -> bool {
        if self.read_problem.is_none() {
            return true;
        }
        match self.store.load() {
            Ok(book) => {
                self.book = book;
                self.read_problem = None;
                self.write_problem = None;
                true
            }
            Err(error) => {
                self.read_problem = Some(error.to_string());
                false
            }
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

    /// Every saved custom note template (R5).
    #[must_use]
    pub fn templates(&self) -> &[NoteTemplate] {
        self.book.templates()
    }

    /// Looks up one custom note template by id (R5).
    #[must_use]
    pub fn get_template(&self, id: &str) -> Option<&NoteTemplate> {
        self.book.get_template(id)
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

    /// Creates a new note with an explicit initial pinned flag and commits it atomically.
    pub fn create_with_pinned(
        &mut self,
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
        pinned: bool,
    ) -> Result<NoteId, NoteSaveError> {
        let mut next = self.book.clone();
        let now = now_unix();
        let id = next
            .create(title, tags, scope, body, now)
            .map_err(NoteSaveError::Problem)?;
        if pinned {
            next.set_pinned(id, true, now)
                .map_err(NoteSaveError::Problem)?;
        }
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

    /// Sets whether a note is pinned to the top of lists (R6).
    #[allow(dead_code)]
    pub fn set_pinned(&mut self, id: NoteId, pinned: bool) -> Result<(), NoteSaveError> {
        let mut next = self.book.clone();
        next.set_pinned(id, pinned, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)
    }

    /// Flips a note's pinned state atomically, returning the new pinned value (R6).
    pub fn toggle_pinned(&mut self, id: NoteId) -> Result<bool, NoteSaveError> {
        let mut next = self.book.clone();
        let pinned = next
            .toggle_pinned(id, now_unix())
            .map_err(NoteSaveError::Problem)?;
        self.commit(next)?;
        Ok(pinned)
    }

    /// Atomically flips a Markdown task checkbox on 0-based `line_index` (R6).
    ///
    /// On persistence failure, in-memory state stays unchanged (rolled back).
    pub fn toggle_task_line(
        &mut self,
        id: NoteId,
        line_index: usize,
    ) -> Result<bool, NoteSaveError> {
        let mut next = self.book.clone();
        let changed = next
            .toggle_task_line(id, line_index, now_unix())
            .map_err(NoteSaveError::Problem)?;
        if changed {
            self.commit(next)?;
        }
        Ok(changed)
    }

    /// Resets every checked GFM task checkbox inside note `id` back to unchecked.
    pub fn reset_tasks(&mut self, id: NoteId) -> Result<bool, NoteSaveError> {
        let mut next = self.book.clone();
        let changed = next
            .reset_tasks(id, now_unix())
            .map_err(NoteSaveError::Problem)?;
        if changed {
            self.commit(next)?;
        }
        Ok(changed)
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

    /// Creates a new custom note template and commits `notes.json` atomically (R5).
    pub fn create_template(
        &mut self,
        name: impl Into<String>,
        title_template: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        body: impl Into<String>,
    ) -> Result<String, NoteTemplateSaveError> {
        let mut next = self.book.clone();
        let id = next
            .create_template(name, title_template, tags, body)
            .map_err(NoteTemplateSaveError::Problem)?;
        self.commit(next).map_err(|err| match err {
            NoteSaveError::Write(reason) => NoteTemplateSaveError::Write(reason),
            NoteSaveError::Problem(problem) => {
                NoteTemplateSaveError::Problem(NoteTemplateProblem::InvalidContent(problem))
            }
        })?;
        Ok(id)
    }

    /// Updates an existing custom note template and commits `notes.json` atomically (R5).
    pub fn update_template(
        &mut self,
        id: &str,
        name: impl Into<String>,
        title_template: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        body: impl Into<String>,
    ) -> Result<(), NoteTemplateSaveError> {
        let mut next = self.book.clone();
        next.update_template(id, name, title_template, tags, body)
            .map_err(NoteTemplateSaveError::Problem)?;
        self.commit(next).map_err(|err| match err {
            NoteSaveError::Write(reason) => NoteTemplateSaveError::Write(reason),
            NoteSaveError::Problem(problem) => {
                NoteTemplateSaveError::Problem(NoteTemplateProblem::InvalidContent(problem))
            }
        })
    }

    /// Removes a custom note template by id and commits `notes.json` atomically (R5).
    pub fn remove_template(&mut self, id: &str) -> Result<bool, NoteTemplateSaveError> {
        let mut next = self.book.clone();
        let removed = next.remove_template(id).is_some();
        if removed {
            self.commit(next).map_err(|err| match err {
                NoteSaveError::Write(reason) => NoteTemplateSaveError::Write(reason),
                NoteSaveError::Problem(problem) => {
                    NoteTemplateSaveError::Problem(NoteTemplateProblem::InvalidContent(problem))
                }
            })?;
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

/// Device-local sort order for the Runbook notes list (R6).
///
/// Pinned notes always precede unpinned notes regardless of the chosen sort order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotesSort {
    /// Most recently updated first (default).
    #[default]
    Updated,
    /// Alphabetical by title (case-insensitive).
    Title,
}

impl NotesSort {
    /// Stable preference token saved in device-local `Preferences::notes_sort`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Title => "title",
        }
    }

    /// Parses a persisted preference token, falling back to [`Self::Updated`].
    #[must_use]
    pub fn from_pref(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "title" => Self::Title,
            _ => Self::Updated,
        }
    }
}

/// Active view mode of the Runbook note editor (R6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoteEditorMode {
    /// Raw Markdown editor only.
    #[default]
    Edit,
    /// Rendered Markdown preview only.
    Preview,
    /// Side-by-side editor and live Markdown preview (wide workspace/modal).
    Split,
}

/// Execution status of one step in a multi-step Runbook run (R6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunbookStepStatus {
    /// Not run yet in this runbook pass.
    #[default]
    Pending,
    /// Submitted to the active terminal (awaiting completion or confirmation).
    Submitted,
    /// Finished with exit code 0 or explicitly marked done.
    Succeeded,
    /// Finished with a non-zero exit code or explicitly marked failed.
    Failed,
}

/// Tracked result of one Runbook code block execution (R6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunbookStepRecord {
    /// Step execution status.
    pub status: RunbookStepStatus,
    /// Reported exit code when OSC 133/633 shell integration observed completion.
    pub exit_code: Option<i32>,
    /// Bounded, redacted output snippet captured from the completed command block.
    pub output_excerpt: Option<String>,
}

/// Per-(note, session) in-memory execution tracking for multi-step Runbooks (R6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunbookRunState {
    /// Recorded status/output by 0-based code block index.
    pub steps: HashMap<usize, RunbookStepRecord>,
    /// Most recently started/active step index.
    pub active_step: Option<usize>,
    /// Monotonic generation incremented on reset so stale async block watchers ignore late updates.
    pub generation: u64,
}

impl RunbookRunState {
    /// Status of `step_index`, defaulting to [`RunbookStepStatus::Pending`].
    #[must_use]
    pub fn status(&self, step_index: usize) -> RunbookStepStatus {
        self.steps
            .get(&step_index)
            .map_or(RunbookStepStatus::Pending, |rec| rec.status)
    }

    /// Number of steps currently marked [`RunbookStepStatus::Succeeded`].
    #[must_use]
    pub fn succeeded_count(&self, total_steps: usize) -> usize {
        (0..total_steps)
            .filter(|idx| self.status(*idx) == RunbookStepStatus::Succeeded)
            .count()
    }

    /// First step index in `0..total_steps` that is `Pending` or `Failed`.
    #[must_use]
    pub fn next_pending_step(&self, total_steps: usize) -> Option<usize> {
        (0..total_steps).find(|idx| {
            matches!(
                self.status(*idx),
                RunbookStepStatus::Pending | RunbookStepStatus::Failed
            )
        })
    }

    /// Resets all step statuses and advances `generation`.
    pub fn reset(&mut self) {
        self.steps.clear();
        self.active_step = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Runbook step awaiting `PendingPaste` terminal confirmation before being marked
/// [`RunbookStepStatus::Submitted`] and watched for completion (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRunbookStep {
    /// Note whose step is awaiting confirmation.
    pub note_id: NoteId,
    /// Zero-based code block index inside the note.
    pub step_index: usize,
    /// Runbook run generation at the time the step was staged (prevents stale updates after reset).
    pub generation: u64,
}

/// Command staged from a host/group-bound note while the active terminal belongs to
/// a different host or group, waiting for explicit confirmation or host switch (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingMismatchRun {
    /// Note whose code block was triggered.
    pub note_id: NoteId,
    /// Optional 0-based code block index for Runbook step tracking.
    pub step_index: Option<usize>,
    /// Raw command template (still unescaped/parameterized if applicable).
    pub code: String,
    /// Whether the user asked to run (`true`) or insert (`false`).
    pub execute: bool,
    /// Whether terminal confirmation must always be shown.
    pub always_confirm: bool,
    /// Display name of the note's bound host or group.
    pub expected_label: String,
    /// Display name of the active terminal's host (or local shell).
    pub actual_label: String,
}

/// Interactive parameter-fill dialog for Runbook or AI command blocks containing `{{var}}` or `{{var:default}}` (R6).
pub struct NoteTemplateFill {
    /// Source note id when launched from a Runbook note (for step status tracking).
    pub note_id: Option<NoteId>,
    /// Optional 0-based code block index when launched from a Runbook note.
    pub step_index: Option<usize>,
    /// Original code block template before literal substitution.
    pub template: String,
    /// Unique variable names extracted in first-appearance order.
    pub vars: Vec<String>,
    /// Full variable specs including optional `:default` values.
    pub specs: Vec<TemplateVarSpec>,
    /// Whether each variable was pre-filled from live built-in active-session metadata.
    pub prefilled_from_builtin: Vec<bool>,
    /// Whether each variable was pre-filled from this session's remembered custom values.
    pub prefilled_from_session: Vec<bool>,
    /// One input field per variable (same order as `vars`).
    pub fields: Vec<Entity<TextField>>,
    /// Whether confirming stages execution (`Run…`) or input insertion (`Insert`).
    pub execute: bool,
    /// Whether confirming must pass through terminal confirmation (`always_confirm`).
    pub always_confirm: bool,
    /// Optional host/group scope mismatch notice shown inside the fill dialog.
    pub host_mismatch_notice: Option<String>,
    /// Set when the user tries to confirm while one or more parameters are empty.
    pub missing_values: bool,
    /// Focuses the first variable field on the next frame after opening.
    pub focus_pending: bool,
}

/// Interactive custom note template manager modal state (R5).
pub struct NoteTemplateManagerState {
    /// Template id being edited, or `None` when creating a new custom template.
    pub editing_id: Option<String>,
    /// Template display name field.
    pub name: Entity<TextField>,
    /// Optional default title skeleton field.
    pub title_template: Entity<TextField>,
    /// Comma-separated default tags field.
    pub tags: Entity<TextField>,
    /// Template Markdown body editor.
    pub body: Entity<TextArea>,
    /// Inline validation or persistence error.
    pub problem: Option<String>,
    /// Focuses the template name field on the next frame after opening.
    pub focus_pending: bool,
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

/// Filters workspace host groups for the Runbook notes navigation rail (R5).
///
/// Suppresses 0-count empty host groups by default while retaining every group that has
/// at least one note plus the currently active group filter (so an active filter remains
/// visible and clearable).
#[must_use]
pub fn visible_nav_groups(
    all_groups: Vec<GroupPath>,
    group_counts: &HashMap<GroupPath, usize>,
    active_filter: &NotesFilter,
) -> Vec<(GroupPath, usize)> {
    let active_group = match active_filter {
        NotesFilter::Group(path) => Some(path),
        _ => None,
    };
    all_groups
        .into_iter()
        .filter_map(|path| {
            let count = group_counts.get(&path).copied().unwrap_or(0);
            (count > 0 || active_group.is_some_and(|active| active == &path))
                .then_some((path, count))
        })
        .collect()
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

impl EditorSnapshot {
    fn normalized_body(note: &Note) -> Cow<'_, str> {
        let body = note.body();
        if body.contains('\r') {
            Cow::Owned(body.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(body)
        }
    }

    /// Check for an external change without copying a whole note on each frame.
    #[must_use]
    pub fn matches_note(&self, note: &Note) -> bool {
        self.title == note.title()
            && self.tags == note.tags()
            && &self.scope == note.scope()
            && self.body == Self::normalized_body(note)
    }

    /// What the library holds of `note`, with every line break written as the editor
    /// writes it.
    #[must_use]
    pub fn of_note(note: &Note) -> Self {
        Self {
            title: note.title().to_owned(),
            tags: note.tags().to_vec(),
            scope: note.scope().clone(),
            body: Self::normalized_body(note).into_owned(),
        }
    }
}

/// Where the editor goes after Save or Discard. The first request wins until
/// the user answers the question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaveEditor {
    /// Back to the notes list and the note's detail.
    ToList,
    /// Back to the terminal, as Escape on the full-screen notes asks.
    ToTerminal,
    /// Close the notes dialog.
    CloseTool,
    /// Show another note, from the list or a toast.
    RevealNote(NoteId),
    /// Open the notes list fresh: the dialog (narrowed to a host when one is given)
    /// or, from the AI panel, the session's notes side panel.
    OpenList(NotesEntry),
    /// Start a blank note in the notes dialog.
    NewNote,
    /// Open a command history entry in a new draft.
    PrefillNote { title: String, body: String },
    /// Swap the notes for the AI assistant.
    OpenAi,
    /// Pre-fill the Note Editor with an AI reply for review before saving (R5).
    PrefillAiNote {
        title: String,
        body: String,
        in_side_panel: bool,
    },
    /// Pre-fill the Note Editor from selected terminal text (R5).
    PrefillTerminalSelection { text: String },
    /// Pre-fill the Note Editor from a captured terminal command block (R5).
    PrefillCommandBlock {
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
    },
    /// Import a Markdown file into the Note Editor (R5).
    ImportMarkdownPath(PathBuf),
}

/// Which notes list an entry point opens once an edited draft is out of the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesEntry {
    /// The notes dialog / full-screen workspace with every note.
    Tool,
    /// The notes workspace narrowed to one saved host.
    Host(HostId),
    /// The session's notes side panel, narrowed to the session.
    SidePanel,
}

/// What the note editor asks in its footer, one question at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteQuestion {
    /// Whether to drop the unsaved draft on the way out.
    Leave,
    /// Which version to keep of a note that was changed elsewhere.
    Overwrite,
}

impl NoteQuestion {
    /// The answers in the order of their buttons.
    #[must_use]
    pub const fn answers(self) -> &'static [NoteAnswer] {
        match self {
            Self::Leave => &[
                NoteAnswer::Discard,
                NoteAnswer::Save,
                NoteAnswer::KeepEditing,
            ],
            Self::Overwrite => &[
                NoteAnswer::KeepMine,
                NoteAnswer::LoadLatest,
                NoteAnswer::KeepEditing,
            ],
        }
    }
}

/// A button of a [`NoteQuestion`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteAnswer {
    /// Back to the draft: the answer of both questions that changes nothing.
    KeepEditing,
    /// Drop the draft and go where was asked.
    Discard,
    /// Persist the draft before continuing to the requested destination.
    Save,
    /// Save the draft over the other version.
    KeepMine,
    /// Replace the draft with the other version.
    LoadLatest,
}

impl NoteAnswer {
    /// How many answers there are, each with its own place in the keyboard's way.
    pub const COUNT: usize = 5;
}

/// Draft editor state for creating or editing a Runbook note.
pub struct NoteEditor {
    /// Note being edited, or `None` when creating a new note.
    pub id: Option<NoteId>,
    /// Title field.
    pub title: Entity<TextField>,
    /// Committed tag chips shown alongside the tag input (R6).
    pub tag_chips: Vec<String>,
    /// Input field for adding new tags (Enter/comma commits; Backspace removes last chip).
    pub tags: Entity<TextField>,
    /// Selected scope (Global, Host, or Group).
    pub scope: NoteScope,
    /// Initial pinned state preserved when importing a `.md` with `pinned: true` (R5).
    pub pinned: bool,
    /// Multi-line Markdown body editor.
    pub body: Entity<TextArea>,
    /// Active Edit / Preview / Split mode (R6).
    pub mode: NoteEditorMode,
    /// Whether the body editor renders in monospace font (R6).
    pub monospace: bool,
    /// Scroll handle for the live Markdown preview pane.
    pub preview_scroll: ScrollHandle,
    /// Relative position to restore after Edit and Preview have exchanged places.
    pub pending_scroll_ratio: Rc<Cell<Option<f32>>>,
    /// Last editor scroll ratio synced onto `preview_scroll` in Split mode (R5).
    pub last_synced_scroll_ratio: Rc<Cell<f32>>,
    /// Inline validation or write error shown in the footer banner.
    pub problem: Option<String>,
    /// Field-level validation error shown under the title field.
    pub title_problem: Option<String>,
    /// Field-level validation error shown under the tags field.
    pub tags_problem: Option<String>,
    /// Field-level validation error shown over/under the body field.
    pub body_problem: Option<String>,
    /// What the draft held when the editor opened.
    pub original: EditorSnapshot,
    /// What the library held of the note when the draft was last taken from it; `None`
    /// for a note that is not in the library.
    pub library: Option<EditorSnapshot>,
    /// The note was deleted while it was open here; saving adds it as a new one.
    pub removed_elsewhere: bool,
    /// A save waits for a choice between this draft and a change made elsewhere.
    pub confirm_overwrite: bool,
    /// The keyboard on the buttons of the editor's questions, by [`NoteAnswer`].
    pub question_focus: [FocusHandle; NoteAnswer::COUNT],
    /// A question was just asked and takes the keyboard on the next frame.
    pub question_focus_pending: bool,
    /// The button of the question Enter or Space went down on. Its release answers; the
    /// release of the key that asked does not.
    pub question_pressed: Option<NoteAnswer>,
    /// The field that last had the keyboard, which gets it back after the question.
    pub last_field: Option<FocusHandle>,
    /// True for pre-filled unsaved drafts (AI handoff, terminal capture, `.md` import)
    /// so pressing Escape or switching away triggers unsaved-draft confirmation (R5).
    pub prefilled_unsaved: bool,
    /// Continue this action once the user saves or discards their changes.
    pub confirm_leave: Option<LeaveEditor>,
    /// Preserve a requested switch through the external-change prompt after Save.
    pub after_save: Option<LeaveEditor>,
    /// Scroll of the title, tags and scope rows when the editor is too short for them.
    pub fields_scroll: ScrollHandle,
    /// The field row last brought into view for the keyboard focus or an open scope
    /// picker, so the reveal happens once per change.
    pub fields_revealed: Rc<Cell<Option<usize>>>,
    /// Scroll of the tag chips, which stay on the scope's row however many there are.
    pub tags_scroll: ScrollHandle,
}

impl NoteEditor {
    /// The mode as drawn: Split falls back to Edit where both views do not fit.
    pub fn shown_mode(&self, split_available: bool) -> NoteEditorMode {
        if self.mode == NoteEditorMode::Split && !split_available {
            NoteEditorMode::Edit
        } else {
            self.mode
        }
    }

    /// Has the question that was just asked take the keyboard on the next frame.
    pub fn focus_question(&mut self) {
        self.question_focus_pending = true;
        self.question_pressed = None;
    }

    /// Effective tag list combining committed tag chips and any uncommitted text in the
    /// tag input box, preserving order and deduplicating case-insensitively.
    #[must_use]
    pub fn effective_tags(&self, cx: &App) -> Vec<String> {
        let mut out = Vec::with_capacity(self.tag_chips.len());
        let mut seen = HashSet::new();
        for tag in self
            .tag_chips
            .iter()
            .cloned()
            .chain(parse_tags_input(self.tags.read(cx).text()))
        {
            let trimmed = tag.trim().to_owned();
            if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
                out.push(trimmed);
            }
        }
        out
    }

    /// What the draft holds now.
    #[must_use]
    pub fn snapshot(&self, cx: &App) -> EditorSnapshot {
        EditorSnapshot {
            title: self.title.read(cx).text().to_owned(),
            tags: self.effective_tags(cx),
            scope: self.scope.clone(),
            body: self.body.read(cx).text().to_owned(),
        }
    }

    /// Whether the draft differs from what the editor opened with, or holds an
    /// unsaved pre-filled capture/import/AI draft (R5).
    #[must_use]
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.prefilled_unsaved || self.differs_from(&self.original, cx)
    }

    /// Compare the current fields to a saved version or the version held for Revert.
    #[must_use]
    pub fn differs_from(&self, snapshot: &EditorSnapshot, cx: &App) -> bool {
        self.title.read(cx).text() != snapshot.title
            || self.body.read(cx).text() != snapshot.body
            || self.scope != snapshot.scope
            || self.effective_tags(cx) != snapshot.tags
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

/// Keyboard boundaries for the filter drawer covering a compact workspace.
pub struct NotesFilterDrawer {
    /// Initial focus and reverse traversal boundary in the drawer.
    pub first: FocusHandle,
    /// Last stop before Tab wraps to the first filter.
    pub done: FocusHandle,
}

/// Interactive UI state for both the full-screen Notes workspace and session side panel.
pub struct NotesPanelState {
    /// Search input field (lazily created with GPUI context).
    pub search: Option<Entity<TextField>>,
    /// Current search query mirror.
    pub query: String,
    /// Primary active tag filter, if any (cleared to `None` when all tag filters are cleared).
    pub tag_filter: Option<String>,
    /// Additional active tag filters when combining multiple tags in the 3-pane workspace (R5).
    pub extra_tag_filters: Vec<String>,
    /// Active scope filter.
    pub scope_filter: NotesFilter,
    /// Device-local sort order (pinned notes always come first).
    pub sort: NotesSort,
    /// Present while the navigation rail is open over a narrow workspace.
    pub nav_drawer: Option<NotesFilterDrawer>,
    /// Whether the Hosts section in the left navigation rail is expanded.
    pub nav_hosts_expanded: bool,
    /// Whether the Groups section in the left navigation rail is expanded.
    pub nav_groups_expanded: bool,
    /// Distraction-free focus reading mode in the terminal side panel (R5).
    pub focus_reading: bool,
    /// The open reader page in a single-column layout (dock or narrow workspace).
    /// `None` shows the list. An editor returns to the page that opened it.
    pub side_detail: Option<NoteId>,
    /// Currently selected note for reading.
    pub selected: Option<NoteId>,
    /// Open note editor, if creating or editing.
    pub editor: Option<NoteEditor>,
    /// Active parameter-fill dialog for a `{{var}}` Runbook command block (R6).
    pub template_fill: Option<NoteTemplateFill>,
    /// Active custom note template manager modal (R5).
    pub template_manager: Option<NoteTemplateManagerState>,
    /// Note awaiting delete confirmation.
    pub pending_delete: Option<NoteId>,
    /// Host/group mismatch confirmation before running a note command on another terminal (R6).
    pub pending_mismatch_run: Option<PendingMismatchRun>,
    /// Holds the keyboard for the list's Up and Down when no field inside has it.
    pub focus: Option<FocusHandle>,
    /// Moves keyboard focus onto `focus` on the next frame (after opening Notes, opening
    /// side-panel detail, or closing the in-note find bar / editor) (R5, R10).
    pub list_focus_pending: bool,
    /// Left navigation rail scroll handle.
    pub nav_scroll: ScrollHandle,
    /// List scroll handle.
    pub list_scroll: ScrollHandle,
    /// Reader scroll handle.
    pub detail_scroll: ScrollHandle,
    /// Rendered heading layout anchors for smooth clickable Outline jumps (R5).
    pub heading_anchors: MarkdownHeadingAnchors,
    /// Whether the heading outline popover is open in note detail.
    pub outline_open: bool,
    /// Whether the reader shows individual runbook steps and their controls.
    pub show_steps: bool,
    /// Whether the in-note find bar is open in note detail or editor (R5).
    pub find_open: bool,
    /// In-note find input field (decoupled from the library list search).
    pub find_field: Option<Entity<TextField>>,
    /// Mirror of the current in-note find query.
    pub find_query: String,
    /// Zero-based active match index for in-note find navigation.
    pub find_active_index: usize,
    /// Focuses `find_field` on the next frame after opening the in-note find bar.
    pub find_focus_pending: bool,
    /// Reveal the next rendered match once. Reading or scrolling must not snap back.
    pub find_scroll_pending: Cell<bool>,
    /// Whether the starter templates picker is open in a blank new note editor.
    pub templates_open: bool,
    /// Bulk multi-select mode in the full-screen notes list (R5).
    pub bulk_select_mode: bool,
    /// Notes currently selected for bulk `.md` export (R5).
    pub bulk_selected: HashSet<NoteId>,
    /// Per-session remembered values for custom `{{var}}` runbook parameters, strictly
    /// isolated by [`SessionId`] and cleared on session close (R6). Built-in live variables
    /// (`host`, `address`, `port`, `cwd`, `user`) are never stored here.
    pub session_vars: HashMap<SessionId, HashMap<String, String>>,
    /// Per-(note, session) Runbook step execution tracking (R6).
    pub runbook_runs: HashMap<(NoteId, Option<SessionId>), RunbookRunState>,
    /// Runbook step currently awaiting terminal `PendingPaste` confirmation per session (R6).
    pub pending_runbook_confirm: HashMap<SessionId, PendingRunbookStep>,
    /// The reader title's text as last drawn, for a test to read its wrapped lines.
    #[cfg(test)]
    pub detail_title_layout: std::cell::RefCell<Option<gpui::TextLayout>>,
}

impl Default for NotesPanelState {
    fn default() -> Self {
        Self {
            search: None,
            query: String::new(),
            tag_filter: None,
            extra_tag_filters: Vec::new(),
            scope_filter: NotesFilter::default(),
            sort: NotesSort::default(),
            nav_drawer: None,
            nav_hosts_expanded: true,
            nav_groups_expanded: true,
            focus_reading: false,
            side_detail: None,
            selected: None,
            editor: None,
            template_fill: None,
            template_manager: None,
            pending_delete: None,
            pending_mismatch_run: None,
            focus: None,
            list_focus_pending: false,
            nav_scroll: ScrollHandle::new(),
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            heading_anchors: MarkdownHeadingAnchors::new(),
            outline_open: false,
            show_steps: false,
            find_open: false,
            find_field: None,
            find_query: String::new(),
            find_active_index: 0,
            find_focus_pending: false,
            find_scroll_pending: Cell::new(false),
            templates_open: false,
            bulk_select_mode: false,
            bulk_selected: HashSet::new(),
            session_vars: HashMap::new(),
            runbook_runs: HashMap::new(),
            pending_runbook_confirm: HashMap::new(),
            #[cfg(test)]
            detail_title_layout: std::cell::RefCell::new(None),
        }
    }
}

impl NotesPanelState {
    /// Creates an empty panel state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Active tag filters in selection order (empty when `tag_filter` is `None`).
    #[must_use]
    pub fn active_tag_filters(&self) -> Vec<&str> {
        let Some(first) = self.tag_filter.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(1 + self.extra_tag_filters.len());
        out.push(first);
        for extra in &self.extra_tag_filters {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(extra))
            {
                out.push(extra.as_str());
            }
        }
        out
    }

    /// Whether `tag` is currently selected in the active tag filter set (case-insensitive).
    #[must_use]
    pub fn has_tag_filter(&self, tag: &str) -> bool {
        self.active_tag_filters()
            .iter()
            .any(|active| active.eq_ignore_ascii_case(tag))
    }

    /// Whether any tag filter is active.
    #[must_use]
    pub fn has_any_tag_filter(&self) -> bool {
        self.tag_filter.is_some()
    }

    /// Toggles `tag` in the multi-select tag filter set (R5).
    pub fn toggle_tag_filter(&mut self, tag: String) {
        if let Some(first) = self.tag_filter.as_deref() {
            if first.eq_ignore_ascii_case(&tag) {
                self.tag_filter = if self.extra_tag_filters.is_empty() {
                    None
                } else {
                    Some(self.extra_tag_filters.remove(0))
                };
                return;
            }
            if let Some(pos) = self
                .extra_tag_filters
                .iter()
                .position(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                self.extra_tag_filters.remove(pos);
            } else {
                self.extra_tag_filters.push(tag);
            }
        } else {
            self.extra_tag_filters.clear();
            self.tag_filter = Some(tag);
        }
    }

    /// Replaces the active tag filters with a single optional tag.
    pub fn set_single_tag_filter(&mut self, tag: Option<String>) {
        self.tag_filter = tag;
        self.extra_tag_filters.clear();
    }

    /// Clears every active tag filter.
    pub fn clear_tag_filters(&mut self) {
        self.tag_filter = None;
        self.extra_tag_filters.clear();
    }

    /// Looks up a remembered custom Runbook variable for `session_id` (R6).
    #[must_use]
    pub fn remembered_session_var(
        &self,
        session_id: Option<SessionId>,
        name: &str,
    ) -> Option<&str> {
        let sid = session_id?;
        self.session_vars
            .get(&sid)
            .and_then(|vars| vars.get(name))
            .map(String::as_str)
    }

    /// Stores a custom Runbook variable for `session_id`, ignoring live built-in variable names (R6).
    pub fn remember_session_var(
        &mut self,
        session_id: Option<SessionId>,
        name: &str,
        value: String,
    ) {
        if is_builtin_template_var(name) {
            return;
        }
        let Some(sid) = session_id else {
            return;
        };
        self.session_vars
            .entry(sid)
            .or_default()
            .insert(name.to_owned(), value);
    }

    /// Clears per-session remembered variables and Runbook execution tracking when a
    /// session is closed or reset (R6).
    pub fn clear_session_state(&mut self, session_id: SessionId) {
        self.session_vars.remove(&session_id);
        self.pending_runbook_confirm.remove(&session_id);
        self.runbook_runs
            .retain(|(_, sid), _| *sid != Some(session_id));
    }

    /// Resets transient reader state when switching to a different note (R5).
    pub fn on_note_switched(&mut self) {
        self.pending_delete = None;
        self.pending_mismatch_run = None;
        self.outline_open = false;
        self.show_steps = false;
        self.heading_anchors.clear();
        self.find_active_index = 0;
        self.find_scroll_pending
            .set(self.find_open && !self.find_query.is_empty());
        self.detail_scroll.set_offset(gpui::Point::default());
    }

    /// Drop the field together with its mirrored text. The next document starts
    /// with a fresh search, even when the previous one closed through Save.
    pub fn reset_find(&mut self) {
        self.find_open = false;
        self.find_field = None;
        self.find_query.clear();
        self.find_active_index = 0;
        self.find_focus_pending = false;
        self.find_scroll_pending.set(false);
    }

    /// Cancels any in-progress edit, delete confirmation, mismatch warning, template
    /// manager, or parameter dialog.
    pub fn reset_transient(&mut self) {
        self.editor = None;
        self.side_detail = None;
        self.focus_reading = false;
        self.template_fill = None;
        self.template_manager = None;
        self.reset_find();
        self.on_note_switched();
        self.list_focus_pending = false;
        self.templates_open = false;
        self.nav_drawer = None;
        self.bulk_select_mode = false;
        self.bulk_selected.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use shellune_core::{MAX_NOTE_BODY_CHARS, NoteId, SessionId};

    use super::{
        NotesPanelState, RunbookRunState, RunbookStepRecord, RunbookStepStatus,
        clamp_captured_command_block, clamp_captured_terminal_selection, clamp_note_body,
        default_note_export_name, is_builtin_template_var, unique_export_filename,
    };

    #[test]
    fn session_vars_are_isolated_per_session_and_never_store_builtins() {
        let mut panel = NotesPanelState::new();
        let s1 = SessionId::new();
        let s2 = SessionId::new();

        panel.remember_session_var(Some(s1), "service", "nginx".to_owned());
        panel.remember_session_var(Some(s1), "host", "prod-a".to_owned());
        panel.remember_session_var(Some(s1), "cwd", "/var/log".to_owned());
        panel.remember_session_var(Some(s1), "user", "ops".to_owned());
        panel.remember_session_var(Some(s2), "service", "postgres".to_owned());

        assert_eq!(
            panel.remembered_session_var(Some(s1), "service"),
            Some("nginx")
        );
        assert_eq!(
            panel.remembered_session_var(Some(s2), "service"),
            Some("postgres")
        );
        // Live built-in variables are never persisted into session_vars.
        assert_eq!(panel.remembered_session_var(Some(s1), "host"), None);
        assert_eq!(panel.remembered_session_var(Some(s1), "cwd"), None);
        assert_eq!(panel.remembered_session_var(Some(s1), "user"), None);
        assert!(is_builtin_template_var("USER"));
        assert!(is_builtin_template_var("host_address"));
        assert!(!is_builtin_template_var("service"));

        // Closing s1 clears only s1's vars and runbook runs.
        let note_id = NoteId::new();
        panel
            .runbook_runs
            .entry((note_id, Some(s1)))
            .or_default()
            .steps
            .insert(
                0,
                RunbookStepRecord {
                    status: RunbookStepStatus::Succeeded,
                    exit_code: Some(0),
                    output_excerpt: None,
                },
            );
        panel
            .runbook_runs
            .entry((note_id, Some(s2)))
            .or_default()
            .steps
            .insert(
                0,
                RunbookStepRecord {
                    status: RunbookStepStatus::Submitted,
                    exit_code: None,
                    output_excerpt: None,
                },
            );

        panel.pending_runbook_confirm.insert(
            s1,
            super::PendingRunbookStep {
                note_id,
                step_index: 0,
                generation: 0,
            },
        );
        panel.pending_runbook_confirm.insert(
            s2,
            super::PendingRunbookStep {
                note_id,
                step_index: 1,
                generation: 0,
            },
        );

        panel.clear_session_state(s1);
        assert_eq!(panel.remembered_session_var(Some(s1), "service"), None);
        assert_eq!(
            panel.remembered_session_var(Some(s2), "service"),
            Some("postgres")
        );
        assert!(!panel.runbook_runs.contains_key(&(note_id, Some(s1))));
        assert!(panel.runbook_runs.contains_key(&(note_id, Some(s2))));
        assert!(!panel.pending_runbook_confirm.contains_key(&s1));
        assert!(panel.pending_runbook_confirm.contains_key(&s2));
    }

    #[test]
    fn multi_tag_filters_toggle_and_promote_cleanly() {
        let mut panel = NotesPanelState::new();
        assert!(panel.active_tag_filters().is_empty());

        panel.toggle_tag_filter("ops".to_owned());
        panel.toggle_tag_filter("prod".to_owned());
        panel.toggle_tag_filter("nginx".to_owned());
        assert_eq!(panel.active_tag_filters(), vec!["ops", "prod", "nginx"]);
        assert!(panel.has_tag_filter("PROD"));

        // Removing the primary tag promotes the next tag cleanly.
        panel.toggle_tag_filter("OPS".to_owned());
        assert_eq!(panel.active_tag_filters(), vec!["prod", "nginx"]);

        // Clearing primary tag_filter (as toasts.rs does) disables all tag filters.
        panel.tag_filter = None;
        assert!(panel.active_tag_filters().is_empty());
    }

    #[test]
    fn terminal_capture_clamping_stays_within_max_note_body_chars() {
        let huge = "x".repeat(MAX_NOTE_BODY_CHARS + 5_000);
        let (sel, truncated) = clamp_captured_terminal_selection(&huge, MAX_NOTE_BODY_CHARS);
        assert!(truncated);
        assert!(sel.chars().count() <= MAX_NOTE_BODY_CHARS);
        assert!(sel.starts_with("```text\n"));
        assert!(sel.ends_with("\n```"));

        let (blk, blk_trunc) = clamp_captured_command_block(
            "journalctl -u nginx",
            &huge,
            Some(1),
            Some("/etc/nginx"),
            MAX_NOTE_BODY_CHARS,
        );
        assert!(blk_trunc);
        assert!(blk.chars().count() <= MAX_NOTE_BODY_CHARS);
        assert!(blk.contains("journalctl -u nginx"));

        let (body, body_trunc) = clamp_note_body(&huge, MAX_NOTE_BODY_CHARS);
        assert!(body_trunc);
        assert!(body.chars().count() <= MAX_NOTE_BODY_CHARS);
    }

    #[test]
    fn runbook_run_state_tracks_progress_next_step_and_reset() {
        let mut run = RunbookRunState::default();
        assert_eq!(run.succeeded_count(3), 0);
        assert_eq!(run.next_pending_step(3), Some(0));

        run.steps.insert(
            0,
            RunbookStepRecord {
                status: RunbookStepStatus::Succeeded,
                exit_code: Some(0),
                output_excerpt: Some("ok".to_owned()),
            },
        );
        run.steps.insert(
            1,
            RunbookStepRecord {
                status: RunbookStepStatus::Failed,
                exit_code: Some(2),
                output_excerpt: Some("err".to_owned()),
            },
        );
        assert_eq!(run.succeeded_count(3), 1);
        assert_eq!(run.next_pending_step(3), Some(1));

        let gen_before = run.generation;
        run.reset();
        assert_eq!(run.succeeded_count(3), 0);
        assert_eq!(run.next_pending_step(3), Some(0));
        assert!(run.generation > gen_before);
    }

    #[test]
    fn unique_export_filenames_deduplicate_case_insensitively() {
        let mut used = HashSet::new();
        assert_eq!(
            default_note_export_name("Nginx 502 / Prod!"),
            "Nginx-502-Prod.md"
        );
        assert_eq!(default_note_export_name("///"), "runbook-note.md");
        assert_eq!(unique_export_filename("Deploy", &mut used), "Deploy.md");
        assert_eq!(unique_export_filename("deploy", &mut used), "deploy-2.md");
        assert_eq!(unique_export_filename("DEPLOY", &mut used), "DEPLOY-3.md");
    }

    #[test]
    fn note_library_persists_custom_templates_pinned_create_and_guards_readonly() {
        let dir = std::env::temp_dir().join(format!("shellune-notes-test-{}", NoteId::new()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let store = shellune_storage::NoteStore::at(&dir);
        let path = store.path().to_path_buf();
        let mut lib = super::NoteLibrary::load(store);
        assert!(lib.can_write());

        let pinned_id = lib
            .create_with_pinned(
                "Pinned Runbook",
                vec!["ops".to_owned()],
                shellune_core::NoteScope::Global,
                "```sh\necho ok\n```",
                true,
            )
            .expect("create pinned note");
        assert!(lib.get(pinned_id).expect("note").pinned());

        let tpl_id = lib
            .create_template(
                "Post-mortem",
                "Incident: ",
                vec!["incident".to_owned()],
                "## Timeline\n\n- \n",
            )
            .expect("create template");
        assert_eq!(lib.templates().len(), 1);
        lib.update_template(
            &tpl_id,
            "Post-mortem v2",
            "Incident Report: ",
            vec!["incident".to_owned(), "ops".to_owned()],
            "## Root Cause\n",
        )
        .expect("update template");

        // Reload from disk and verify lossless persistence.
        let mut reloaded = super::NoteLibrary::load(shellune_storage::NoteStore::at(&dir));
        assert!(reloaded.get(pinned_id).expect("reloaded note").pinned());
        let tpl = reloaded.get_template(&tpl_id).expect("reloaded template");
        assert_eq!(tpl.name, "Post-mortem v2");
        assert_eq!(tpl.tags, vec!["incident", "ops"]);

        assert!(reloaded.remove_template(&tpl_id).expect("remove template"));
        assert!(reloaded.templates().is_empty());

        // Corrupt notes.json on disk: read-only mode refuses all writes without overwriting.
        std::fs::write(&path, "{not valid json").expect("corrupt notes.json");
        let mut readonly = super::NoteLibrary::load(shellune_storage::NoteStore::at(&dir));
        assert!(!readonly.can_write());
        assert!(readonly.read_problem().is_some());
        assert!(
            readonly
                .create(
                    "Blocked",
                    Vec::<String>::new(),
                    shellune_core::NoteScope::Global,
                    ""
                )
                .is_err()
        );
        assert!(
            readonly
                .create_template("Blocked", "", Vec::<String>::new(), "")
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("preserved file"),
            "{not valid json"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visible_nav_groups_suppresses_empty_groups_except_active_filter() {
        use shellune_core::GroupPath;
        use std::collections::HashMap;

        use super::{NotesFilter, visible_nav_groups};

        let prod = GroupPath::parse("Prod").expect("prod");
        let staging = GroupPath::parse("Staging").expect("staging");
        let empty = GroupPath::parse("Empty").expect("empty");
        let all = vec![prod.clone(), staging.clone(), empty.clone()];

        // No groups have notes and filter is All -> completely empty (heading hidden).
        let counts = HashMap::new();
        assert!(visible_nav_groups(all.clone(), &counts, &NotesFilter::All).is_empty());

        // Only groups with notes appear by default.
        let mut counts = HashMap::new();
        counts.insert(prod.clone(), 2);
        assert_eq!(
            visible_nav_groups(all.clone(), &counts, &NotesFilter::All),
            vec![(prod.clone(), 2)]
        );

        // An active filter pointing to a 0-count group stays visible so the user can see/clear it.
        assert_eq!(
            visible_nav_groups(all, &counts, &NotesFilter::Group(empty.clone())),
            vec![(prod, 2), (empty, 0)]
        );
    }
}
