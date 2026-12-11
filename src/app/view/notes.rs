//! Runbook notes UI: standalone modal manager (`Tool::Notes`) and session
//! right-side docked panel (`SessionSidePanel::Notes`), supporting Global/Host/Group
//! scopes, search and tag filtering, dangling scope notice and rebinding,
//! plaintext non-secret warning, Markdown code block Insert/Confirm-Run actions,
//! and explicit Attach-to-AI handoff (R1, R2, R3, R4).

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, FontWeight, KeyDownEvent, Pixels, SharedString, Stateful, Window, div, px,
};

use shellune_core::{
    GroupPath, HostId, MAX_NOTE_BODY_CHARS, MAX_NOTE_TAGS, MAX_NOTE_TITLE_CHARS, MdBlock, MdInline,
    Note, NoteId, NoteProblem, NoteScope, SessionKind, check_note_tag, count_markdown_tasks,
    extract_template_var_specs, parse_imported_markdown, parse_markdown, substitute_template_vars,
};

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::markdown::{CodeAction, CodeActions, MarkdownOptions, render_markdown};
use crate::app::nav::Destination;
use crate::app::notes::{
    EditorSnapshot, LeaveEditor, NoteEditor, NoteEditorMode, NoteSaveError, NoteTemplateFill,
    NotesEntry, NotesFilter, NotesSort, format_tags_input, now_unix, parse_tags_input,
};
use crate::app::terminal::{SnippetOffer, monospace_family};
use crate::app::text_area::{MarkdownFormat, TextArea};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// The least height of the Markdown body editor, before zoom: the body takes what
/// the editor leaves it and scrolls inside, and the fields above it give way first.
const NOTE_BODY_MIN_HEIGHT: f32 = 96.0;

/// The most height the note editor takes in the notes dialog, before zoom.
const NOTES_EDITOR_HEIGHT: f32 = 560.0;

/// The least height the note editor takes in the notes dialog, before zoom; a
/// shorter window scrolls the dialog's body instead.
const NOTES_EDITOR_MIN_HEIGHT: f32 = 240.0;

/// What the notes dialog draws around the editor - the margins, its header, its
/// footer with Save and Cancel, the body's padding - before zoom.
const NOTES_EDITOR_CHROME: f32 = 152.0;

/// Maximum height of the notes list when it sits above the detail, before zoom.
const NOTE_LIST_MAX_HEIGHT: f32 = 240.0;

/// Maximum height of the note reader pane when it sits under the list, before zoom.
const NOTE_DETAIL_MAX_HEIGHT: f32 = 320.0;

/// Width of the list column when the dialog shows the list beside the detail, before zoom.
const NOTES_LIST_WIDTH: f32 = 300.0;

/// The narrowest the detail column may be beside the list, before zoom. A dialog
/// narrower than both stacks them instead.
const NOTES_DETAIL_MIN_WIDTH: f32 = 320.0;

/// Height of the list and detail columns side by side, before zoom.
const NOTES_SPLIT_HEIGHT: f32 = 440.0;

/// What the notes dialog draws above and around the side-by-side columns - its
/// header, search and filters, margins - before zoom: a short window shortens the
/// columns by what it lacks.
const NOTES_SPLIT_CHROME: f32 = 320.0;

/// The shortest the side-by-side columns get, before zoom; below it the dialog's
/// body scrolls instead.
const NOTES_SPLIT_MIN_HEIGHT: f32 = 240.0;

/// The narrowest a note's title column gets before its actions wrap under it,
/// before zoom.
const NOTE_HEADING_MIN_WIDTH: f32 = 160.0;

/// How many tags a list row shows before it says how many more there are.
const ROW_TAGS: usize = 3;

/// The widest one tag gets in a list row before it ends in an ellipsis, before zoom.
const ROW_TAG_MAX_WIDTH: f32 = 96.0;

/// The width of the mark at the start of the selected list row, before zoom.
const ROW_MARKER_WIDTH: f32 = 3.0;

/// How much of a search an empty list repeats, in characters.
const QUERY_ECHO_CHARS: usize = 40;

/// The longest excerpt of a note's body a list row keeps, in characters.
const EXCERPT_CHARS: usize = 140;

/// Modal width for the standalone Runbook notes manager, before zoom.
const NOTES_MODAL_WIDTH: f32 = 900.0;

/// Modal width for the `{{var}}` command parameter-fill overlay, before zoom.
const TEMPLATE_FILL_MODAL_WIDTH: f32 = 520.0;

/// Maximum height of the substituted command preview box inside the parameter-fill overlay, before zoom.
const TEMPLATE_PREVIEW_MAX_HEIGHT: f32 = 140.0;

/// Maximum existing-tag autocomplete pills shown under the tag input.
const MAX_TAG_SUGGESTIONS: usize = 6;

/// Minimum inner dialog width for side-by-side Edit | Preview split mode, before zoom.
/// Below this (including 720x480 narrow windows), the editor falls back to Edit / Preview.
const NOTE_EDITOR_SPLIT_MIN_WIDTH: f32 = 700.0;

/// Minimum width of the tag input inside the wrapping tag + hint row, before zoom.
const TAG_INPUT_MIN_WIDTH: f32 = 140.0;

/// Modal width for the standalone AI assistant dialog, before zoom.
pub(super) const AI_MODAL_WIDTH: f32 = 580.0;

impl ShelluneView {
    /// Whether the Runbook Notes module is enabled on this device (R1).
    #[must_use]
    pub fn notes_enabled(&self) -> bool {
        self.notes_enabled
    }

    /// Toggles the Runbook Notes module (R1).
    ///
    /// Turning it off hides all UI/palette entries and closes any open notes tool
    /// or side panel without deleting any saved notes.
    pub fn set_notes_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.notes_enabled == enabled {
            return;
        }
        self.notes_enabled = enabled;
        if !enabled {
            if self.tool == Some(Tool::Notes) {
                self.tool = None;
            }
            if self.workspace.destination() == Destination::Notes {
                let fallback = if self.can_dock_to_side_panel() {
                    Destination::LocalShells
                } else {
                    Destination::Hosts
                };
                self.workspace.select(fallback);
            }
            if self.session_side_panel == Some(super::SessionSidePanel::Notes) {
                self.session_side_panel = None;
            }
            self.notes_panel.reset_transient();
            self.markdown_selection.clear();
            self.ai_panel.strip_note_chips();
            if matches!(
                self.open_picker_kind(),
                Some(
                    super::shell::PickerKind::AiSaveNote(_)
                        | super::shell::PickerKind::AiReplyActions(_)
                )
            ) {
                self.open_picker = None;
            }
            self.mcp_cancel_note_approvals();
        }
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| pane.set_notes_enabled(enabled, cx));
        }
        self.mcp_notify_catalog_changed(true, true, true);
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Counts runbook notes explicitly scoped to the active session's host or group
    /// (excluding Global notes), for the side panel tab badge.
    pub(super) fn active_session_bound_notes_count(&self) -> usize {
        let (session_host, session_group) = self.active_session_host_and_group();
        if session_host.is_none() && session_group.is_none() {
            return 0;
        }
        self.notes
            .notes()
            .iter()
            .filter(|note| match note.scope() {
                NoteScope::Host { host_id } => session_host == Some(*host_id),
                NoteScope::Group { group_path } => session_group
                    .as_ref()
                    .is_some_and(|g| g.starts_with(group_path)),
                NoteScope::Global => false,
            })
            .count()
    }

    /// Opens the Runbook note editor pre-filled with selected terminal text wrapped in
    /// a fenced code block and scoped to the active session's host/group.
    pub fn open_note_draft_from_terminal_selection(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled || !self.notes.can_write() || text.trim().is_empty() {
            return;
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Terminal note");
        let title: String = first_line
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let body = format!("```text\n{}\n```", text.trim_end());
        let scope = self.default_scope_for_active_session();
        let in_side = self.side_panel_context();
        if in_side {
            self.open_notes_side_tab(cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        self.start_note_editor(None, scope, title.trim(), "", &body, cx);
    }

    /// Opens the Runbook note editor pre-filled with a captured OSC 133/633 command block
    /// (command, working directory, exit code, and retained output) in Markdown.
    pub fn open_note_draft_from_command_block(
        &mut self,
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
        let first_cmd = command
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Command note");
        let title: String = first_cmd
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let mut body = String::new();
        if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            body.push_str(&format!("- Working directory: `{dir}`\n"));
        }
        if let Some(code) = exit_code {
            body.push_str(&format!("- Exit code: `{code}`\n"));
        }
        if !body.is_empty() {
            body.push('\n');
        }
        if !command.trim().is_empty() {
            body.push_str("```sh\n");
            body.push_str(command.trim_end());
            body.push_str("\n```\n");
        }
        if !output.trim().is_empty() {
            body.push_str("\n### Output\n\n```text\n");
            body.push_str(output.trim_end());
            body.push_str("\n```\n");
        }
        let scope = self.default_scope_for_active_session();
        let in_side = self.side_panel_context();
        if in_side {
            self.open_notes_side_tab(cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        self.start_note_editor(None, scope, title.trim(), "terminal", body.trim_end(), cx);
    }

    /// Opens the Runbook notes: the Notes tab of the session side panel beside a
    /// terminal, or the standalone notes dialog on pages without one (ADR-1).
    ///
    /// In the dialog an edited draft is not dropped for a fresh list: it is shown
    /// with the question, and the list opens once the draft is discarded (ADR-5).
    /// The side panel shows the notes as they were left, the draft included.
    pub fn open_notes_tool(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        if self.side_panel_context() {
            self.open_notes_side_tab(cx);
            return;
        }
        if self.notes_ask_before(LeaveEditor::OpenList(NotesEntry::Tool), cx) {
            return;
        }
        self.open_notes_list_now(NotesEntry::Tool, cx);
    }

    /// Shows the Notes tab of the session side panel. Switched to from the AI tab it
    /// is as it was left - the list, an open note or the editor (ADR-3); opened
    /// with the panel closed and no draft kept, it starts on the session's list.
    fn open_notes_side_tab(&mut self, cx: &mut Context<Self>) {
        if self.session_side_panel.is_none() && self.notes_panel.editor.is_none() {
            self.open_notes_list_now(NotesEntry::SidePanel, cx);
            return;
        }
        self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
    }

    /// Opens a notes list fresh, dropping whatever editor or question was open.
    fn open_notes_list_now(&mut self, entry: NotesEntry, cx: &mut Context<Self>) {
        self.ensure_notes_search_field(cx);
        self.notes_panel.reset_transient();
        match entry {
            NotesEntry::Tool | NotesEntry::Host(_) => {
                self.notes_panel.scope_filter = match entry {
                    NotesEntry::Host(host_id) => NotesFilter::Host(host_id),
                    _ => NotesFilter::All,
                };
                self.ensure_selected_note();
                self.open_fullscreen_destination(Destination::Notes, cx);
            }
            NotesEntry::SidePanel => {
                self.notes_panel.scope_filter = NotesFilter::Session;
                self.notes_panel.side_detail = None;
                self.ensure_selected_note();
                self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
            }
        }
    }

    /// Whether the note editor is on screen: in the full-screen Notes workspace, in the
    /// legacy notes dialog, or in the session's notes side panel as it is drawn now.
    pub(super) fn notes_editor_shown(&self) -> bool {
        self.notes_panel.editor.is_some()
            && (self.workspace.destination() == Destination::Notes
                || self.tool == Some(Tool::Notes)
                || self.notes_side_panel_drawn())
    }

    /// Whether the note editor holds unsaved changes.
    pub(super) fn notes_draft_dirty(&self, cx: &App) -> bool {
        self.notes_panel
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx))
    }

    /// Returns the draft's display title (or an untitled fallback) when an unsaved note
    /// draft is dirty, for the window/app close guard (R5).
    pub(super) fn notes_dirty_draft_title(&self, cx: &App) -> Option<String> {
        let editor = self.notes_panel.editor.as_ref()?;
        if !editor.is_dirty(cx) {
            return None;
        }
        let title = editor.title.read(cx).text().trim().to_owned();
        if title.is_empty() {
            Some(
                copy::shared_for(self.workspace.locale())
                    .close_app_unsaved_note_untitled
                    .to_owned(),
            )
        } else {
            Some(title)
        }
    }

    /// Toggles the note editor between Edit and Preview modes (R5).
    pub(super) fn notes_toggle_editor_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_mut() {
            editor.mode = match editor.mode {
                NoteEditorMode::Edit => NoteEditorMode::Preview,
                NoteEditorMode::Preview | NoteEditorMode::Split => NoteEditorMode::Edit,
            };
            cx.notify();
        }
    }

    /// Asks before `to` would drop an edited draft: the draft is brought back on
    /// screen - onto the side panel's Notes tab beside a terminal, into the notes
    /// dialog elsewhere - with the inline
    /// question, and `to` waits for "Discard". The first way out asked for is the
    /// one that waits. Returns whether the caller must stop here.
    pub(super) fn notes_ask_before(&mut self, to: LeaveEditor, cx: &mut Context<Self>) -> bool {
        if !self.notes_draft_dirty(cx) {
            return false;
        }
        if !self.notes_editor_shown() {
            self.notes_show_editor(cx);
        }
        if let Some(editor) = self.notes_panel.editor.as_mut()
            && editor.confirm_leave.is_none()
        {
            editor.confirm_leave = Some(to);
        }
        cx.notify();
        true
    }

    /// Brings the note editor on screen: the side panel's Notes tab beside a
    /// terminal, or the full-screen Notes workspace elsewhere.
    fn notes_show_editor(&mut self, cx: &mut Context<Self>) {
        self.ensure_notes_search_field(cx);
        if self.side_panel_context() {
            self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
    }

    /// Before another session is shown: an edited draft asks first, and the session
    /// changes once it is discarded. Returns whether the switch must wait.
    pub(super) fn notes_hold_session_switch(
        &mut self,
        id: shellune_core::SessionId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active == Some(id) {
            return false;
        }
        self.notes_ask_before(LeaveEditor::ActivateSession(id), cx)
    }

    /// Before a page or tool of the main navigation is shown: when the change would
    /// hide an edited draft that is on screen, the draft asks first, and the
    /// destination is chosen once it is discarded. Returns whether the change must
    /// wait.
    pub(super) fn notes_hold_destination(
        &mut self,
        destination: Destination,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.notes_editor_shown() {
            return false;
        }
        let hides = match destination {
            // Staying on or expanding into full-screen Notes keeps the editor visible.
            Destination::Notes => false,
            // Tools take the place of the notes workspace and cover the side panel.
            Destination::Transfers | Destination::Forwards => true,
            // Returning to a terminal tab hides a full-screen Notes editor unless it is
            // docked into the session side panel.
            Destination::Sessions | Destination::LocalShells => {
                if self.workspace.destination() == Destination::Notes {
                    self.session_side_panel != Some(super::SessionSidePanel::Notes)
                        || !self.shows_terminal(Destination::LocalShells)
                } else {
                    self.tool != Some(Tool::Notes) && !self.shows_terminal(Destination::LocalShells)
                }
            }
            page => self.tool != Some(Tool::Notes) && !self.shows_terminal(page),
        };
        hides && self.notes_ask_before(LeaveEditor::Destination(destination), cx)
    }

    /// Whether the session's notes side panel is on screen now: no dialog over it,
    /// the session's page shown, and the files not in its place.
    pub(super) fn notes_side_panel_drawn(&self) -> bool {
        self.session_side_panel == Some(super::SessionSidePanel::Notes)
            && self.notes_enabled
            && self.tool.is_none()
            && self.side_panel_context()
            && !self.active.is_some_and(|id| self.files.is_open(id))
    }

    /// Opens the standalone Runbook notes tool pre-filtered to one saved host (R2).
    pub fn open_notes_for_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        let entry = NotesEntry::Host(host_id);
        if self.notes_ask_before(LeaveEditor::OpenList(entry), cx) {
            return;
        }
        self.open_notes_list_now(entry, cx);
    }

    /// Opens a blank new-note editor: on the side panel's Notes tab beside a
    /// terminal, in the notes dialog elsewhere (R2, ADR-1).
    pub fn open_new_note_tool(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        if self.notes_ask_before(LeaveEditor::NewNote, cx) {
            return;
        }
        self.open_new_note_now(cx);
    }

    fn open_new_note_now(&mut self, cx: &mut Context<Self>) {
        self.ensure_notes_search_field(cx);
        let default_scope = self.default_scope_for_active_session();
        self.start_note_editor(None, default_scope, "", "", "", cx);
        self.notes_show_editor(cx);
    }

    /// Opens the Notes tab of the session side panel, or closes the panel when it
    /// already shows the notes (R2, ADR-1). Without a terminal on screen the notes
    /// dialog opens instead.
    pub fn toggle_notes_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        self.toggle_side_panel_tab(super::SessionSidePanel::Notes, cx);
    }

    /// Stages a Runbook or AI command block into the active live terminal (R3, R6).
    ///
    /// * `execute = false, always_confirm = false`: single-line inserts without
    ///   submitting; multi-line or control characters trigger confirmation.
    /// * `execute = true, always_confirm = true`: ALWAYS waits behind the explicit
    ///   terminal confirmation dialog before any bytes are written or submitted.
    pub fn stage_terminal_command(
        &mut self,
        body: &str,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        let ux = copy::ux();
        let pane = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane().cloned())
            .flatten();
        let Some(pane) = pane else {
            self.toast(
                Tone::Warning,
                ux.snippet_no_terminal.to_owned(),
                Some(ux.snippet_no_terminal_body.to_owned()),
                cx,
            );
            return;
        };
        if !pane.read(cx).is_live() {
            self.toast(
                Tone::Warning,
                ux.snippet_terminal_ended.to_owned(),
                Some(ux.snippet_terminal_ended_body.to_owned()),
                cx,
            );
            return;
        }
        let offer = pane.update(cx, |pane, cx| {
            pane.stage_command_confirmed(body, execute, always_confirm, cx)
        });
        match offer {
            SnippetOffer::Written => {
                if self.tool == Some(Tool::Notes) {
                    self.tool = None;
                    self.notes_panel.reset_transient();
                    self.pane_focus_pending = self.active;
                } else if self.session_side_panel.is_some() && !execute {
                    // Clicking Insert from the docked AI/Notes side panel hands keyboard
                    // focus straight back to the active terminal (R2).
                    self.pane_focus_pending = self.active;
                }
                let title = if execute {
                    ux.snippet_sent
                } else {
                    ux.snippet_inserted
                };
                self.toast(Tone::Positive, title, None, cx);
                cx.notify();
            }
            SnippetOffer::Waiting => {
                if self.tool == Some(Tool::Notes) {
                    self.tool = None;
                    self.notes_panel.reset_transient();
                }
                self.settle_snippet_note(cx);
                let toast = self.toast(
                    Tone::Neutral,
                    ux.snippet_waiting.to_owned(),
                    Some(copy::fill(
                        ux.snippet_waiting_body,
                        &[(
                            "cancel",
                            self.workspace.locale().strings().terminal_paste_cancel,
                        )],
                    )),
                    cx,
                );
                if let Some(session) = self.active {
                    self.snippet_note = Some(super::SnippetNote { session, toast });
                }
                cx.notify();
            }
            SnippetOffer::Empty => {
                self.toast(
                    Tone::Warning,
                    ux.snippet_problem_body_empty.to_owned(),
                    None,
                    cx,
                );
                cx.notify();
            }
        }
    }

    /// Opens the Note Editor pre-filled with an AI reply (suggested title, `"ai"` tag,
    /// current session scope or Global, and Markdown body) so the user can review and
    /// adjust before saving (R5).
    pub fn open_ai_reply_as_note_draft(
        &mut self,
        title: String,
        body: String,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled {
            return;
        }
        let in_side_panel = self.side_panel_context();
        if self.notes_draft_dirty(cx) {
            if in_side_panel {
                self.ensure_notes_search_field(cx);
                self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
            } else {
                self.open_fullscreen_destination(Destination::Notes, cx);
            }
            self.notes_ask_before(
                LeaveEditor::PrefillAiNote {
                    title,
                    body,
                    in_side_panel,
                },
                cx,
            );
            return;
        }
        self.open_ai_reply_as_note_draft_now(title, body, in_side_panel, cx);
    }

    fn open_ai_reply_as_note_draft_now(
        &mut self,
        title: String,
        body: String,
        in_side_panel: bool,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let scope = self.default_scope_for_active_session();
        let clean_title: String = if title.trim().is_empty() {
            copy::notes_for(locale).title.to_owned()
        } else {
            title
                .trim()
                .chars()
                .take(shellune_core::MAX_NOTE_TITLE_CHARS)
                .collect()
        };
        self.ensure_notes_search_field(cx);
        self.start_note_editor(None, scope, &clean_title, "ai", &body, cx);
        if in_side_panel {
            self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        cx.notify();
    }

    /// Creates a new note from an AI reply at once, and offers to open it (R3).
    pub fn save_ai_reply_as_note(
        &mut self,
        title: String,
        body: String,
        cx: &mut Context<Self>,
    ) -> Result<NoteId, String> {
        if !self.notes_enabled {
            return Err(copy::notes_for(self.workspace.locale())
                .read_error_title
                .to_owned());
        }
        let scope = self.default_scope_for_active_session();
        let locale = self.workspace.locale();
        let clean_title = if title.trim().is_empty() {
            copy::notes_for(locale).title.to_owned()
        } else {
            title
                .trim()
                .chars()
                .take(shellune_core::MAX_NOTE_TITLE_CHARS)
                .collect()
        };
        match self
            .notes
            .create(clean_title, ["ai".to_owned()], scope, body)
        {
            Ok(id) => {
                self.note_data_changed(cx);
                self.notes_panel.selected = Some(id);
                let title = self
                    .notes
                    .get(id)
                    .map(|note| note.title().to_owned())
                    .unwrap_or_default();
                self.toast_with_action(
                    Tone::Positive,
                    copy::fill(copy::ai_for(locale).toast_saved_note, &[("title", &title)]),
                    None,
                    Some(super::toasts::ToastAction::OpenNote(id)),
                    cx,
                );
                cx.notify();
                Ok(id)
            }
            Err(error) => {
                let text = error.text(locale);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                Err(text)
            }
        }
    }

    /// Appends an AI reply to an existing Runbook note (R3).
    pub fn append_ai_reply_to_note(
        &mut self,
        id: NoteId,
        addition: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.notes_enabled {
            return Err(copy::notes_for(self.workspace.locale())
                .read_error_title
                .to_owned());
        }
        let locale = self.workspace.locale();
        let title = self
            .notes
            .get(id)
            .map(|note| note.title().to_owned())
            .unwrap_or_default();
        match self.notes.append_body(id, addition) {
            Ok(()) => {
                self.note_data_changed(cx);
                self.toast_with_action(
                    Tone::Positive,
                    copy::fill(
                        copy::notes_for(locale).toast_appended,
                        &[("title", title.as_str())],
                    ),
                    None,
                    Some(super::toasts::ToastAction::OpenNote(id)),
                    cx,
                );
                cx.notify();
                Ok(())
            }
            Err(error) => {
                let text = error.text(locale);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                Err(text)
            }
        }
    }

    pub(super) fn ensure_notes_search_field(&mut self, cx: &mut Context<Self>) {
        if self.notes_panel.search.is_some() {
            return;
        }
        let placeholder = copy::notes_for(self.workspace.locale()).search_placeholder;
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field.set_bubbles_vertical_arrows(true);
            field
        });
        if self.notes_panel.focus.is_none() {
            self.notes_panel.focus = Some(cx.focus_handle());
        }
        cx.observe(&field, |this, field, cx| {
            let next = field.read(cx).text().to_owned();
            if this.notes_panel.query != next {
                this.notes_panel.query = next;
                this.ensure_selected_note();
                cx.notify();
            }
        })
        .detach();
        self.notes_panel.search = Some(field);
    }

    pub(super) fn active_session_host_and_group(&self) -> (Option<HostId>, Option<GroupPath>) {
        let Some(session_id) = self.active else {
            return (None, None);
        };
        let Some(session) = self.workspace.session(session_id) else {
            return (None, None);
        };
        let host_id = match session.kind() {
            SessionKind::Remote { host }
            | SessionKind::Rdp { host }
            | SessionKind::Vnc { host }
            | SessionKind::Serial { host }
            | SessionKind::Telnet { host } => Some(*host),
            SessionKind::Local { .. } => None,
        };
        let Some(host_id) = host_id else {
            return (None, None);
        };
        let group_path = self
            .book
            .connection(host_id)
            .and_then(|record| record.group_path());
        (Some(host_id), group_path)
    }

    fn default_scope_for_active_session(&self) -> NoteScope {
        let (host_id, _) = self.active_session_host_and_group();
        match host_id {
            Some(host_id) if self.book.connection(host_id).is_some() => NoteScope::Host { host_id },
            _ => NoteScope::Global,
        }
    }

    fn start_note_editor(
        &mut self,
        id: Option<NoteId>,
        scope: NoteScope,
        title: &str,
        tags: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::notes_for(self.workspace.locale());
        let metrics = self.metrics();
        let least = metrics.scale(NOTE_BODY_MIN_HEIGHT);
        let initial_chips = parse_tags_input(tags);
        let title_field =
            cx.new(|cx| TextField::with_text(strings.field_title_placeholder, title, cx));
        let tags_field = cx.new(|cx| TextField::new(strings.tags_input_placeholder, cx));
        let body_area = cx.new(|cx| {
            // The body takes the height the editor leaves it and scrolls inside.
            let mut area = TextArea::new(body, least, cx);
            area.set_fills_height(true, cx);
            area.set_frameless(true, cx);
            area.set_placeholder(strings.field_body_placeholder, cx);
            area
        });
        // Wire full Tab / Shift+Tab focus flow across title -> tags -> body (R2, R6),
        // skipping `body` when the editor is in Preview-only mode where `body` is unmounted.
        {
            let view_for_title = cx.entity().downgrade();
            let tags_next = tags_field.downgrade();
            let body_prev = body_area.downgrade();
            title_field.update(cx, |field, _cx| {
                field.on_tab(move |shift, window, app| {
                    let preview_only = view_for_title
                        .upgrade()
                        .and_then(|v| v.read(app).notes_panel.editor.as_ref().map(|e| e.mode))
                        == Some(NoteEditorMode::Preview);
                    if shift {
                        if preview_only {
                            if let Some(target) = tags_next.upgrade() {
                                let handle = target.read(app).focus_handle().clone();
                                window.focus(&handle);
                                return true;
                            }
                        } else if let Some(target) = body_prev.upgrade() {
                            let handle = target.read(app).focus_handle().clone();
                            window.focus(&handle);
                            return true;
                        }
                    } else if let Some(target) = tags_next.upgrade() {
                        let handle = target.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return true;
                    }
                    false
                });
            });
            let view_for_tags = cx.entity().downgrade();
            let title_prev = title_field.downgrade();
            let body_next = body_area.downgrade();
            let view_for_submit = cx.entity().downgrade();
            tags_field.update(cx, |field, _cx| {
                field.on_tab(move |shift, window, app| {
                    let preview_only = view_for_tags
                        .upgrade()
                        .and_then(|v| v.read(app).notes_panel.editor.as_ref().map(|e| e.mode))
                        == Some(NoteEditorMode::Preview);
                    if shift || preview_only {
                        if let Some(target) = title_prev.upgrade() {
                            let handle = target.read(app).focus_handle().clone();
                            window.focus(&handle);
                            return true;
                        }
                    } else if let Some(target) = body_next.upgrade() {
                        let handle = target.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return true;
                    }
                    false
                });
                field.on_submit(move |text, _window, app| {
                    view_for_submit
                        .update(app, |this, cx| this.notes_commit_tag_text(&text, cx))
                        .unwrap_or(false)
                });
            });
            let tags_prev = tags_field.downgrade();
            body_area.update(cx, |area, _cx| {
                area.set_smart_markdown_enter(true);
                area.on_tab(move |shift, window, app| {
                    if shift && let Some(target) = tags_prev.upgrade() {
                        let handle = target.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return true;
                    }
                    false
                });
            });
        }
        // Editing any field clears its field-level validation state (only when text
        // actually changes, so calling `set_invalid(true)` does not clear itself).
        let mut last_title = title.to_owned();
        cx.observe(&title_field, move |this, field, cx| {
            let current = field.read(cx).text().to_owned();
            if current == last_title {
                return;
            }
            last_title = current;
            let Some(editor) = this.notes_panel.editor.as_mut() else {
                return;
            };
            if editor.title != field {
                return;
            }
            if editor.title_problem.is_some() {
                editor.title_problem = None;
                field.update(cx, |field, cx| field.set_invalid(false, cx));
                cx.notify();
            } else if editor.mode != NoteEditorMode::Edit {
                // Refresh live preview so duplicate leading `# H1` suppression updates immediately.
                cx.notify();
            }
        })
        .detach();
        let mut last_tags = String::new();
        cx.observe(&tags_field, move |this, field, cx| {
            let raw = field.read(cx).text().to_owned();
            if raw == last_tags {
                return;
            }
            let Some(editor) = this.notes_panel.editor.as_mut() else {
                return;
            };
            if editor.tags != field {
                return;
            }
            if raw.contains([',', '，']) {
                let mut parts: Vec<&str> = raw.split([',', '，']).collect();
                let trailing = parts.pop().unwrap_or_default();
                let locale = this.workspace.locale();
                let mut had_error = false;
                let mut remaining: Vec<&str> = Vec::new();
                for (idx, piece) in parts.iter().enumerate() {
                    let trimmed = piece.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Err(problem) = add_tag_chip(&mut editor.tag_chips, trimmed) {
                        editor.tags_problem = Some(copy::note_problem_text(&problem, locale));
                        had_error = true;
                        remaining.push(trimmed);
                        for rest in &parts[idx + 1..] {
                            let r = rest.trim();
                            if !r.is_empty() {
                                remaining.push(r);
                            }
                        }
                        let t = trailing.trim();
                        if !t.is_empty() {
                            remaining.push(t);
                        }
                        break;
                    }
                }
                let next_text = if had_error {
                    remaining.join(", ")
                } else {
                    editor.tags_problem = None;
                    trailing.to_owned()
                };
                last_tags = next_text.clone();
                field.update(cx, |f, cx| {
                    f.set_text(next_text, cx);
                    f.set_invalid(had_error, cx);
                });
                cx.notify();
            } else {
                last_tags = raw;
                if editor.tags_problem.is_some() {
                    editor.tags_problem = None;
                    field.update(cx, |f, cx| f.set_invalid(false, cx));
                }
                // Re-render live autocomplete suggestions as the user types.
                cx.notify();
            }
        })
        .detach();
        let mut last_body = body_area.read(cx).text().to_owned();
        cx.observe(&body_area, move |this, area, cx| {
            let current = area.read(cx).text().to_owned();
            if current == last_body {
                return;
            }
            last_body = current;
            let Some(editor) = this.notes_panel.editor.as_mut() else {
                return;
            };
            if editor.body != area {
                return;
            }
            if editor.body_problem.is_some() {
                editor.body_problem = None;
                area.update(cx, |a, cx| a.set_invalid(false, cx));
                cx.notify();
            } else if editor.mode != NoteEditorMode::Edit {
                // Refresh live preview when Split or Preview mode is active.
                cx.notify();
            }
        })
        .detach();
        // The baseline is what the fields hold, not the stored text: the body area
        // turns CRLF and CR into LF, and an untouched note must not look edited.
        let original = EditorSnapshot {
            title: title_field.read(cx).text().to_owned(),
            tags: initial_chips.clone(),
            scope: scope.clone(),
            body: body_area.read(cx).text().to_owned(),
        };
        self.notes_panel.pending_delete = None;
        self.markdown_selection.clear();
        self.notes_panel.editor = Some(NoteEditor {
            id,
            title: title_field,
            tag_chips: initial_chips,
            tags: tags_field,
            scope,
            body: body_area,
            mode: NoteEditorMode::Edit,
            monospace: false,
            preview_scroll: gpui::ScrollHandle::new(),
            problem: None,
            title_problem: None,
            tags_problem: None,
            body_problem: None,
            original,
            confirm_leave: None,
            fields_scroll: gpui::ScrollHandle::new(),
            fields_revealed: std::rc::Rc::new(std::cell::Cell::new(None)),
        });
        self.focus_note_title_pending = true;
        cx.notify();
    }

    /// Commits text typed into the tag input into removable tag chips (R6).
    ///
    /// Called from [`TextField::on_submit`] while the field itself is already mutably
    /// borrowed, so this inspects `raw` directly and defers any `set_invalid` update
    /// instead of re-entering the [`TextField`] entity synchronously.
    ///
    /// Returns `true` when the text was accepted so [`TextField`] clears itself.
    fn notes_commit_tag_text(&mut self, raw: &str, cx: &mut Context<Self>) -> bool {
        let locale = self.workspace.locale();
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return false;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let tags_entity = editor.tags.downgrade();
        for piece in parse_tags_input(trimmed) {
            if let Err(problem) = add_tag_chip(&mut editor.tag_chips, &piece) {
                editor.tags_problem = Some(copy::note_problem_text(&problem, locale));
                cx.defer(move |cx| {
                    if let Some(field) = tags_entity.upgrade() {
                        field.update(cx, |f, cx| f.set_invalid(true, cx));
                    }
                });
                cx.notify();
                return false;
            }
        }
        editor.tags_problem = None;
        cx.defer(move |cx| {
            if let Some(field) = tags_entity.upgrade() {
                field.update(cx, |f, cx| f.set_invalid(false, cx));
            }
        });
        cx.notify();
        true
    }

    /// Adds a suggested existing tag chip and clears any partial query in the tag input.
    fn notes_add_tag_suggestion(&mut self, tag: &str, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        let tags_entity = editor.tags.clone();
        match add_tag_chip(&mut editor.tag_chips, tag) {
            Ok(()) => {
                editor.tags_problem = None;
                tags_entity.update(cx, |f, cx| {
                    f.set_text(String::new(), cx);
                    f.set_invalid(false, cx);
                });
            }
            Err(problem) => {
                editor.tags_problem = Some(copy::note_problem_text(&problem, locale));
                tags_entity.update(cx, |f, cx| f.set_invalid(true, cx));
            }
        }
        cx.notify();
    }

    /// Removes one committed tag chip by index.
    fn notes_remove_tag_chip(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        if index < editor.tag_chips.len() {
            editor.tag_chips.remove(index);
            editor.tags_problem = None;
            let tags_entity = editor.tags.clone();
            tags_entity.update(cx, |f, cx| f.set_invalid(false, cx));
            cx.notify();
        }
    }

    /// Maps every [`NoteProblem`] variant to its offending editor field (`title`, `tags`,
    /// or `body`) with `set_invalid(true)` and localized inline copy (R6).
    fn apply_note_problem(&mut self, problem: &NoteProblem, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let text = copy::note_problem_text(problem, locale);
        let Some((title, tags, body)) = self.notes_panel.editor.as_mut().map(|editor| {
            editor.confirm_leave = None;
            editor.problem = None;
            editor.title_problem = None;
            editor.tags_problem = None;
            editor.body_problem = None;
            (
                editor.title.clone(),
                editor.tags.clone(),
                editor.body.clone(),
            )
        }) else {
            return;
        };
        title.update(cx, |field, cx| field.set_invalid(false, cx));
        tags.update(cx, |field, cx| field.set_invalid(false, cx));
        body.update(cx, |area, cx| area.set_invalid(false, cx));
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        match note_problem_field(problem) {
            NoteProblemField::Title => {
                editor.title_problem = Some(text);
                title.update(cx, |field, cx| field.set_invalid(true, cx));
            }
            NoteProblemField::Tags => {
                editor.tags_problem = Some(text);
                tags.update(cx, |field, cx| field.set_invalid(true, cx));
            }
            NoteProblemField::Body => {
                editor.body_problem = Some(text);
                body.update(cx, |area, cx| area.set_invalid(true, cx));
            }
            NoteProblemField::General => {
                editor.problem = Some(text);
            }
        }
    }

    /// Leaves the note editor for `to`. A draft with unsaved changes asks first:
    /// the way out waits behind "Discard" in an inline question (ADR-5).
    pub(super) fn notes_leave_editor(&mut self, to: LeaveEditor, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            self.notes_leave_editor_now(to, None, cx);
            return;
        };
        if editor.is_dirty(cx) {
            // The way out asked for first is the one that waits.
            if editor.confirm_leave.is_none() {
                editor.confirm_leave = Some(to);
            }
            cx.notify();
            return;
        }
        self.notes_leave_editor_now(to, None, cx);
    }

    /// "Discard" on the inline question: drops the draft and goes where was asked.
    pub(super) fn notes_discard_draft(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let to = self
            .notes_panel
            .editor
            .as_mut()
            .and_then(|editor| editor.confirm_leave.take());
        if let Some(to) = to {
            self.notes_leave_editor_now(to, window, cx);
        }
    }

    /// "Keep editing" on the inline question: the draft, its fields and the page
    /// stay as they are.
    pub(super) fn notes_keep_draft(&mut self, cx: &mut Context<Self>) -> bool {
        let kept = self
            .notes_panel
            .editor
            .as_mut()
            .and_then(|editor| editor.confirm_leave.take())
            .is_some();
        if kept {
            cx.notify();
        }
        kept
    }

    /// Escape on the note editor: a pending question is answered "Keep editing";
    /// otherwise the editor is left for the list, asking first when it has changes.
    pub(super) fn notes_escape_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_mut()
            && editor.confirm_leave.take().is_some()
        {
            cx.notify();
            return;
        }
        self.notes_leave_editor(LeaveEditor::ToList, cx);
    }

    /// Leaves the editor for `to` without asking, dropping the draft. `window` gives
    /// the keyboard to a session that is switched to, when there is one.
    fn notes_leave_editor_now(
        &mut self,
        to: LeaveEditor,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.notes_panel.editor = None;
        if self.picker_is_open(PickerKind::NotesEditorScope) {
            self.open_picker = None;
        }
        match to {
            LeaveEditor::ToList => {}
            LeaveEditor::CloseTool => {
                if self.tool == Some(Tool::Notes) {
                    self.tool = None;
                    self.remember_tool_focus_pending = false;
                    self.restore_focus_pending = true;
                }
                self.markdown_selection.clear();
                self.notes_panel.reset_transient();
            }
            LeaveEditor::CloseSidePanel => {
                if self.session_side_panel == Some(super::SessionSidePanel::Notes) {
                    self.session_side_panel = None;
                    // The terminal the panel stood beside takes the keyboard back.
                    self.pane_focus_pending = self.active;
                }
                self.markdown_selection.clear();
                self.notes_panel.reset_transient();
            }
            LeaveEditor::RevealNote(note) => {
                self.reveal_note(note, cx);
            }
            LeaveEditor::OpenList(entry) => {
                // The side panel is where the person was going: the dialog that only
                // came up to ask about the draft does not stay over it.
                if entry == NotesEntry::SidePanel {
                    self.notes_close_dialog_for_target();
                }
                self.open_notes_list_now(entry, cx);
            }
            LeaveEditor::NewNote => self.open_new_note_now(cx),
            LeaveEditor::OpenAi => self.open_ai_panel(cx),
            LeaveEditor::ActivateSession(id) => {
                // The session asked for is the target; the notes dialog does not
                // stay over it once the draft is discarded.
                if self.notes_close_dialog_for_target() {
                    self.notes_panel.reset_transient();
                }
                match window {
                    Some(window) => self.activate_in(id, window, cx),
                    None => self.activate(id, cx),
                }
            }
            LeaveEditor::Destination(destination) => {
                // "Discard" is a click, which always comes with its window; the
                // destination moves the keyboard with it.
                if let Some(window) = window {
                    self.select(destination, window, cx);
                }
            }
            LeaveEditor::PrefillAiNote {
                title,
                body,
                in_side_panel,
            } => {
                self.open_ai_reply_as_note_draft_now(title, body, in_side_panel, cx);
            }
        }
        cx.notify();
    }

    /// Closes the notes dialog under a way out that leads elsewhere (another session,
    /// the side panel), so the dialog does not stay over where the person went.
    /// Returns whether the dialog was open.
    fn notes_close_dialog_for_target(&mut self) -> bool {
        if self.tool != Some(Tool::Notes) {
            return false;
        }
        self.tool = None;
        self.remember_tool_focus_pending = false;
        self.restore_focus_pending = true;
        true
    }

    /// Closes the session's notes side panel, asking first when an edited draft
    /// would be lost.
    pub(super) fn notes_close_side_panel(&mut self, cx: &mut Context<Self>) {
        self.notes_leave_editor(LeaveEditor::CloseSidePanel, cx);
    }

    fn open_edit_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.notes.get(id).cloned() else {
            return;
        };
        let tags = format_tags_input(note.tags());
        self.start_note_editor(
            Some(id),
            note.scope().clone(),
            note.title(),
            &tags,
            note.body(),
            cx,
        );
    }

    fn save_note_editor(&mut self, cx: &mut Context<Self>) {
        let Some((id, title, tags, scope, body, title_field, tags_field, body_area)) =
            self.notes_panel.editor.as_mut().map(|editor| {
                editor.problem = None;
                editor.title_problem = None;
                editor.tags_problem = None;
                editor.body_problem = None;
                let mut raw_tags = editor.tag_chips.clone();
                raw_tags.extend(parse_tags_input(editor.tags.read(cx).text()));
                (
                    editor.id,
                    editor.title.read(cx).text().to_owned(),
                    raw_tags,
                    editor.scope.clone(),
                    editor.body.read(cx).text().to_owned(),
                    editor.title.clone(),
                    editor.tags.clone(),
                    editor.body.clone(),
                )
            })
        else {
            return;
        };
        title_field.update(cx, |field, cx| field.set_invalid(false, cx));
        tags_field.update(cx, |field, cx| field.set_invalid(false, cx));
        body_area.update(cx, |area, cx| area.set_invalid(false, cx));
        let locale = self.workspace.locale();

        let result = match id {
            Some(existing) => self
                .notes
                .update(existing, title, tags, scope, body)
                .map(|()| existing),
            None => self.notes.create(title, tags, scope, body),
        };
        match result {
            Ok(saved_id) => {
                self.note_data_changed(cx);
                // In the side panel a saved note opens on its own page, from which the
                // list is one step back (ADR-3).
                if self.notes_side_panel_drawn() {
                    self.notes_panel.side_detail = Some(saved_id);
                }
                self.notes_panel.editor = None;
                self.notes_panel.selected = Some(saved_id);
                self.toast(
                    Tone::Positive,
                    copy::notes_for(locale).toast_saved,
                    None,
                    cx,
                );
            }
            Err(NoteSaveError::Problem(problem)) => {
                self.apply_note_problem(&problem, cx);
            }
            Err(error @ NoteSaveError::Write(_)) => {
                if let Some(editor) = self.notes_panel.editor.as_mut() {
                    editor.problem = Some(error.text(locale));
                }
            }
        }
        cx.notify();
    }

    /// Toggles a note's pinned state and persists it atomically (R6).
    pub(super) fn toggle_note_pinned(&mut self, id: NoteId, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        match self.notes.toggle_pinned(id) {
            Ok(pinned) => {
                self.note_data_changed(cx);
                let msg = if pinned {
                    strings.toast_pinned
                } else {
                    strings.toast_unpinned
                };
                self.toast(Tone::Positive, msg, None, cx);
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Atomically toggles a rendered `- [ ]` / `- [x]` checkbox on `line_index` (R6).
    ///
    /// Disk write failures leave in-memory state rolled back and display a clear error toast.
    pub(super) fn toggle_note_task(
        &mut self,
        id: NoteId,
        line_index: usize,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        match self.notes.toggle_task_line(id, line_index) {
            Ok(true) => {
                self.note_data_changed(cx);
            }
            Ok(false) => {}
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Creates a duplicate copy of an existing note and selects it (R6).
    pub(super) fn duplicate_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.notes.get(id).cloned() else {
            return;
        };
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let raw_title = copy::fill(strings.duplicate_title, &[("title", note.title())]);
        let title: String = raw_title.chars().take(MAX_NOTE_TITLE_CHARS).collect();
        match self.notes.create(
            title,
            note.tags().to_vec(),
            note.scope().clone(),
            note.body().to_owned(),
        ) {
            Ok(new_id) => {
                self.note_data_changed(cx);
                self.notes_panel.selected = Some(new_id);
                self.notes_panel.pending_delete = None;
                self.toast(Tone::Positive, strings.toast_duplicated, None, cx);
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Copies the complete Markdown document for `id` with transient checkmark feedback (R6).
    pub(super) fn copy_note_markdown(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.notes.get(id) else {
            return;
        };
        let markdown = format_note_markdown(note);
        self.copy_text_with_feedback(markdown, SharedString::from("notes.detail.copy_md"), cx);
    }

    /// Resets every checked Markdown task checkbox in note `id` back to unchecked.
    pub(super) fn reset_note_tasks(&mut self, id: NoteId, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        match self.notes.reset_tasks(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::notes_for(self.workspace.locale()).toast_checklist_reset,
                    None,
                    cx,
                );
                cx.notify();
            }
            Ok(false) => {}
            Err(error) => {
                self.toast(Tone::Danger, error.text(self.workspace.locale()), None, cx);
                cx.notify();
            }
        }
    }

    /// Prompts for a `.md` file and opens its parsed contents in the Note Editor.
    pub(super) fn import_note_markdown(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let _ = view.import_note_from_path(&path, cx);
            });
        })
        .detach();
    }

    /// Reads a Markdown file at `path`, parses optional frontmatter/heading metadata,
    /// and opens the Note Editor ready for review and saving.
    pub(super) fn import_note_from_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let raw = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                let reason = error.to_string();
                let msg = copy::fill(strings.import_failed, &[("reason", reason.as_str())]);
                self.toast(Tone::Danger, msg.clone(), None, cx);
                cx.notify();
                return Err(msg);
            }
        };
        let fallback_title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported note");
        let (title, tags, body) = parse_imported_markdown(fallback_title, &raw);
        let tags_text = format_tags_input(&tags);
        let scope = self.default_scope_for_active_session();
        self.start_note_editor(None, scope, &title, &tags_text, &body, cx);
        Ok(())
    }

    /// Prompts for a destination path and exports `id` as a `.md` file (R6).
    pub(super) fn export_note_markdown(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.notes.get(id).cloned() else {
            return;
        };
        let directory = shellune_storage::home_directory().unwrap_or_else(|| PathBuf::from("."));
        let name = default_note_export_name(note.title());
        let answer = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |this, cx| {
            let chosen = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            if let Some(path) = chosen {
                let _ = this.update(cx, |view, cx| {
                    let _ = view.export_note_to_path(id, &path, cx);
                });
            }
        })
        .detach();
    }

    /// Writes note `id` as Markdown to `path` and toasts the outcome (R6).
    pub(super) fn export_note_to_path(
        &mut self,
        id: NoteId,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let Some(note) = self.notes.get(id) else {
            let text = copy::note_problem_text(&NoteProblem::Unknown { id }, locale);
            self.toast(Tone::Danger, text.clone(), None, cx);
            cx.notify();
            return Err(text);
        };
        let content = format_note_markdown(note);
        match std::fs::write(path, content) {
            Ok(()) => {
                let file = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| path.display().to_string());
                self.toast(
                    Tone::Positive,
                    copy::fill(strings.toast_exported, &[("file", file.as_str())]),
                    None,
                    cx,
                );
                cx.notify();
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                let text = copy::fill(strings.export_failed, &[("reason", reason.as_str())]);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                Err(text)
            }
        }
    }

    /// Updates the device-local Runbook notes sort order and persists preferences (R6).
    pub(super) fn set_notes_sort(&mut self, sort: NotesSort, cx: &mut Context<Self>) {
        if self.notes_panel.sort == sort {
            return;
        }
        self.notes_panel.sort = sort;
        let _ = self.persist_preferences();
        self.ensure_selected_note();
        cx.notify();
    }

    /// Routes any code-block Insert or Run (from Notes OR AI replies) through the
    /// `{{var}}` / `{{var:default}}` parameter-fill dialog when placeholders are present.
    pub(crate) fn stage_terminal_command_or_template(
        &mut self,
        code: &str,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        self.handle_note_code_command(code.to_owned(), execute, always_confirm, cx);
    }

    /// Resolves built-in non-secret session/host variable values for runbook parameter prefill.
    fn builtin_session_template_var(&self, name: &str, cx: &App) -> Option<String> {
        let (host_id, _) = self.active_session_host_and_group();
        let record = host_id.and_then(|id| self.book.connection(id));
        match name.to_ascii_lowercase().as_str() {
            "host" | "host_name" => record.map(|r| r.name().to_owned()),
            "address" | "host_address" => record.map(|r| match r {
                shellune_core::ConnectionRecord::Ssh(h) => h.address().to_owned(),
                shellune_core::ConnectionRecord::Rdp(h) => h.address().to_owned(),
                shellune_core::ConnectionRecord::Vnc(h) => h.address().to_owned(),
                shellune_core::ConnectionRecord::Telnet(h) => h.address().to_owned(),
                shellune_core::ConnectionRecord::Serial(h) => h.device().to_owned(),
            }),
            "port" | "host_port" => record.and_then(|r| match r {
                shellune_core::ConnectionRecord::Ssh(h) => Some(h.port().get().to_string()),
                shellune_core::ConnectionRecord::Rdp(h) => Some(h.port().get().to_string()),
                shellune_core::ConnectionRecord::Vnc(h) => Some(h.port().get().to_string()),
                shellune_core::ConnectionRecord::Telnet(h) => Some(h.port().get().to_string()),
                shellune_core::ConnectionRecord::Serial(_) => None,
            }),
            "cwd" | "session_cwd" => self.active_pane().and_then(|p| p.read(cx).directory()),
            _ => None,
        }
    }

    /// Handles a code-block Insert or Run click inside a Runbook note or AI reply (R6).
    ///
    /// When the code contains `{{var}}` or `{{var:default}}` placeholders, opens the
    /// parameter-fill dialog with live substituted preview first (pre-filling remembered
    /// session values, built-in host/session vars, and inline defaults); confirming hands
    /// the resolved command to [`Self::stage_terminal_command`].
    fn handle_note_code_command(
        &mut self,
        code: String,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        let specs = extract_template_var_specs(&code);
        if specs.is_empty() {
            self.stage_terminal_command(&code, execute, always_confirm, cx);
            return;
        }
        let vars: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let mut prefilled_from_session = Vec::with_capacity(specs.len());
        let fields: Vec<gpui::Entity<TextField>> = specs
            .iter()
            .map(|spec| {
                let placeholder =
                    copy::fill(strings.template_var_placeholder, &[("var", &spec.name)]);
                let initial = if let Some(remembered) =
                    self.notes_panel.session_vars.get(&spec.name)
                {
                    prefilled_from_session.push(true);
                    Some(remembered.clone())
                } else if let Some(builtin) = self.builtin_session_template_var(&spec.name, cx) {
                    prefilled_from_session.push(true);
                    Some(builtin)
                } else if let Some(default) = spec.default.clone().filter(|d| !d.is_empty()) {
                    prefilled_from_session.push(false);
                    Some(default)
                } else {
                    prefilled_from_session.push(false);
                    None
                };
                match initial {
                    Some(val) => cx.new(|cx| TextField::with_text(placeholder, val, cx)),
                    None => cx.new(|cx| TextField::new(placeholder, cx)),
                }
            })
            .collect();
        TextField::wire_tab_ring(&fields, cx);
        let len = fields.len();
        for (idx, field) in fields.iter().enumerate() {
            let next_field = (idx + 1 < len).then(|| fields[idx + 1].downgrade());
            let view = cx.entity().downgrade();
            field.update(cx, |f, _cx| {
                f.on_submit(move |_text, window, app| {
                    if let Some(next) = next_field.as_ref().and_then(|w| w.upgrade()) {
                        let handle = next.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return false;
                    }
                    let view = view.clone();
                    app.defer(move |app| {
                        let _ = view.update(app, |this, cx| {
                            this.confirm_note_template_fill(cx);
                        });
                    });
                    false
                });
            });
            cx.observe(field, |this, field, cx| {
                if let Some(dialog) = this.notes_panel.template_fill.as_mut() {
                    if !field.read(cx).text().trim().is_empty() {
                        field.update(cx, |f, cx| f.set_invalid(false, cx));
                    }
                    if dialog
                        .fields
                        .iter()
                        .all(|f| !f.read(cx).text().trim().is_empty())
                    {
                        dialog.missing_values = false;
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        self.markdown_selection.clear();
        self.notes_panel.template_fill = Some(NoteTemplateFill {
            template: code,
            vars,
            specs,
            prefilled_from_session,
            fields,
            execute,
            always_confirm,
            missing_values: false,
            focus_pending: true,
        });
        cx.notify();
    }

    /// Substitutes filled parameter values literally and forwards the resolved command to
    /// [`Self::stage_terminal_command`] (preserving terminal confirmation rules, R6).
    fn confirm_note_template_fill(&mut self, cx: &mut Context<Self>) {
        let Some((template, values, execute, always_confirm)) =
            self.notes_panel.template_fill.as_mut().and_then(|dialog| {
                let mut missing = false;
                let mut map = HashMap::with_capacity(dialog.vars.len());
                for (var, field) in dialog.vars.iter().zip(dialog.fields.iter()) {
                    let val = field.read(cx).text().to_owned();
                    if val.trim().is_empty() {
                        missing = true;
                        field.update(cx, |f, cx| f.set_invalid(true, cx));
                    } else {
                        field.update(cx, |f, cx| f.set_invalid(false, cx));
                        map.insert(var.clone(), val);
                    }
                }
                if missing {
                    dialog.missing_values = true;
                    None
                } else {
                    Some((
                        dialog.template.clone(),
                        map,
                        dialog.execute,
                        dialog.always_confirm,
                    ))
                }
            })
        else {
            cx.notify();
            return;
        };
        // Remember confirmed variable values in this session for multi-step runbooks.
        for (k, v) in &values {
            self.notes_panel.session_vars.insert(k.clone(), v.clone());
        }
        let resolved = substitute_template_vars(&template, &values);
        self.notes_panel.template_fill = None;
        self.stage_terminal_command(&resolved, execute, always_confirm, cx);
        cx.notify();
    }

    /// Builds Markdown options for the Runbook notes reader: interactive task checkbox
    /// toggle + `{{var}}` template interception on code-block Insert/Run (R6).
    fn notes_reader_markdown_options(&self, id: NoteId, cx: &mut Context<Self>) -> MarkdownOptions {
        let live_terminal = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live());
        let view_for_actions = cx.entity().downgrade();
        let view_for_tasks = cx.entity().downgrade();
        self.markdown_options("notes", cx)
            .with_actions(CodeActions {
                live_terminal,
                allow_save_snippet: false,
                allow_save_note: false,
                on_action: Rc::new(move |action, block, _window, cx| {
                    let code = block.code.clone();
                    let copy_key = SharedString::from(format!("notes.code.copy.{}", block.index));
                    let _ = view_for_actions.update(cx, |view, cx| match action {
                        CodeAction::Copy => view.copy_text_with_feedback(code, copy_key, cx),
                        CodeAction::Insert => {
                            view.handle_note_code_command(code, false, false, cx);
                        }
                        CodeAction::Run => {
                            view.handle_note_code_command(code, true, true, cx);
                        }
                        CodeAction::SaveSnippet => view.open_snippet_editor_prefilled(&code, cx),
                        CodeAction::SaveNote => {
                            view.open_note_draft_from_terminal_selection(code, cx);
                        }
                    });
                }),
            })
            .with_on_toggle_task(Rc::new(move |line_index, _window, cx| {
                let _ = view_for_tasks.update(cx, |view, cx| {
                    view.toggle_note_task(id, line_index, cx);
                });
            }))
    }

    /// Renders the `{{var}}` parameter-fill modal overlay above Notes modal / side panel (R6).
    pub(super) fn notes_template_fill_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self.notes_panel.template_fill.as_ref()?;
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let title = if dialog.execute {
            strings.template_title_run
        } else {
            strings.template_title_insert
        };
        let confirm_label = if dialog.execute {
            strings.template_confirm_run
        } else {
            strings.template_confirm_insert
        };

        let mut values = HashMap::with_capacity(dialog.vars.len());
        for (var, field) in dialog.vars.iter().zip(dialog.fields.iter()) {
            let val = field.read(cx).text();
            if !val.is_empty() {
                values.insert(var.clone(), val.to_owned());
            }
        }
        let preview = substitute_template_vars(&dialog.template, &values);

        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.notes_panel.template_fill = None;
            cx.notify();
        };
        let (header, subtitle) = self.modal_header(
            Some(Icon::Terminal),
            title.to_owned(),
            Some(strings.template_subtitle.to_owned()),
            "notes.template_fill.close",
            cx,
            close,
        );

        let mut fields_col = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
        for (idx, (var, field)) in dialog.vars.iter().zip(dialog.fields.iter()).enumerate() {
            let label = format!("{{{{{var}}}}}");
            let hint: Option<String> = if dialog
                .prefilled_from_session
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                Some(strings.template_prefilled_hint.to_owned())
            } else {
                dialog
                    .specs
                    .get(idx)
                    .and_then(|s| s.default.as_deref())
                    .filter(|d| !d.is_empty())
                    .map(|d| copy::fill(strings.template_default_hint, &[("value", d)]))
            };
            fields_col = fields_col.child(
                components::field_row(label, metrics).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .debug_selector(move || format!("notes.template_fill.field.{idx}"))
                        .child(field.clone())
                        .when_some(hint, |col, text| {
                            col.child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(text)),
                            )
                        }),
                ),
            );
        }

        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::LOOSE))
            .gap(metrics.scale(spacing::SNUG))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let mods = &event.keystroke.modifiers;
                if event.keystroke.key.as_str() == "enter"
                    && mods.number_of_modifiers() == 1
                    && mods.secondary()
                {
                    cx.stop_propagation();
                    this.confirm_note_template_fill(cx);
                }
            }))
            .child(fields_col)
            .when(dialog.missing_values, |col| {
                col.child(
                    div()
                        .debug_selector(|| "notes.template_fill.problem".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .child(strings.template_missing_problem),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(strings.template_preview),
                    )
                    .child(
                        div()
                            .id("notes.template_fill.preview")
                            .debug_selector(|| "notes.template_fill.preview".to_owned())
                            .w_full()
                            .min_w_0()
                            .max_h(metrics.scale(TEMPLATE_PREVIEW_MAX_HEIGHT))
                            .overflow_x_scroll()
                            .overflow_y_scroll()
                            .p(metrics.scale(spacing::TIGHT))
                            .rounded(px(radius::MEDIUM))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .bg(theme::swatch(palette::CANVAS))
                            .font_family(monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .whitespace_nowrap()
                            .child(SharedString::from(preview)),
                    ),
            )
            .into_any_element();

        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(
                components::button(strings.cancel, Variant::Ghost, metrics)
                    .id("notes.template_fill.cancel")
                    .debug_selector(|| "notes.template_fill.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_panel.template_fill = None;
                        cx.notify();
                    })),
            )
            .child(
                components::button(confirm_label, Variant::Primary, metrics)
                    .id("notes.template_fill.confirm")
                    .debug_selector(|| "notes.template_fill.confirm".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.confirm_note_template_fill(cx);
                    })),
            );

        let dismiss = cx.listener(move |this, _event, _window, cx| close(this, cx));
        Some(self.modal_with(
            window,
            "notes.template_fill",
            TEMPLATE_FILL_MODAL_WIDTH,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour {
                dismiss: Some(Box::new(dismiss)),
                ..ModalBehaviour::default()
            },
        ))
    }

    fn delete_note_confirmed(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.notes.remove(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.notes_panel.pending_delete = None;
                if self.notes_panel.side_detail == Some(id) {
                    self.notes_panel.side_detail = None;
                }
                if self.notes_panel.selected == Some(id) {
                    self.notes_panel.selected = None;
                    self.ensure_selected_note();
                }
                self.toast(
                    Tone::Positive,
                    copy::notes_for(locale).toast_deleted,
                    None,
                    cx,
                );
            }
            Ok(false) => {
                self.notes_panel.pending_delete = None;
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    fn rebind_note_scope(&mut self, id: NoteId, scope: NoteScope, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.notes.rebind_scope(id, scope) {
            Ok(()) => {
                self.note_data_changed(cx);
                self.toast(
                    Tone::Positive,
                    copy::notes_for(locale).toast_rebound,
                    None,
                    cx,
                );
            }
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    fn all_group_paths(&self) -> Vec<GroupPath> {
        crate::app::hosts::drawn_paths(&self.book, &self.groups)
    }

    fn note_is_dangling(&self, note: &Note) -> bool {
        let groups = self.all_group_paths();
        note.is_dangling(
            |host_id| self.book.connection(host_id).is_some(),
            |group_path| groups.contains(group_path),
        )
    }

    pub(super) fn scope_badge_label(&self, scope: &NoteScope) -> (String, Tone) {
        let strings = copy::notes_for(self.workspace.locale());
        match scope {
            NoteScope::Global => (strings.scope_global.to_owned(), Tone::Neutral),
            NoteScope::Host { host_id } => match self.book.connection(*host_id) {
                Some(record) => (
                    format!("{}: {}", strings.scope_host, record.name()),
                    Tone::Info,
                ),
                None => (strings.dangling_host.to_owned(), Tone::Warning),
            },
            NoteScope::Group { group_path } => {
                if self.all_group_paths().contains(group_path) {
                    (
                        format!("{}: {}", strings.scope_group, group_path.to_canonical()),
                        Tone::Accent,
                    )
                } else {
                    (
                        format!("{} ({})", strings.dangling_group, group_path.to_canonical()),
                        Tone::Warning,
                    )
                }
            }
        }
    }

    fn filtered_notes(&self) -> Vec<&Note> {
        let (session_host, session_group) = self.active_session_host_and_group();
        let is_session = matches!(self.notes_panel.scope_filter, NotesFilter::Session);
        let base: Vec<&Note> = match &self.notes_panel.scope_filter {
            NotesFilter::Session => self
                .notes
                .book()
                .for_session(session_host, session_group.as_ref()),
            NotesFilter::All => self.notes.notes().iter().collect(),
            NotesFilter::Global => self
                .notes
                .notes()
                .iter()
                .filter(|note| note.scope().is_global())
                .collect(),
            NotesFilter::Host(host_id) => self
                .notes
                .notes()
                .iter()
                .filter(|note| note.scope().host_id() == Some(*host_id))
                .collect(),
            NotesFilter::Group(group_path) => self
                .notes
                .notes()
                .iter()
                .filter(|note| note.scope().group_path() == Some(group_path))
                .collect(),
            NotesFilter::Dangling => self
                .notes
                .notes()
                .iter()
                .filter(|note| self.note_is_dangling(note))
                .collect(),
        };
        let query = self.notes_panel.query.as_str();
        let query_lower = query.trim().to_lowercase();
        let tag = self.notes_panel.tag_filter.as_deref();
        let mut out: Vec<&Note> = base
            .into_iter()
            .filter(|note| {
                note.matches_query(query)
                    || (!query_lower.is_empty()
                        && note
                            .scope()
                            .host_id()
                            .and_then(|hid| self.book.connection(hid))
                            .is_some_and(|rec| {
                                rec.name().to_lowercase().contains(&query_lower)
                                    || match rec {
                                        shellune_core::ConnectionRecord::Ssh(h) => {
                                            h.address().to_lowercase().contains(&query_lower)
                                        }
                                        shellune_core::ConnectionRecord::Rdp(h) => {
                                            h.address().to_lowercase().contains(&query_lower)
                                        }
                                        shellune_core::ConnectionRecord::Vnc(h) => {
                                            h.address().to_lowercase().contains(&query_lower)
                                        }
                                        shellune_core::ConnectionRecord::Telnet(h) => {
                                            h.address().to_lowercase().contains(&query_lower)
                                        }
                                        shellune_core::ConnectionRecord::Serial(h) => {
                                            h.device().to_lowercase().contains(&query_lower)
                                        }
                                    }
                            }))
            })
            .filter(|note| tag.is_none_or(|t| note.has_tag(t)))
            .collect();
        let sort = self.notes_panel.sort;
        let session_rank = |note: &Note| -> u8 {
            if !is_session {
                return 0;
            }
            match note.scope() {
                NoteScope::Host { host_id } if session_host == Some(*host_id) => 0,
                NoteScope::Group { group_path }
                    if session_group
                        .as_ref()
                        .is_some_and(|g| g.starts_with(group_path)) =>
                {
                    1
                }
                NoteScope::Global => 2,
                _ => 3,
            }
        };
        out.sort_by(|a, b| {
            // Pinned notes always precede unpinned notes; within each tier preserve
            // session scope priority when viewing `This session`, then apply `NotesSort`.
            let pin_cmp = (!a.pinned()).cmp(&(!b.pinned()));
            let scope_cmp = session_rank(a).cmp(&session_rank(b));
            let order_cmp = match sort {
                NotesSort::Updated => Reverse(a.updated_unix())
                    .cmp(&Reverse(b.updated_unix()))
                    .then_with(|| a.title().to_lowercase().cmp(&b.title().to_lowercase())),
                NotesSort::Title => a
                    .title()
                    .to_lowercase()
                    .cmp(&b.title().to_lowercase())
                    .then_with(|| Reverse(a.updated_unix()).cmp(&Reverse(b.updated_unix()))),
            };
            pin_cmp
                .then(scope_cmp)
                .then(order_cmp)
                .then_with(|| a.id().to_string().cmp(&b.id().to_string()))
        });
        out
    }

    pub(super) fn ensure_selected_note(&mut self) {
        let visible_ids: Vec<NoteId> = self.filtered_notes().iter().map(|n| n.id()).collect();
        if let Some(selected) = self.notes_panel.selected
            && visible_ids.contains(&selected)
        {
            return;
        }
        self.notes_panel.selected = visible_ids.first().copied();
    }

    fn all_note_tags(&self) -> Vec<String> {
        let mut tags = BTreeSet::new();
        for note in self.notes.notes() {
            for tag in note.tags() {
                tags.insert(tag.clone());
            }
        }
        tags.into_iter().collect()
    }

    /// Renders the standalone Runbook notes modal tool (`Tool::Notes`).
    ///
    /// A dialog wide enough shows the list and the open note side by side; a narrow
    /// one (a small window, large text) stacks them (ADR-5).
    pub(super) fn notes_tool(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        close: fn(&mut Self, &mut Context<Self>),
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        // Closing with an edited draft asks first, whichever way the dialog is closed.
        let guarded = move |this: &mut Self, cx: &mut Context<Self>| {
            if this.notes_panel.editor.is_some() {
                this.notes_leave_editor(LeaveEditor::CloseTool, cx);
            } else {
                close(this, cx);
            }
        };
        // While a note is edited the dialog's height goes to the body; the line about
        // what notes are is for the list.
        let editing = self.notes_panel.editor.as_ref();
        let modal_title = match editing {
            Some(editor) if editor.id.is_none() => strings.new_note.to_owned(),
            Some(_) => strings.edit_note.to_owned(),
            None => strings.title.to_owned(),
        };
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::File),
            modal_title,
            editing.is_none().then(|| strings.subtitle.to_owned()),
            None,
            "notes.close",
            cx,
            guarded,
        );
        let split_height = self.notes_split_height(window);
        let editor_split_available = self.notes_editor_split_available(window);
        let content = self.notes_body(
            false,
            split_height,
            Some(self.notes_editor_height(window)),
            editor_split_available,
            cx,
        );
        // Save and Cancel, and the question before a draft is dropped, stay at the
        // dialog's foot outside anything that scrolls.
        let footer = editing.map(|editor| {
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::LOOSE))
                .py(metrics.scale(spacing::SNUG))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER))
                .child(self.notes_editor_footer(editor, cx))
        });
        let dismiss = cx.listener(move |this, _event, _window, cx| guarded(this, cx));
        self.modal_with(
            window,
            "tool.notes",
            NOTES_MODAL_WIDTH,
            ModalContent {
                header,
                subtitle,
                // A flex column, not a block: while the dialog body measured a block
                // here, taffy 0.9 laid the page out at no definite width, so the
                // search row and the filters, `w_full` against nothing, kept their
                // content width. When that page came out exactly as wide as the
                // dialog (a note with a long line, as a dangling one has), the later
                // real layout matched that cached result and kept it. A flex column
                // only measures its children, so the page is laid out at its width.
                body: div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .pb(metrics.scale(if editing.is_some() {
                        spacing::TIGHT
                    } else {
                        spacing::LOOSE
                    }))
                    .when(editing.is_some(), |body| {
                        body.pt(metrics.scale(spacing::TIGHT))
                    })
                    .child(content)
                    .into_any_element(),
                footer,
            },
            ModalBehaviour {
                dismiss: Some(Box::new(dismiss)),
                ..ModalBehaviour::default()
            },
        )
    }

    /// The height of the list and detail columns when the notes dialog has room for
    /// both side by side, or `None` when they stack.
    fn notes_split_height(&self, window: &Window) -> Option<Pixels> {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        // The dialog's width as `modal_with` sizes it, less the body's padding.
        let margin = metrics.scale(spacing::LOOSE).min(px(spacing::BASE));
        let dialog = metrics
            .scale(NOTES_MODAL_WIDTH)
            .min(viewport.width - margin * 2.0);
        let inner = dialog - metrics.scale(spacing::LOOSE) * 2.0;
        let needed = metrics.scale(NOTES_LIST_WIDTH + NOTES_DETAIL_MIN_WIDTH + spacing::SNUG);
        (inner >= needed).then(|| {
            metrics.scale(NOTES_SPLIT_HEIGHT).min(
                (viewport.height - metrics.scale(NOTES_SPLIT_CHROME))
                    .max(metrics.scale(NOTES_SPLIT_MIN_HEIGHT)),
            )
        })
    }

    /// Whether the standalone notes modal is wide enough for side-by-side editor Split
    /// mode (editor + live Markdown preview). Narrow 720×480 windows return `false` so
    /// the editor auto-falls back to single-pane Edit / Preview switching (R6).
    fn notes_editor_split_available(&self, window: &Window) -> bool {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let margin = metrics.scale(spacing::LOOSE).min(px(spacing::BASE));
        let dialog = metrics
            .scale(NOTES_MODAL_WIDTH)
            .min(viewport.width - margin * 2.0);
        let inner = dialog - metrics.scale(spacing::LOOSE) * 2.0;
        inner >= metrics.scale(NOTE_EDITOR_SPLIT_MIN_WIDTH)
    }

    /// The height of the note editor in the notes dialog: what the window leaves
    /// under the dialog's header and above its footer, within a comfortable range.
    /// Below the least the dialog's body scrolls and the footer stays.
    fn notes_editor_height(&self, window: &Window) -> Pixels {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        (viewport.height - metrics.scale(NOTES_EDITOR_CHROME))
            .min(metrics.scale(NOTES_EDITOR_HEIGHT))
            .max(metrics.scale(NOTES_EDITOR_MIN_HEIGHT))
    }

    /// Renders the full-screen Runbook notes workspace (`Destination::Notes`) (R1, R5).
    ///
    /// Delegates to the shared Notes body and editor footer while offering a header
    /// Dock-to-Side-Panel button whenever an active terminal session exists.
    pub(super) fn notes_fullscreen_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let shared = copy::shared_for(locale);
        let can_dock = self.can_dock_to_side_panel();
        let editing = self.notes_panel.editor.as_ref();
        let heading = match editing {
            Some(editor) if editor.id.is_none() => strings.new_note,
            Some(_) => strings.edit_note,
            None => strings.title,
        };
        let dock_button = components::icon_only_button_with_state(
            Icon::Sidebar,
            if can_dock {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            },
            metrics,
        )
        .flex_none()
        .id("notes.fullscreen.dock")
        .debug_selector(|| "notes.fullscreen.dock".to_owned())
        .tooltip(components::tooltip(if can_dock {
            shared.dock_side_panel
        } else {
            shared.dock_no_terminal
        }))
        .when(can_dock, |btn| {
            btn.on_click(cx.listener(|this, _event, window, cx| {
                this.dock_fullscreen_to_side_panel(super::SessionSidePanel::Notes, window, cx);
            }))
        });

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::SNUG))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "notes.fullscreen.header".to_owned())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(icons::icon(
                        Icon::File,
                        metrics.icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.title_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(heading),
                    ),
            )
            .child(dock_button);

        let split_height = self.notes_split_height(window);
        let editor_split_available = self.notes_editor_split_available(window);
        let stacked_or_editing = split_height.is_none() || editing.is_some();
        let content = self.notes_body(
            false,
            split_height,
            Some(self.notes_editor_height(window)),
            editor_split_available,
            cx,
        );

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "notes.fullscreen".to_owned())
            .child(header)
            .child(
                div()
                    .id("notes.fullscreen.body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(stacked_or_editing, |body| body.overflow_y_scroll())
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::SNUG))
                    .child(content),
            )
            .when_some(editing, |page, editor| {
                page.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::LOOSE))
                        .py(metrics.scale(spacing::SNUG))
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .child(self.notes_editor_footer(editor, cx)),
                )
            })
    }

    /// Renders the Runbook notes session right-side docked panel (`SessionSidePanel::Notes`).
    pub(super) fn notes_side_panel(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let header = self.side_panel_header(super::SessionSidePanel::Notes, cx);

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "notes.side_panel".to_owned())
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .px(metrics.scale(spacing::SNUG))
                    .py(metrics.scale(spacing::TIGHT))
                    .child(self.notes_body(true, None, None, false, cx)),
            )
    }

    /// The notes page: banners, the search and the filters, then the list and the
    /// open note - beside each other at `split` height, or stacked - or the editor.
    fn notes_body(
        &self,
        in_side_panel: bool,
        split: Option<Pixels>,
        editor_height: Option<Pixels>,
        editor_split_available: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());

        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .when(in_side_panel, |d| d.h_full().min_h_0());

        // Read error banner (corrupt / higher version / secret-key file preserved untouched, R4).
        if let Some(problem) = self.notes.read_problem() {
            root = root.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "notes.read_error".to_owned())
                    .flex_col()
                    .items_start()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(metrics.label_size())
                            .child(strings.read_error_title),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(problem.to_owned())),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.read_error_hint),
                    ),
            );
        }

        // Write error banner if the most recent save failed.
        if let Some(problem) = self.notes.write_problem() {
            root = root.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "notes.write_error".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(problem.to_owned())),
                    ),
            );
        }

        // If editor is open, draw editor view.
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            let split_available = !in_side_panel && editor_split_available;
            return root.child(self.notes_editor_view(editor, editor_height, split_available, cx));
        }

        // Up and Down walk the list whether the search or the list has the keyboard;
        // Enter opens the selected note in the side panel, and Cmd/Ctrl+F focuses search.
        if let Some(focus) = self.notes_panel.focus.as_ref() {
            root = root.track_focus(focus).on_key_down(cx.listener(
                move |this, event: &KeyDownEvent, window, cx| {
                    this.notes_list_key(event, in_side_panel, window, cx);
                },
            ));
        }

        // The side panel is one column: the open note has the panel to itself, with
        // the way back to the list at its top (ADR-3).
        if in_side_panel
            && let Some(note) = self
                .notes_panel
                .side_detail
                .and_then(|id| self.notes.get(id))
        {
            return root.child(self.note_detail_view(note, NotesFit::SidePanel, cx));
        }

        let visible = self.filtered_notes();

        // Toolbar: Search + New note button.
        let mut toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0();
        if let Some(search) = self.notes_panel.search.as_ref() {
            toolbar = toolbar.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "notes.search".to_owned())
                    .child(search.clone()),
            );
        }
        let library_empty = self.notes.notes().is_empty();
        let new_button_variant = if library_empty {
            Variant::Secondary
        } else {
            Variant::Primary
        };
        toolbar = toolbar.child(
            components::compact_button_with_state(
                "",
                new_button_variant,
                if self.notes.can_write() {
                    ControlState::Resting
                } else {
                    ControlState::Disabled
                },
                metrics,
            )
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .id("notes.new")
            .debug_selector(|| "notes.new".to_owned())
            .child(icons::icon(
                Icon::Plus,
                metrics.small_icon_size(),
                if library_empty {
                    theme::swatch(palette::TEXT_PRIMARY)
                } else {
                    theme::swatch(palette::ON_ACCENT)
                },
            ))
            .child(strings.new_note)
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes_start_new(cx);
            })),
        );
        let filters = if in_side_panel {
            self.notes_side_filter_bar(cx)
        } else {
            self.notes_filter_bar(cx)
        };
        root = root.child(toolbar).child(filters);

        if visible.is_empty() {
            return root.child(self.notes_empty_state(cx));
        }
        let fit = match (split, in_side_panel) {
            (Some(_), _) => NotesFit::Columns,
            (None, true) => NotesFit::SidePanel,
            (None, false) => NotesFit::Stacked,
        };
        let list = self.notes_list(&visible, fit, cx);
        if fit == NotesFit::SidePanel {
            return root.child(list);
        }
        // Resolved strictly against the visible notes.
        let detail = self
            .active_note_in(&visible)
            .map(|note| self.note_detail_view(note, fit, cx));
        match split {
            Some(height) => root.child(
                div()
                    .debug_selector(|| "notes.split".to_owned())
                    .flex()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .h(height)
                    .gap(metrics.scale(spacing::SNUG))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(metrics.scale(NOTES_LIST_WIDTH))
                            .h_full()
                            .min_h_0()
                            .child(list),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .min_h_0()
                            .children(detail),
                    ),
            ),
            None => root.child(list).children(detail),
        }
    }

    /// Opens `id` on its own page of the side panel.
    fn notes_open_side_detail(&mut self, id: NoteId, cx: &mut Context<Self>) {
        self.notes_panel.selected = Some(id);
        self.notes_panel.side_detail = Some(id);
        self.notes_panel.pending_delete = None;
        self.notes_panel
            .detail_scroll
            .set_offset(gpui::Point::default());
        cx.notify();
    }

    /// Leaves the side panel's note page for the list, keeping the note selected.
    fn notes_close_side_detail(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.side_detail = None;
        self.notes_panel.pending_delete = None;
        if matches!(
            self.open_picker_kind(),
            Some(PickerKind::NotesDetailMore(_) | PickerKind::NotesRebind(_))
        ) {
            self.open_picker = None;
        }
        cx.notify();
    }

    /// Opens a blank editor scoped to the active session's host.
    fn notes_start_new(&mut self, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let scope = self.default_scope_for_active_session();
        self.start_note_editor(None, scope, "", "", "", cx);
    }

    /// Up and Down move the selection through the visible notes; Enter opens the
    /// selected note in the side panel; Cmd/Ctrl+F focuses the search box.
    fn notes_list_key(
        &mut self,
        event: &KeyDownEvent,
        in_side_panel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "f" && modifiers.number_of_modifiers() == 1 && modifiers.secondary() {
            if let Some(search) = self.notes_panel.search.as_ref() {
                window.focus(search.read(cx).focus_handle());
                cx.stop_propagation();
            }
            return;
        }
        if modifiers.number_of_modifiers() != 0 {
            return;
        }
        if key == "enter" && in_side_panel {
            if let Some(id) = self.notes_panel.selected
                && self.notes.get(id).is_some()
            {
                self.notes_open_side_detail(id, cx);
                cx.stop_propagation();
            }
            return;
        }
        let down = match key {
            "down" => true,
            "up" => false,
            _ => return,
        };
        let ids: Vec<NoteId> = self.filtered_notes().iter().map(|note| note.id()).collect();
        if ids.is_empty() {
            return;
        }
        let current = self
            .notes_panel
            .selected
            .and_then(|id| ids.iter().position(|visible| *visible == id));
        let next = match current {
            None => 0,
            Some(at) if down => (at + 1).min(ids.len() - 1),
            Some(at) => at.saturating_sub(1),
        };
        self.notes_panel.selected = Some(ids[next]);
        self.notes_panel.pending_delete = None;
        self.notes_panel.outline_open = false;
        self.notes_panel.list_scroll.scroll_to_item(next);
        self.notes_panel
            .detail_scroll
            .set_offset(gpui::Point::default());
        cx.stop_propagation();
        cx.notify();
    }

    /// Clears the search, the tag and the scope, so every note is listed again.
    fn notes_clear_filters(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.scope_filter = NotesFilter::All;
        self.notes_panel.tag_filter = None;
        self.notes_panel.query.clear();
        if let Some(field) = self.notes_panel.search.clone() {
            field.update(cx, |field, cx| {
                if !field.text().is_empty() {
                    field.set_text(String::new(), cx);
                }
            });
        }
        self.ensure_selected_note();
        cx.notify();
    }

    /// Sets the scope filter and keeps a visible note selected.
    fn notes_set_filter(&mut self, filter: NotesFilter, cx: &mut Context<Self>) {
        self.notes_panel.scope_filter = filter;
        self.ensure_selected_note();
        cx.notify();
    }

    /// One scope segment of the filter bar.
    fn notes_segment(
        &self,
        label: &'static str,
        selector: &'static str,
        filter: NotesFilter,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.notes_panel.scope_filter == filter;
        components::segment(label, selected, self.metrics())
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.notes_set_filter(filter.clone(), cx);
            }))
    }

    /// A small button that clears one filter.
    fn notes_clear_filter_button(
        &self,
        selector: &'static str,
        clear: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        components::icon_only_button(Icon::Close, metrics)
            .flex_none()
            .size(metrics.compact_control_height())
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .tooltip(components::tooltip(
                copy::notes_for(self.workspace.locale()).filter_clear,
            ))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                clear(this, cx);
                this.ensure_selected_note();
                cx.notify();
            }))
    }

    /// The scope segments of the side panel's filter row: the session's notes (with a
    /// session), all of them and the global ones, in short words and narrow segments
    /// so the row keeps room for its drop-down at the panel's least width.
    fn notes_scope_segments(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let mut segments = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .p(metrics.scale(spacing::HALF))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SEGMENT_TRACK))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7));
        let mut add = |segments: Div, label, selector, filter| {
            segments.child(
                self.notes_segment(label, selector, filter, cx)
                    .px(metrics.scale(spacing::NARROW)),
            )
        };
        if self.active.is_some() {
            segments = add(
                segments,
                strings.scope_session_short,
                "notes.filter.session",
                NotesFilter::Session,
            );
        }
        segments = add(
            segments,
            strings.scope_all,
            "notes.filter.all",
            NotesFilter::All,
        );
        add(
            segments,
            strings.scope_global,
            "notes.filter.global",
            NotesFilter::Global,
        )
    }

    /// The side panel's filters on one row that never wraps (ADR-3): the scope
    /// segments, one drop-down of the groups and tags (and the unlinked notes when
    /// there are any) with the way to clear what it chose, and the sort order as an
    /// icon at the end.
    fn notes_side_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let filter = self.notes_panel.scope_filter.clone();
        let active_tag = self.notes_panel.tag_filter.clone();

        let mut items = Vec::new();
        let mut picks = Vec::new();
        let has_dangling = self.notes.notes().iter().any(|n| self.note_is_dangling(n));
        if has_dangling || filter == NotesFilter::Dangling {
            items.push(
                PickerItem::new("notes.filter.dangling", strings.scope_dangling)
                    .icon(Icon::AlertTriangle)
                    .chosen(filter == NotesFilter::Dangling),
            );
            picks.push(SideFilterPick::Dangling);
        }
        for (index, path) in self.all_group_paths().into_iter().enumerate() {
            items.push(
                PickerItem::new(format!("notes.filter.group.{index}"), path.to_canonical())
                    .icon(Icon::Folder)
                    .group(strings.scope_group)
                    .chosen(filter == NotesFilter::Group(path.clone())),
            );
            picks.push(SideFilterPick::Group(path));
        }
        // Include hosts that have bound runbook notes so users can filter by host directly.
        let mut noted_hosts: Vec<(HostId, String)> = Vec::new();
        for note in self.notes.notes() {
            if let Some(hid) = note.scope().host_id()
                && !noted_hosts.iter().any(|(existing, _)| *existing == hid)
                && let Some(rec) = self.book.connection(hid)
            {
                noted_hosts.push((hid, rec.name().to_owned()));
            }
        }
        noted_hosts.sort_by_key(|a| a.1.to_lowercase());
        for (index, (hid, host_name)) in noted_hosts.into_iter().enumerate() {
            items.push(
                PickerItem::new(format!("notes.filter.host.{index}"), host_name)
                    .icon(Icon::Server)
                    .group(strings.filter_hosts_group)
                    .chosen(filter == NotesFilter::Host(hid)),
            );
            picks.push(SideFilterPick::Host(hid));
        }
        for (index, tag) in self.all_note_tags().into_iter().enumerate() {
            let chosen = active_tag
                .as_deref()
                .is_some_and(|active| active.eq_ignore_ascii_case(&tag));
            items.push(
                PickerItem::new(format!("notes.tag.{index}"), format!("#{tag}"))
                    .group(strings.filter_tag)
                    .chosen(chosen),
            );
            picks.push(SideFilterPick::Tag(tag));
        }

        // What the drop-down narrows to now, in its own words.
        let mut chosen: Vec<String> = Vec::new();
        match &filter {
            NotesFilter::Host(host_id) => chosen.push(self.book.connection(*host_id).map_or_else(
                || strings.dangling_host.to_owned(),
                |record| format!("{}: {}", strings.scope_host, record.name()),
            )),
            NotesFilter::Group(path) => chosen.push(path.to_canonical()),
            NotesFilter::Dangling => chosen.push(strings.scope_dangling.to_owned()),
            NotesFilter::All | NotesFilter::Session | NotesFilter::Global => {}
        }
        if let Some(tag) = active_tag.as_ref() {
            chosen.push(format!("#{tag}"));
        }
        let narrowed = !chosen.is_empty();

        let mut bar = div()
            .flex()
            .flex_none()
            .flex_nowrap()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .pb(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .debug_selector(|| "notes.filters".to_owned())
            .child(self.notes_scope_segments(cx));

        let bar_has_menu = !items.is_empty() || narrowed;
        if bar_has_menu {
            let label = if narrowed {
                chosen.join(" · ")
            } else {
                strings.filter_menu.to_owned()
            };
            let control = self.select_control(
                PickerKind::NotesGroupFilter,
                "notes.filter.combined.trigger",
                label,
                None,
                !items.is_empty(),
                items,
                move |this, index, _window, cx| {
                    match picks.get(index).cloned() {
                        Some(SideFilterPick::Dangling) => {
                            this.notes_panel.scope_filter = NotesFilter::Dangling;
                        }
                        Some(SideFilterPick::Group(path)) => {
                            this.notes_panel.scope_filter = NotesFilter::Group(path);
                        }
                        Some(SideFilterPick::Host(host_id)) => {
                            this.notes_panel.scope_filter = NotesFilter::Host(host_id);
                        }
                        Some(SideFilterPick::Tag(tag)) => {
                            this.notes_panel.tag_filter = Some(tag);
                        }
                        None => return,
                    }
                    this.ensure_selected_note();
                    cx.notify();
                },
                cx,
            );
            bar = bar.child(
                div()
                    .id("notes.filter.combined")
                    .flex()
                    .flex_1()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .tooltip(components::tooltip(strings.filter_menu_hint))
                    .child(control)
                    .when(narrowed, |slot| {
                        slot.child(self.notes_clear_filter_button(
                            "notes.filter.combined.clear",
                            |this, _cx| {
                                this.notes_panel.tag_filter = None;
                                if matches!(
                                    this.notes_panel.scope_filter,
                                    NotesFilter::Host(_)
                                        | NotesFilter::Group(_)
                                        | NotesFilter::Dangling
                                ) {
                                    this.notes_panel.scope_filter = this.notes_base_scope();
                                }
                            },
                            cx,
                        ))
                    }),
            );
        }

        let current_sort = self.notes_panel.sort;
        let sort_label = match current_sort {
            NotesSort::Updated => strings.sort_updated,
            NotesSort::Title => strings.sort_title,
        };
        let sort_items = vec![
            PickerItem::new("notes.sort.updated", strings.sort_updated)
                .chosen(current_sort == NotesSort::Updated),
            PickerItem::new("notes.sort.title", strings.sort_title)
                .chosen(current_sort == NotesSort::Title),
        ];
        let sort_count = sort_items.len();
        if !(bar_has_menu) {
            bar = bar.child(div().flex_1().min_w_0());
        }
        bar.child(
            components::icon_only_button_with_state(
                Icon::Import,
                if self.notes.can_write() {
                    ControlState::Resting
                } else {
                    ControlState::Disabled
                },
                metrics,
            )
            .flex_none()
            .id("notes.import")
            .debug_selector(|| "notes.import".to_owned())
            .tooltip(components::tooltip(strings.import_markdown))
            .when(self.notes.can_write(), |btn| {
                btn.on_click(cx.listener(|this, _event, _window, cx| {
                    this.import_note_markdown(cx);
                }))
            }),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_none()
                .child(
                    components::icon_only_button(Icon::Rows, metrics)
                        .id("notes.filter.sort.trigger")
                        .debug_selector(|| "notes.filter.sort.trigger".to_owned())
                        .tooltip(components::tooltip(format!(
                            "{}: {sort_label}",
                            strings.sort_hint
                        )))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.toggle_picker(PickerKind::NotesSort, sort_count, window, cx);
                        })),
                )
                .children(self.picker_popover(
                    PickerKind::NotesSort,
                    sort_items,
                    |this, index, _window, cx| {
                        let next = match index {
                            1 => NotesSort::Title,
                            _ => NotesSort::Updated,
                        };
                        this.set_notes_sort(next, cx);
                    },
                    cx,
                )),
        )
    }

    /// The filters: the scope as one row of segments, then the group, tag, and sort
    /// drop-downs.
    fn notes_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let filter = self.notes_panel.scope_filter.clone();

        let mut segments = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SEGMENT_TRACK))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7));
        if self.active.is_some() {
            segments = segments.child(self.notes_segment(
                strings.scope_session,
                "notes.filter.session",
                NotesFilter::Session,
                cx,
            ));
        }
        segments = segments
            .child(self.notes_segment(strings.scope_all, "notes.filter.all", NotesFilter::All, cx))
            .child(self.notes_segment(
                strings.scope_global,
                "notes.filter.global",
                NotesFilter::Global,
                cx,
            ));
        let has_dangling = self.notes.notes().iter().any(|n| self.note_is_dangling(n));
        if has_dangling || filter == NotesFilter::Dangling {
            segments = segments.child(self.notes_segment(
                strings.scope_dangling,
                "notes.filter.dangling",
                NotesFilter::Dangling,
                cx,
            ));
        }

        let mut bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .pb(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .debug_selector(|| "notes.filters".to_owned())
            .child(segments);

        // A host filter has no control of its own (it is opened from a host); it is
        // shown, and can be cleared, here.
        if let NotesFilter::Host(host_id) = &filter {
            let name = self.book.connection(*host_id).map_or_else(
                || strings.dangling_host.to_owned(),
                |record| format!("{}: {}", strings.scope_host, record.name()),
            );
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(components::chip_within(name, Tone::Info, metrics))
                    .child(self.notes_clear_filter_button(
                        "notes.filter.host.clear",
                        |this, _cx| this.notes_panel.scope_filter = NotesFilter::All,
                        cx,
                    )),
            );
        }

        let groups = self.all_group_paths();
        let active_group = match &filter {
            NotesFilter::Group(path) => Some(path.clone()),
            _ => None,
        };
        if !groups.is_empty() || active_group.is_some() {
            let label = active_group
                .as_ref()
                .map_or_else(|| strings.scope_group.to_owned(), GroupPath::to_canonical);
            let items = groups
                .iter()
                .enumerate()
                .map(|(index, path)| {
                    PickerItem::new(format!("notes.filter.group.{index}"), path.to_canonical())
                        .icon(Icon::Folder)
                        .chosen(active_group.as_ref() == Some(path))
                })
                .collect();
            let picks = groups.clone();
            let control = self.select_control(
                PickerKind::NotesGroupFilter,
                "notes.filter.group.trigger",
                label,
                None,
                true,
                items,
                move |this, index, _window, cx| {
                    if let Some(path) = picks.get(index).cloned() {
                        this.notes_set_filter(NotesFilter::Group(path), cx);
                    }
                },
                cx,
            );
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(control)
                    .when(active_group.is_some(), |slot| {
                        slot.child(self.notes_clear_filter_button(
                            "notes.filter.group.clear",
                            |this, _cx| this.notes_panel.scope_filter = NotesFilter::All,
                            cx,
                        ))
                    }),
            );
        }

        let tags = self.all_note_tags();
        let active_tag = self.notes_panel.tag_filter.clone();
        if !tags.is_empty() || active_tag.is_some() {
            let label = active_tag
                .as_ref()
                .map_or_else(|| strings.filter_tag.to_owned(), |tag| format!("#{tag}"));
            let items = tags
                .iter()
                .enumerate()
                .map(|(index, tag)| {
                    PickerItem::new(format!("notes.tag.{index}"), format!("#{tag}")).chosen(
                        active_tag
                            .as_deref()
                            .is_some_and(|active| active.eq_ignore_ascii_case(tag)),
                    )
                })
                .collect();
            let picks = tags.clone();
            let control = self.select_control(
                PickerKind::NotesTagFilter,
                "notes.filter.tag.trigger",
                label,
                None,
                true,
                items,
                move |this, index, _window, cx| {
                    if let Some(tag) = picks.get(index).cloned() {
                        this.notes_panel.tag_filter = Some(tag);
                        this.ensure_selected_note();
                        cx.notify();
                    }
                },
                cx,
            );
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(control)
                    .when(active_tag.is_some(), |slot| {
                        slot.child(self.notes_clear_filter_button(
                            "notes.filter.tag.clear",
                            |this, _cx| this.notes_panel.tag_filter = None,
                            cx,
                        ))
                    }),
            );
        }
        // Sort order picker (pinned notes always come first, R6).
        let current_sort = self.notes_panel.sort;
        let sort_label = match current_sort {
            NotesSort::Updated => strings.sort_updated,
            NotesSort::Title => strings.sort_title,
        };
        let sort_items = vec![
            PickerItem::new("notes.sort.updated", strings.sort_updated)
                .chosen(current_sort == NotesSort::Updated),
            PickerItem::new("notes.sort.title", strings.sort_title)
                .chosen(current_sort == NotesSort::Title),
        ];
        let sort_control = div()
            .id("notes.filter.sort.wrap")
            .flex_none()
            .tooltip(components::tooltip(strings.sort_hint))
            .child(self.select_control(
                PickerKind::NotesSort,
                "notes.filter.sort.trigger",
                sort_label.to_owned(),
                None,
                true,
                sort_items,
                |this, index, _window, cx| {
                    let next = match index {
                        1 => NotesSort::Title,
                        _ => NotesSort::Updated,
                    };
                    this.set_notes_sort(next, cx);
                },
                cx,
            ));
        bar = bar.child(sort_control).child(
            components::icon_only_button_with_state(
                Icon::Import,
                if self.notes.can_write() {
                    ControlState::Resting
                } else {
                    ControlState::Disabled
                },
                metrics,
            )
            .flex_none()
            .id("notes.import")
            .debug_selector(|| "notes.import".to_owned())
            .tooltip(components::tooltip(strings.import_markdown))
            .when(self.notes.can_write(), |btn| {
                btn.on_click(cx.listener(|this, _event, _window, cx| {
                    this.import_note_markdown(cx);
                }))
            }),
        );

        // Each condition clears on its own; one button clears them all at once.
        if self.notes_narrowed() {
            bar = bar.child(
                components::compact_button(strings.filter_clear_all, Variant::Ghost, metrics)
                    .id("notes.filter.clear_all")
                    .debug_selector(|| "notes.filter.clear_all".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_clear_filters(cx);
                    })),
            );
        }
        bar
    }

    /// What an empty list says: how to start when there are no notes, how to get
    /// the notes back when the filters hide them all.
    fn notes_empty_state(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let state = if self.notes.notes().is_empty() {
            let action = self.notes.can_write().then(|| {
                components::button(strings.new_note, Variant::Primary, metrics)
                    .id("notes.empty.new")
                    .debug_selector(|| "notes.empty.new".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_start_new(cx);
                    }))
                    .into_any_element()
            });
            components::empty_state(
                Icon::File,
                strings.empty,
                Some(SharedString::from(strings.empty_body)),
                action,
                metrics,
            )
        } else if self.notes_only_searching() {
            // Only the search hides them: the words are said back, and the search is
            // what is cleared.
            let query = self.notes_panel.query.trim();
            let mut echo: String = query.chars().take(QUERY_ECHO_CHARS).collect();
            if query.chars().count() > QUERY_ECHO_CHARS {
                echo.push('…');
            }
            let action = components::button(strings.clear_search, Variant::Secondary, metrics)
                .id("notes.empty.clear_search")
                .debug_selector(|| "notes.empty.clear_search".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_clear_search(cx);
                }))
                .into_any_element();
            components::empty_state(
                Icon::Search,
                copy::fill(strings.empty_query, &[("query", echo.as_str())]),
                Some(SharedString::from(strings.empty_query_body)),
                Some(action),
                metrics,
            )
        } else {
            let action = components::button(strings.filter_clear_all, Variant::Secondary, metrics)
                .id("notes.empty.clear")
                .debug_selector(|| "notes.empty.clear".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_clear_filters(cx);
                }))
                .into_any_element();
            components::empty_state(
                Icon::Search,
                strings.empty_search,
                Some(SharedString::from(strings.empty_search_body)),
                Some(action),
                metrics,
            )
        };
        let kind = if self.notes.notes().is_empty() {
            "library"
        } else if self.notes_only_searching() {
            "search"
        } else {
            "filter"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.empty".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || format!("notes.empty.{kind}"))
                    .child(state),
            )
    }

    /// Whether a search is all that narrows the list: no tag, and the scope the
    /// surface opens with (every note in the dialog, the session in the side panel)
    /// or every note.
    fn notes_only_searching(&self) -> bool {
        !self.notes_panel.query.trim().is_empty()
            && self.notes_panel.tag_filter.is_none()
            && (self.notes_panel.scope_filter == NotesFilter::All
                || self.notes_panel.scope_filter == self.notes_base_scope())
    }

    /// The scope the surface showing the list opens with: the session in the
    /// session's side panel, every note in the full-screen workspace or dialog.
    fn notes_base_scope(&self) -> NotesFilter {
        if self.workspace.destination() != Destination::Notes
            && self.tool != Some(Tool::Notes)
            && self.session_side_panel == Some(super::SessionSidePanel::Notes)
        {
            NotesFilter::Session
        } else {
            NotesFilter::All
        }
    }

    /// Clears the search alone, keeping the scope and the tag: what the empty state
    /// of a search offers.
    fn notes_clear_search(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.query.clear();
        if let Some(field) = self.notes_panel.search.clone() {
            field.update(cx, |field, cx| {
                if !field.text().is_empty() {
                    field.set_text(String::new(), cx);
                }
            });
        }
        self.ensure_selected_note();
        cx.notify();
    }

    /// Whether anything beyond the scope the surface opens with narrows the list.
    fn notes_narrowed(&self) -> bool {
        !self.notes_panel.query.trim().is_empty()
            || self.notes_panel.tag_filter.is_some()
            || !matches!(
                self.notes_panel.scope_filter,
                NotesFilter::All | NotesFilter::Session
            )
    }

    /// The visible notes as rows.
    fn notes_list(
        &self,
        visible: &[&Note],
        fit: NotesFit,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let now = now_unix();
        let mut list = div()
            .id("notes.list")
            .debug_selector(|| "notes.list".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .map(|list| match fit {
                NotesFit::Columns => list.h_full().min_h_0(),
                // The list is the side panel's whole page and takes what is left.
                NotesFit::SidePanel => list.flex_1().min_h_0(),
                NotesFit::Stacked => list.flex_none().max_h(metrics.scale(NOTE_LIST_MAX_HEIGHT)),
            })
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.list_scroll);
        let opens_page = fit == NotesFit::SidePanel;
        for (idx, note) in visible.iter().enumerate() {
            list = list.child(self.note_row(idx, note, now, opens_page, cx));
        }
        list
    }

    /// One row of the list: the title and when it changed, an excerpt of the body,
    /// then the scope and the first tags.
    /// `opens_page`: a click opens the note on its own page (the side panel's single
    /// column) rather than beside the list.
    fn note_row(
        &self,
        idx: usize,
        note: &Note,
        now: u64,
        opens_page: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let id = note.id();
        let selected = self.notes_panel.selected == Some(id);
        let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
        let excerpt =
            note_excerpt(note.title(), note.body()).unwrap_or_else(|| strings.no_body.to_owned());
        let updated = copy::relative_time(note.updated_unix(), now, locale);
        let pinned = note.pinned();

        let mut marks = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .child(components::chip_within(scope_label, scope_tone, metrics));
        let (tasks_done, tasks_total) = count_markdown_tasks(note.body());
        if tasks_total > 0 {
            let progress = copy::fill(
                strings.task_progress,
                &[
                    ("done", &tasks_done.to_string()),
                    ("total", &tasks_total.to_string()),
                ],
            );
            let tone = if tasks_done == tasks_total {
                Tone::Positive
            } else {
                Tone::Neutral
            };
            marks = marks.child(
                components::chip_within(format!("✓ {progress}"), tone, metrics)
                    .flex_none()
                    .debug_selector(move || format!("notes.row.{idx}.tasks")),
            );
        }
        // A long tag ends in an ellipsis at its own width, so the count of the rest
        // stays in the row.
        for tag in note.tags().iter().take(ROW_TAGS) {
            marks = marks.child(
                components::tag(format!("#{tag}"), metrics)
                    .flex_shrink()
                    .max_w(metrics.scale(ROW_TAG_MAX_WIDTH)),
            );
        }
        let more = note.tags().len().saturating_sub(ROW_TAGS);
        if more > 0 {
            marks = marks.child(
                components::tag(format!("+{more}"), metrics)
                    .flex_none()
                    .debug_selector(move || format!("notes.row.{idx}.more_tags")),
            );
        }

        // A row is a line of the list, not a card of its own: only the selected one
        // is filled, edged, and marked at its start; the others light up under the
        // pointer.
        let hover = theme::swatch(palette::RAISED);
        div()
            .id(("notes.row", idx))
            .debug_selector(move || format!("notes.row.{idx}"))
            .relative()
            .flex()
            .flex_none()
            .flex_col()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::NARROW))
            .rounded(px(radius::MEDIUM))
            .cursor_pointer()
            .border_1()
            .map(|row| {
                if selected {
                    row.bg(theme::swatch(palette::ACCENT_TINT))
                        .border_color(theme::swatch(palette::ACCENT))
                        .child(
                            div()
                                .debug_selector(move || format!("notes.row.{idx}.marker"))
                                .absolute()
                                .left(px(0.0))
                                .top(metrics.scale(spacing::NARROW))
                                .bottom(metrics.scale(spacing::NARROW))
                                .w(metrics.scale(ROW_MARKER_WIDTH))
                                .rounded_full()
                                .bg(theme::swatch(palette::ACCENT)),
                        )
                } else {
                    row.border_color(gpui::transparent_black())
                        .hover(move |style| style.bg(hover))
                }
            })
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.notes_panel.selected = Some(id);
                this.notes_panel.pending_delete = None;
                if opens_page {
                    this.notes_open_side_detail(id, cx);
                } else if let Some(focus) = this.notes_panel.focus.clone() {
                    window.focus(&focus);
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .when(pinned, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .debug_selector(move || format!("notes.row.{idx}.pinned"))
                                .child(icons::icon(
                                    Icon::StarFilled,
                                    metrics.small_icon_size(),
                                    theme::swatch(palette::ACCENT),
                                )),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(note.title().to_owned())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(move || format!("notes.row.{idx}.updated"))
                            .child(SharedString::from(updated)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || format!("notes.row.{idx}.excerpt"))
                    .child(SharedString::from(excerpt)),
            )
            .child(marks)
    }

    /// The note the detail pane draws: the selected one when the list shows it,
    /// otherwise the first one the list shows.
    fn active_note_in<'a>(&self, visible: &[&'a Note]) -> Option<&'a Note> {
        self.notes_panel
            .selected
            .and_then(|id| visible.iter().copied().find(|note| note.id() == id))
            .or_else(|| visible.first().copied())
    }

    fn note_detail_view(
        &self,
        note: &Note,
        fit: NotesFit,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let id = note.id();
        let dangling = self.note_is_dangling(note);
        let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
        let note_title = note.title().to_owned();
        let updated = copy::fill(
            strings.updated,
            &[(
                "time",
                copy::relative_time(note.updated_unix(), now_unix(), locale).as_str(),
            )],
        );

        let mut detail = div()
            .id("notes.detail")
            .debug_selector(|| "notes.detail".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CANVAS))
            .map(|detail| match fit {
                NotesFit::Columns => detail.h_full().min_h_0(),
                NotesFit::SidePanel => detail.flex_1().min_h_0(),
                NotesFit::Stacked => detail.max_h(metrics.scale(NOTE_DETAIL_MAX_HEIGHT)),
            })
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.detail_scroll);

        let title_text = gpui::StyledText::new(SharedString::from(note_title.clone()));
        #[cfg(test)]
        self.notes_panel
            .detail_title_layout
            .replace(Some(title_text.layout().clone()));
        // The title on its own line across the reader, then where the note belongs and
        // when it changed with the main actions beside them and Delete, quieter, at the
        // end. The title used to share a wrapping row with the actions; there a
        // dangling note's title was shaped at no width and drawn one letter a line
        // over the notice under it (R1).
        let title = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(metrics.emphasis_size())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .debug_selector(|| "notes.detail.title".to_owned())
            .child(title_text);
        let (tasks_done, tasks_total) = count_markdown_tasks(note.body());
        let blocks_for_detail = note_blocks_for_display(note.title(), note.body());
        let outline_headings: Vec<(u8, String)> = blocks_for_detail
            .iter()
            .filter_map(|block| match block {
                MdBlock::Heading { level, inlines } => {
                    let text: String = inlines.iter().map(MdInline::plain_text).collect();
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then_some((*level, trimmed.to_owned()))
                }
                _ => None,
            })
            .collect();
        let has_outline = outline_headings.len() >= 2;
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .flex_1()
            .min_w(metrics.scale(NOTE_HEADING_MIN_WIDTH))
            .gap(metrics.scale(spacing::TIGHT))
            .child(components::chip_within(scope_label, scope_tone, metrics))
            .when(tasks_total > 0, |row| {
                let progress = copy::fill(
                    strings.task_progress,
                    &[
                        ("done", &tasks_done.to_string()),
                        ("total", &tasks_total.to_string()),
                    ],
                );
                let tone = if tasks_done == tasks_total {
                    Tone::Positive
                } else {
                    Tone::Neutral
                };
                row.child(
                    components::chip_within(format!("✓ {progress}"), tone, metrics)
                        .flex_none()
                        .debug_selector(|| "notes.detail.tasks".to_owned()),
                )
            })
            .when(has_outline, |row| {
                let open = self.notes_panel.outline_open;
                row.child(
                    components::compact_button(
                        strings.outline_button,
                        if open {
                            Variant::Secondary
                        } else {
                            Variant::Ghost
                        },
                        metrics,
                    )
                    .flex_none()
                    .id("notes.detail.outline.toggle")
                    .debug_selector(|| "notes.detail.outline.toggle".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_panel.outline_open = !this.notes_panel.outline_open;
                        cx.notify();
                    })),
                )
            })
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "notes.detail.updated".to_owned())
                    .child(SharedString::from(updated)),
            );
        if fit == NotesFit::SidePanel {
            detail = detail.child(self.note_side_detail_head(note, title, heading, cx));
        } else {
            let mut actions = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));
            let pinned = note.pinned();
            let copy_md_copied = self.is_copied_feedback("notes.detail.copy_md");
            let shared = copy::shared_for(locale);
            actions = actions
                .child(
                    components::icon_only_button(
                        if pinned { Icon::StarFilled } else { Icon::Star },
                        metrics,
                    )
                    .id("notes.detail.pin")
                    .debug_selector(|| "notes.detail.pin".to_owned())
                    .when(pinned, |btn| {
                        btn.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT))
                    })
                    .tooltip(components::tooltip(if pinned {
                        strings.unpin
                    } else {
                        strings.pin
                    }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_note_pinned(id, cx);
                    })),
                )
                .child(
                    components::icon_only_button(
                        if copy_md_copied {
                            Icon::Check
                        } else {
                            Icon::Copy
                        },
                        metrics,
                    )
                    .id("notes.detail.copy_md")
                    .debug_selector(|| "notes.detail.copy_md".to_owned())
                    .tooltip(components::tooltip(if copy_md_copied {
                        shared.copied_short
                    } else {
                        strings.copy_markdown
                    }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.copy_note_markdown(id, cx);
                    })),
                );
            if self.ai_enabled {
                actions = actions.child(
                    components::compact_button(strings.attach_to_ai, Variant::Secondary, metrics)
                        .id("notes.detail.attach_ai")
                        .debug_selector(|| "notes.detail.attach_ai".to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.attach_note_to_ai(id, cx);
                        })),
                );
            }
            let mut more_items = vec![
                PickerItem::new("notes.detail.duplicate", strings.duplicate)
                    .icon(Icon::Copy)
                    .enabled(self.notes.can_write()),
                PickerItem::new("notes.detail.export", strings.export_markdown)
                    .icon(Icon::Download),
            ];
            let has_reset = tasks_done > 0;
            if has_reset {
                more_items.push(
                    PickerItem::new("notes.detail.reset_tasks", strings.reset_checklist)
                        .icon(Icon::Refresh)
                        .enabled(self.notes.can_write()),
                );
            }
            let more_count = more_items.len();
            actions = actions
                .child(
                    components::compact_button(strings.edit, Variant::Secondary, metrics)
                        .id("notes.detail.edit")
                        .debug_selector(|| "notes.detail.edit".to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.open_edit_note(id, cx);
                        })),
                )
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .child(
                            components::icon_only_button(Icon::More, metrics)
                                .id("notes.detail.more")
                                .debug_selector(|| "notes.detail.more".to_owned())
                                .tooltip(components::tooltip(strings.more_actions))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_picker(
                                        PickerKind::NotesDetailMore(id),
                                        more_count,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .children(self.picker_popover(
                            PickerKind::NotesDetailMore(id),
                            more_items,
                            move |this, index, _window, cx| match index {
                                0 => this.duplicate_note(id, cx),
                                1 => this.export_note_markdown(id, cx),
                                _ if has_reset => this.reset_note_tasks(id, cx),
                                _ => {}
                            },
                            cx,
                        )),
                )
                .child(
                    components::danger_icon_button(Icon::Trash, metrics)
                        .id("notes.detail.delete")
                        .debug_selector(|| "notes.detail.delete".to_owned())
                        .tooltip(components::tooltip(strings.delete_hint))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.notes_panel.pending_delete = Some(id);
                            cx.notify();
                        })),
                );
            detail = detail.child(title).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "notes.detail.header".to_owned())
                    .child(heading)
                    .child(actions),
            );
        }

        // Delete confirmation bar.
        if self.notes_panel.pending_delete == Some(id) {
            detail = detail.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "notes.delete_confirm_bar".to_owned())
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .child(copy::fill(
                                strings.delete_prompt,
                                &[("title", note_title.as_str())],
                            )),
                    )
                    .child(
                        components::compact_button(
                            strings.delete_confirm,
                            Variant::Danger,
                            metrics,
                        )
                        .id("notes.delete.confirm")
                        .debug_selector(|| "notes.delete.confirm".to_owned())
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.delete_note_confirmed(id, cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button(strings.cancel, Variant::Ghost, metrics)
                            .id("notes.delete.cancel")
                            .debug_selector(|| "notes.delete.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_panel.pending_delete = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        // Dangling scope notice with a searchable rebind drop-down (R2).
        if dangling {
            detail = detail.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "notes.dangling_notice".to_owned())
                    .flex_col()
                    .items_start()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.dangling_notice),
                    )
                    .child(self.notes_rebind_control(id, cx)),
            );
        }

        // Clickable #tag pills: clicking filters the list by that tag (or clears it, R6).
        if !note.tags().is_empty() {
            let mut tag_pills = div()
                .flex()
                .flex_wrap()
                .gap(metrics.scale(spacing::HAIRLINE));
            for (idx, tag) in note.tags().iter().enumerate() {
                let active = self
                    .notes_panel
                    .tag_filter
                    .as_deref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(tag));
                let tag_owned = tag.clone();
                let hint = copy::fill(
                    if active {
                        strings.tag_filter_clear_hint
                    } else {
                        strings.tag_filter_hint
                    },
                    &[("tag", tag.as_str())],
                );
                let pill = components::tag(format!("#{tag}"), metrics)
                    .id(("notes.detail.tag", idx))
                    .debug_selector(move || format!("notes.detail.tag.{idx}"))
                    .cursor_pointer()
                    .tooltip(components::tooltip(hint))
                    .when(active, |p| {
                        p.bg(theme::swatch(palette::ACCENT_TINT))
                            .border_color(theme::swatch(palette::ACCENT))
                            .text_color(theme::swatch(palette::ACCENT))
                    })
                    .hover(|style| style.border_color(theme::swatch(palette::ACCENT)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let same = this
                            .notes_panel
                            .tag_filter
                            .as_deref()
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(&tag_owned));
                        this.notes_panel.tag_filter =
                            if same { None } else { Some(tag_owned.clone()) };
                        this.ensure_selected_note();
                        cx.notify();
                    }));
                tag_pills = tag_pills.child(pill);
            }
            detail = detail.child(tag_pills);
        }

        // Collapsible outline card showing document headings when toggled.
        if has_outline && self.notes_panel.outline_open {
            let mut toc = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .p(metrics.scale(spacing::TIGHT))
                .rounded(px(radius::SMALL))
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .bg(theme::swatch(palette::RAISED))
                .debug_selector(|| "notes.detail.outline".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.outline_title),
                );
            let min_level = outline_headings
                .iter()
                .map(|(lvl, _)| *lvl)
                .min()
                .unwrap_or(1);
            for (hidx, (level, heading_text)) in outline_headings.iter().enumerate() {
                let indent = f32::from(level.saturating_sub(min_level)) * 12.0;
                toc = toc.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(metrics.scale(indent))
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(move || format!("notes.detail.outline.{hidx}"))
                        .child(SharedString::from(heading_text.clone())),
                );
            }
            detail = detail.child(toc);
        }

        // The body as Markdown: duplicate leading `# H1` suppressed, interactive task
        // checkboxes wired, and `{{var}}` code blocks routed through parameter fill (R3, R6).
        if !note.body().trim().is_empty() {
            let options = self.notes_reader_markdown_options(id, cx);
            detail = detail.child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "notes.detail.body".to_owned())
                    .child(render_markdown(&blocks_for_detail, &options, metrics)),
            );
        }

        detail
    }

    /// The head of a note on the side panel's own page (ADR-3): Back, the title, Edit,
    /// Attach to AI and More on one row, and where the note belongs and when it
    /// changed under them. Pin, Copy Markdown, Duplicate, Export and Delete wait in
    /// More; Delete still asks before the note goes.
    fn note_side_detail_head(
        &self,
        note: &Note,
        title: Div,
        heading: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let id = note.id();
        let pinned = note.pinned();
        let (tasks_done, _) = count_markdown_tasks(note.body());
        let mut menu = vec![
            (
                PickerItem::new(
                    "notes.detail.pin",
                    if pinned { strings.unpin } else { strings.pin },
                )
                .icon(if pinned { Icon::StarFilled } else { Icon::Star }),
                SideDetailAction::Pin,
            ),
            (
                PickerItem::new("notes.detail.copy_md", strings.copy_markdown).icon(Icon::Copy),
                SideDetailAction::CopyMarkdown,
            ),
            (
                PickerItem::new("notes.detail.duplicate", strings.duplicate)
                    .icon(Icon::Copy)
                    .enabled(self.notes.can_write()),
                SideDetailAction::Duplicate,
            ),
            (
                PickerItem::new("notes.detail.export", strings.export_markdown)
                    .icon(Icon::Download),
                SideDetailAction::Export,
            ),
        ];
        if tasks_done > 0 {
            menu.push((
                PickerItem::new("notes.detail.reset_tasks", strings.reset_checklist)
                    .icon(Icon::Refresh)
                    .enabled(self.notes.can_write()),
                SideDetailAction::ResetTasks,
            ));
        }
        menu.push((
            PickerItem::new("notes.detail.delete", strings.delete)
                .icon(Icon::Trash)
                .tooltip(strings.delete_hint),
            SideDetailAction::Delete,
        ));
        let (items, actions): (Vec<PickerItem>, Vec<SideDetailAction>) = menu.into_iter().unzip();
        let count = items.len();

        let mut buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .child(
                components::icon_only_button(Icon::Pencil, metrics)
                    .id("notes.detail.edit")
                    .debug_selector(|| "notes.detail.edit".to_owned())
                    .tooltip(components::tooltip(strings.edit))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_edit_note(id, cx);
                    })),
            );
        if self.ai_enabled {
            buttons = buttons.child(
                components::icon_only_button(Icon::Sparkle, metrics)
                    .id("notes.detail.attach_ai")
                    .debug_selector(|| "notes.detail.attach_ai".to_owned())
                    .tooltip(components::tooltip(strings.attach_to_ai))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.attach_note_to_ai(id, cx);
                    })),
            );
        }
        buttons = buttons.child(
            div()
                .relative()
                .flex()
                .flex_none()
                .child(
                    components::icon_only_button(Icon::More, metrics)
                        .id("notes.detail.more")
                        .debug_selector(|| "notes.detail.more".to_owned())
                        .tooltip(components::tooltip(strings.more_actions))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.toggle_picker(PickerKind::NotesDetailMore(id), count, window, cx);
                        })),
                )
                .children(self.picker_popover(
                    PickerKind::NotesDetailMore(id),
                    items,
                    move |this, index, _window, cx| match actions.get(index) {
                        Some(SideDetailAction::Pin) => this.toggle_note_pinned(id, cx),
                        Some(SideDetailAction::CopyMarkdown) => this.copy_note_markdown(id, cx),
                        Some(SideDetailAction::Duplicate) => this.duplicate_note(id, cx),
                        Some(SideDetailAction::Export) => this.export_note_markdown(id, cx),
                        Some(SideDetailAction::ResetTasks) => this.reset_note_tasks(id, cx),
                        Some(SideDetailAction::Delete) => {
                            this.notes_panel.pending_delete = Some(id);
                            cx.notify();
                        }
                        None => {}
                    },
                    cx,
                )),
        );

        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.detail.header".to_owned())
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::HALF))
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "notes.detail.head_row".to_owned())
                    .child(
                        components::icon_only_button(Icon::ChevronLeft, metrics)
                            .flex_none()
                            .id("notes.detail.back")
                            .debug_selector(|| "notes.detail.back".to_owned())
                            .tooltip(components::tooltip(strings.back_to_list))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_close_side_detail(cx);
                            })),
                    )
                    .child(div().flex_1().min_w_0().child(title))
                    .child(buttons),
            )
            .child(heading)
    }

    /// The scopes a note can be bound to, in the order the pickers list them: Global,
    /// every saved connection, every group; with the picker rows that name them.
    fn notes_scope_choices(
        &self,
        prefix: &str,
        global_label: &'static str,
        chosen: Option<&NoteScope>,
    ) -> (Vec<PickerItem>, Vec<NoteScope>) {
        let strings = copy::notes_for(self.workspace.locale());
        let mut items = vec![
            PickerItem::new(format!("{prefix}.global"), global_label)
                .icon(Icon::Globe)
                .chosen(chosen.is_some_and(NoteScope::is_global)),
        ];
        let mut scopes = vec![NoteScope::Global];
        for (index, record) in self.book.records().into_iter().enumerate() {
            let host_id = record.id();
            items.push(
                PickerItem::new(format!("{prefix}.host.{index}"), record.name().to_owned())
                    .detail(strings.scope_host)
                    .icon(Icon::Server)
                    .chosen(chosen.and_then(NoteScope::host_id) == Some(host_id)),
            );
            scopes.push(NoteScope::Host { host_id });
        }
        for (index, group_path) in self.all_group_paths().into_iter().enumerate() {
            items.push(
                PickerItem::new(format!("{prefix}.group.{index}"), group_path.to_canonical())
                    .detail(strings.scope_group)
                    .icon(Icon::Folder)
                    .chosen(chosen.and_then(NoteScope::group_path) == Some(&group_path)),
            );
            scopes.push(NoteScope::Group { group_path });
        }
        (items, scopes)
    }

    /// The drop-down that binds a dangling note to a scope that exists.
    fn notes_rebind_control(&self, id: NoteId, cx: &mut Context<Self>) -> Div {
        let strings = copy::notes_for(self.workspace.locale());
        let (items, scopes) = self.notes_scope_choices("notes.rebind", strings.rebind_global, None);
        self.select_control(
            PickerKind::NotesRebind(id),
            "notes.rebind.trigger",
            strings.rebind,
            None,
            self.notes.can_write(),
            items,
            move |this, index, _window, cx| {
                if let Some(scope) = scopes.get(index).cloned() {
                    this.rebind_note_scope(id, scope, cx);
                }
            },
            cx,
        )
    }

    /// The note editor: the plain-text warning, the title, tags and scope, then the
    /// body taking the height that is left and scrolling inside it.
    ///
    /// The note editor: explicit New/Edit heading, Edit/Preview/Split mode switch,
    /// plaintext warning, title/chip-tags/scope fields, Markdown formatting toolbar +
    /// monospace toggle, and the body/preview filling the remaining height (R2, R6).
    ///
    /// In the notes dialog the editor is `height` tall and its footer is drawn in the
    /// dialog's footer; in the side panel it fills the panel and draws its own footer
    /// at the bottom. When the height is short the fields above the body scroll, so
    /// the body keeps room and Save stays reachable (ADR-5).
    fn notes_editor_view(
        &self,
        editor: &NoteEditor,
        height: Option<Pixels>,
        split_available: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let effective_mode = if editor.mode == NoteEditorMode::Split && !split_available {
            NoteEditorMode::Edit
        } else {
            editor.mode
        };

        let (items, scopes) = self.notes_scope_choices(
            "notes.editor.scope",
            strings.scope_global,
            Some(&editor.scope),
        );
        let scope_label = self.scope_badge_label(&editor.scope).0;
        let scope_control = self.select_control(
            PickerKind::NotesEditorScope,
            "notes.editor.scope.trigger",
            scope_label,
            None,
            true,
            items,
            move |this, index, _window, cx| {
                if let Some(scope) = scopes.get(index).cloned()
                    && let Some(editor) = this.notes_panel.editor.as_mut()
                {
                    editor.scope = scope;
                    cx.notify();
                }
            },
            cx,
        );

        let title_cell = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .child(editor.title.clone())
            .when_some(editor.title_problem.as_ref(), |cell, problem| {
                cell.child(
                    div()
                        .debug_selector(|| "notes.editor.title_problem".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .whitespace_normal()
                        .child(SharedString::from(problem.clone())),
                )
            });

        // Chip-based tag editor with removable chips, Backspace-removes-last-chip,
        // existing-tag autocomplete pills, and persistent format guidance (R6).
        let tag_query = editor.tags.read(cx).text().trim().to_lowercase();
        let suggestions: Vec<String> = self
            .all_note_tags()
            .into_iter()
            .filter(|candidate| {
                !editor
                    .tag_chips
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(candidate))
            })
            .filter(|candidate| {
                tag_query.is_empty() || candidate.to_lowercase().contains(&tag_query)
            })
            .take(MAX_TAG_SUGGESTIONS)
            .collect();
        let mut tags_cell = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key.as_str() == "backspace"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && let Some(editor) = this.notes_panel.editor.as_mut()
                    && editor.tags.read(cx).focus_handle().is_focused(window)
                    && editor.tags.read(cx).text().is_empty()
                    && !editor.tag_chips.is_empty()
                {
                    editor.tag_chips.pop();
                    editor.tags_problem = None;
                    let tags_entity = editor.tags.clone();
                    tags_entity.update(cx, |f, cx| f.set_invalid(false, cx));
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        if !editor.tag_chips.is_empty() {
            let mut chips_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "notes.editor.tag_chips".to_owned());
            for (idx, tag) in editor.tag_chips.iter().enumerate() {
                let remove_hint = copy::fill(strings.tag_remove_hint, &[("tag", tag.as_str())]);
                chips_row = chips_row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::NARROW))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .bg(theme::swatch(palette::RAISED))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(move || format!("notes.editor.tag_chip.{idx}"))
                        .child(SharedString::from(format!("#{tag}")))
                        .child(
                            div()
                                .id(("notes.editor.tag_chip.remove", idx))
                                .debug_selector(move || {
                                    format!("notes.editor.tag_chip.{idx}.remove")
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .rounded(px(radius::SMALL))
                                .tooltip(components::tooltip(remove_hint))
                                .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.notes_remove_tag_chip(idx, cx);
                                }))
                                .child(icons::icon(
                                    Icon::Close,
                                    metrics.small_icon_size(),
                                    theme::swatch(palette::TEXT_MUTED),
                                )),
                        ),
                );
            }
            tags_cell = tags_cell.child(chips_row);
        }
        tags_cell = tags_cell.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w(metrics.scale(TAG_INPUT_MIN_WIDTH))
                        .child(editor.tags.clone()),
                )
                .child(
                    div()
                        .id("notes.editor.tags_hint")
                        .debug_selector(|| "notes.editor.tags_hint".to_owned())
                        .flex_none()
                        .max_w_full()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .truncate()
                        .tooltip(components::tooltip(strings.tags_format_hint))
                        .child(strings.tags_format_hint),
                ),
        );
        if !suggestions.is_empty() {
            let mut suggest_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "notes.editor.tag_suggestions".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.tag_suggestions_label),
                );
            for (idx, tag) in suggestions.into_iter().enumerate() {
                let tag_clone = tag.clone();
                suggest_row = suggest_row.child(
                    components::tag(format!("+{tag}"), metrics)
                        .id(("notes.editor.tag_suggest", idx))
                        .debug_selector(move || format!("notes.editor.tag_suggest.{idx}"))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .border_color(theme::swatch(palette::ACCENT))
                                .text_color(theme::swatch(palette::ACCENT))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.notes_add_tag_suggestion(&tag_clone, cx);
                        })),
                );
            }
            tags_cell = tags_cell.child(suggest_row);
        }
        if let Some(problem) = editor.tags_problem.as_ref() {
            tags_cell = tags_cell.child(
                div()
                    .debug_selector(|| "notes.editor.tags_problem".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .whitespace_normal()
                    .child(SharedString::from(problem.clone())),
            );
        }

        // Compact single-line editor header: explicit Back + New/Edit heading on left,
        // and non-wrapping Edit | Preview [| Split] mode switch on right (R6).
        let heading_label = if editor.id.is_none() {
            strings.new_note
        } else {
            strings.edit_note
        };
        let mut mode_segments = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SEGMENT_TRACK))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
            .debug_selector(|| "notes.editor.mode".to_owned())
            .child(
                components::segment(
                    strings.mode_edit,
                    effective_mode == NoteEditorMode::Edit,
                    metrics,
                )
                .id("notes.editor.mode.edit")
                .debug_selector(|| "notes.editor.mode.edit".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.mode = NoteEditorMode::Edit;
                        cx.notify();
                    }
                })),
            )
            .child(
                components::segment(
                    strings.mode_preview,
                    effective_mode == NoteEditorMode::Preview,
                    metrics,
                )
                .id("notes.editor.mode.preview")
                .debug_selector(|| "notes.editor.mode.preview".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.mode = NoteEditorMode::Preview;
                        cx.notify();
                    }
                })),
            );
        if split_available {
            mode_segments = mode_segments.child(
                components::segment(
                    strings.mode_split,
                    effective_mode == NoteEditorMode::Split,
                    metrics,
                )
                .id("notes.editor.mode.split")
                .debug_selector(|| "notes.editor.mode.split".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.mode = NoteEditorMode::Split;
                        cx.notify();
                    }
                })),
            );
        }
        let plaintext_notice = div()
            .id("notes.plaintext_warning")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "notes.plaintext_warning".to_owned())
            .tooltip(components::tooltip(strings.plaintext_warning))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(
                icons::icon(
                    Icon::Info,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )
                .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(strings.plaintext_warning),
            );

        let top_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.editor.header".to_owned())
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "notes.editor.heading".to_owned())
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(heading_label),
            )
            .child(plaintext_notice);

        // The fields above the body keep their height down to the smallest window at
        // the largest text (720×480 at 115%), where the body takes what is left. Only a
        // shorter editor makes them give way: then they scroll under a visible bar, and
        // the row with the keyboard focus or the open scope picker is brought into view.
        let title_focus = editor.title.read(cx).focus_handle().clone();
        let tags_focus = editor.tags.read(cx).focus_handle().clone();
        let scope_open = self.picker_is_open(PickerKind::NotesEditorScope);
        let fields_scroll = editor.fields_scroll.clone();
        let revealed = editor.fields_revealed.clone();
        let reveal_focus = gpui::canvas(
            move |_bounds, window, cx| {
                let row = if title_focus.contains_focused(window, cx) {
                    Some(0)
                } else if tags_focus.contains_focused(window, cx) {
                    Some(1)
                } else if scope_open {
                    Some(2)
                } else {
                    None
                };
                if row != revealed.get() {
                    revealed.set(row);
                    if let Some(row) = row {
                        // The scroll applies when the rows lay out again; a refresh
                        // asked for while drawing is dropped, so the next frame asks.
                        fields_scroll.scroll_to_item(row);
                        window.on_next_frame(|window, _cx| window.refresh());
                    }
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .size_0();
        let in_side_panel = height.is_none();
        let fields = if in_side_panel {
            // Document-flow vertical fields for the side panel in [Title, Tags, Scope]
            // order (matching focus-reveal indices): full-width title and tags, compact scope row.
            div()
                .id("notes.editor.fields")
                .debug_selector(|| "notes.editor.fields".to_owned())
                .track_scroll(&editor.fields_scroll)
                .relative()
                .flex()
                .flex_col()
                .flex_shrink()
                .min_h_0()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .overflow_y_scroll()
                .child(title_cell)
                .child(tags_cell)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(strings.field_scope),
                        )
                        .child(div().flex_1().min_w_0().child(scope_control)),
                )
                .child(reveal_focus)
                .child(crate::app::scrollbar::bar(
                    "notes.editor.fields.scrollbar",
                    editor.fields_scroll.clone(),
                ))
        } else {
            div()
                .id("notes.editor.fields")
                .debug_selector(|| "notes.editor.fields".to_owned())
                .track_scroll(&editor.fields_scroll)
                .relative()
                .flex()
                .flex_col()
                .flex_shrink()
                .min_h_0()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .overflow_y_scroll()
                .child(components::field_row(strings.field_title, metrics).child(title_cell))
                .child(components::field_row(strings.field_tags, metrics).child(tags_cell))
                .child(
                    components::field_row(strings.field_scope, metrics)
                        .child(div().flex_1().min_w_0().child(scope_control)),
                )
                .child(reveal_focus)
                .child(crate::app::scrollbar::bar(
                    "notes.editor.fields.scrollbar",
                    editor.fields_scroll.clone(),
                ))
        };

        // Dedicated Markdown formatting toolbar inside the editor card header (R6).
        // Mode switching lives in `top_bar` above so these controls never collide.
        let fmt_button = |id: &'static str,
                          label: &'static str,
                          hint: &'static str,
                          fmt: MarkdownFormat,
                          cx: &mut Context<Self>| {
            components::compact_button(label, Variant::Ghost, metrics)
                .px(metrics.scale(spacing::NARROW))
                .id(id)
                .debug_selector(move || id.to_owned())
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_ref() {
                        let body = editor.body.clone();
                        body.update(cx, |area, cx| area.apply_markdown_format(fmt, cx));
                        window.focus(body.read(cx).focus_handle());
                        cx.notify();
                    }
                }))
        };
        let mono_active = editor.monospace;
        let mono_button = components::compact_button(
            strings.fmt_mono,
            if mono_active {
                Variant::Secondary
            } else {
                Variant::Ghost
            },
            metrics,
        )
        .flex_none()
        .px(metrics.scale(spacing::NARROW))
        .id("notes.editor.fmt.mono")
        .debug_selector(|| "notes.editor.fmt.mono".to_owned())
        .when(mono_active, |btn| {
            btn.border_color(theme::swatch(palette::ACCENT))
                .text_color(theme::swatch(palette::ACCENT))
        })
        .tooltip(components::tooltip(strings.fmt_mono_hint))
        .on_click(cx.listener(|this, _event, _window, cx| {
            if let Some(editor) = this.notes_panel.editor.as_mut() {
                editor.monospace = !editor.monospace;
                let next = editor.monospace;
                let body = editor.body.clone();
                body.update(cx, |area, cx| area.set_monospace(next, cx));
                cx.notify();
            }
        }));

        let fmt_buttons = |cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .min_w_0()
                .child(fmt_button(
                    "notes.editor.fmt.h2",
                    strings.fmt_h2,
                    strings.fmt_h2_hint,
                    MarkdownFormat::H2,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.bold",
                    strings.fmt_bold,
                    strings.fmt_bold_hint,
                    MarkdownFormat::Bold,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.italic",
                    strings.toolbar_italic,
                    strings.toolbar_italic_hint,
                    MarkdownFormat::Italic,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.code",
                    strings.fmt_code,
                    strings.fmt_code_hint,
                    MarkdownFormat::InlineCode,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.code_block",
                    strings.fmt_code_block,
                    strings.fmt_code_block_hint,
                    MarkdownFormat::CodeBlock,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.checklist",
                    strings.fmt_checklist,
                    strings.fmt_checklist_hint,
                    MarkdownFormat::Checklist,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.link",
                    strings.toolbar_link,
                    strings.toolbar_link_hint,
                    MarkdownFormat::Link,
                    cx,
                ))
                .child(fmt_button(
                    "notes.editor.fmt.quote",
                    strings.toolbar_quote,
                    strings.toolbar_quote_hint,
                    MarkdownFormat::Quote,
                    cx,
                ))
        };

        // Unified editor card header: in wide modal mode, Edit|Preview|Split and the
        // formatting controls share one clean row; in the narrower side panel, the mode
        // switch + monospace toggle sit on row 1 and the formatting buttons sit on row 2
        // so neither group ever wraps into or overlaps the other.
        let toolbar = if effective_mode == NoteEditorMode::Preview {
            div()
                .flex()
                .flex_none()
                .items_center()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .bg(theme::swatch(palette::SURFACE))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "notes.editor.toolbar".to_owned())
                .child(mode_segments)
        } else if split_available {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .bg(theme::swatch(palette::SURFACE))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "notes.editor.toolbar".to_owned())
                .child(mode_segments)
                .child(
                    div()
                        .flex_none()
                        .w(px(components::HAIRLINE_WIDTH))
                        .h(metrics.scale(spacing::BASE))
                        .bg(theme::swatch(palette::BORDER)),
                )
                .child(fmt_buttons(cx))
                .child(div().flex_1())
                .child(mono_button)
        } else {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .bg(theme::swatch(palette::SURFACE))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "notes.editor.toolbar".to_owned())
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .gap(metrics.scale(spacing::TIGHT))
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .border_b_1()
                        .border_color(theme::faded(theme::swatch(palette::BORDER), 0.6))
                        .child(mode_segments)
                        .child(mono_button),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .child(fmt_buttons(cx)),
                )
        };

        let render_preview = || {
            let draft_title = editor.title.read(cx).text().to_owned();
            let draft_body = editor.body.read(cx).text().to_owned();
            let mut pane = div()
                .id("notes.editor.preview")
                .debug_selector(|| "notes.editor.preview".to_owned())
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .track_scroll(&editor.preview_scroll)
                .p(metrics.scale(spacing::SNUG))
                .bg(theme::swatch(palette::CANVAS));
            if draft_body.trim().is_empty() {
                pane = pane.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.preview_empty),
                );
            } else {
                let blocks = note_blocks_for_display(&draft_title, &draft_body);
                let options = MarkdownOptions::new("notes.preview", locale)
                    .with_selection(self.markdown_selection.clone());
                pane = pane.child(render_markdown(&blocks, &options, metrics));
            }
            pane
        };

        let body_content: gpui::AnyElement = match effective_mode {
            NoteEditorMode::Edit => editor.body.clone().into_any_element(),
            NoteEditorMode::Preview => render_preview().into_any_element(),
            NoteEditorMode::Split => div()
                .debug_selector(|| "notes.editor.split".to_owned())
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(editor.body.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(components::HAIRLINE_WIDTH))
                        .h_full()
                        .bg(theme::swatch(palette::BORDER)),
                )
                .child(render_preview())
                .into_any_element(),
        };

        // Unified rounded editor card: formatting toolbar seamlessly docked over the
        // frameless body editor or live Markdown preview.
        let body_invalid = editor.body_problem.is_some();
        let show_starter_templates = editor.id.is_none()
            && editor.title.read(cx).text().trim().is_empty()
            && editor.body.read(cx).text().trim().is_empty()
            && effective_mode != NoteEditorMode::Preview;
        let starter_bar = show_starter_templates.then(|| {
            let starter_chip = |id: &'static str,
                                label: &'static str,
                                tpl_title: &'static str,
                                tpl_tag: &'static str,
                                tpl_body: &'static str,
                                cx: &mut Context<Self>| {
                components::compact_button(label, Variant::Ghost, metrics)
                    .flex_none()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        if let Some(editor) = this.notes_panel.editor.as_mut() {
                            let title_f = editor.title.clone();
                            let body_f = editor.body.clone();
                            if !tpl_tag.is_empty()
                                && !editor
                                    .tag_chips
                                    .iter()
                                    .any(|t| t.eq_ignore_ascii_case(tpl_tag))
                            {
                                editor.tag_chips.push(tpl_tag.to_owned());
                            }
                            title_f.update(cx, |f, cx| f.set_text(tpl_title, cx));
                            body_f.update(cx, |a, cx| a.replace_all(tpl_body, cx));
                            window.focus(body_f.read(cx).focus_handle());
                            cx.notify();
                        }
                    }))
            };
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .bg(theme::swatch(palette::RAISED))
                .border_b_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                .debug_selector(|| "notes.editor.templates".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .mr(metrics.scale(spacing::HAIRLINE))
                        .child(strings.starter_templates),
                )
                .child(starter_chip(
                    "notes.editor.tpl.incident",
                    strings.template_incident,
                    strings.template_incident,
                    "incident",
                    "## Symptoms\n\n- \n\n## Diagnostics\n\n```sh\nsystemctl status {{service:nginx}}\njournalctl -u {{service:nginx}} -n {{lines:100}} --no-pager\n```\n\n## Mitigation\n\n- [ ] Verify error rate\n- [ ] Apply fix\n- [ ] Confirm recovery\n",
                    cx,
                ))
                .child(starter_chip(
                    "notes.editor.tpl.deploy",
                    strings.template_deploy,
                    strings.template_deploy,
                    "deploy",
                    "> [!WARNING]\n> Confirm backups and rollback tag before deploying.\n\n## Pre-flight\n\n- [ ] Check disk & memory (`df -h && free -h`)\n- [ ] Verify target version `{{version:latest}}`\n\n## Deploy\n\n```sh\ngit fetch --tags && git checkout {{version:latest}}\n```\n\n## Post-flight\n\n- [ ] Health check passes\n- [ ] Monitor logs for 5 minutes\n",
                    cx,
                ))
                .child(starter_chip(
                    "notes.editor.tpl.service",
                    strings.template_service,
                    strings.template_service,
                    "runbook",
                    "## Health Check\n\n```sh\nsystemctl is-active {{service:nginx}}\nss -tulpn | grep {{port:80}}\n```\n\n## Safe Reload\n\n```sh\nsystemctl reload {{service:nginx}}\n```\n",
                    cx,
                ))
        });

        let body_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .min_w_0()
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(if body_invalid {
                palette::DANGER
            } else {
                palette::BORDER_STRONG
            }))
            .bg(theme::swatch(palette::CANVAS))
            .overflow_hidden()
            .child(toolbar)
            .children(starter_bar)
            .child(body_content);

        let body = div()
            .debug_selector(|| "notes.editor.body".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(metrics.scale(NOTE_BODY_MIN_HEIGHT))
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(body_card)
            .when_some(editor.body_problem.as_ref(), |col, problem| {
                col.child(
                    div()
                        .debug_selector(|| "notes.editor.body_problem".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .whitespace_normal()
                        .child(SharedString::from(problem.clone())),
                )
            });

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "notes.editor".to_owned())
            .map(|column| match height {
                Some(height) => column.flex_none().h(height),
                None => column.flex_1().min_h_0(),
            })
            // Cmd/Ctrl+S and Cmd/Ctrl+Enter save from any field of the editor.
            .capture_key_down(cx.listener(Self::notes_save_shortcut))
            .child(top_bar)
            .child(fields)
            .child(body)
            .when(height.is_none(), |column| {
                column.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .pt(metrics.scale(spacing::HAIRLINE))
                        .border_t_1()
                        .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                        .child(self.notes_editor_footer(editor, cx)),
                )
            })
    }

    /// Cmd/Ctrl+S and Cmd/Ctrl+Enter save the draft; Cmd/Ctrl+B/I/E/K apply Markdown
    /// formatting when the body editor is focused. Preview toggling is dispatched via
    /// the configurable `notes.toggle_preview` keymap action.
    fn notes_save_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if (key == "s" || key == "enter")
            && modifiers.number_of_modifiers() == 1
            && modifiers.secondary()
        {
            cx.stop_propagation();
            self.save_note_editor(cx);
            return;
        }
        if modifiers.number_of_modifiers() == 1 && modifiers.secondary() {
            let fmt = match key {
                "b" => Some(MarkdownFormat::Bold),
                "i" => Some(MarkdownFormat::Italic),
                "e" => Some(MarkdownFormat::InlineCode),
                "k" => Some(MarkdownFormat::Link),
                _ => None,
            };
            if let Some(fmt) = fmt
                && let Some(body) = self.notes_panel.editor.as_ref().map(|e| e.body.clone())
                && body.read(cx).focus_handle().is_focused(window)
            {
                body.update(cx, |area, cx| area.apply_markdown_format(fmt, cx));
                cx.stop_propagation();
                cx.notify();
            }
        }
    }

    /// Under the editor: a refused save, the question before the draft is dropped,
    /// then the save shortcut, Cancel and Save. It never scrolls with the body.
    fn notes_editor_footer(&self, editor: &NoteEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let save_keys = if cfg!(target_os = "macos") {
            "⌘S"
        } else {
            "Ctrl+S"
        };
        let body_chars = editor.body.read(cx).text().chars().count();
        let near_limit = body_chars >= MAX_NOTE_BODY_CHARS.saturating_mul(85) / 100;
        let over_limit = body_chars > MAX_NOTE_BODY_CHARS;
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .debug_selector(|| "notes.editor.save_hint".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(components::kbd(save_keys, metrics))
                    .child(strings.save_hint),
            )
            .when(body_chars > 0, |row| {
                let count_text = copy::fill(
                    strings.body_chars_count,
                    &[
                        ("count", &body_chars.to_string()),
                        ("max", &MAX_NOTE_BODY_CHARS.to_string()),
                    ],
                );
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(if over_limit {
                            palette::DANGER
                        } else if near_limit {
                            palette::WARNING
                        } else {
                            palette::TEXT_MUTED
                        }))
                        .debug_selector(|| "notes.editor.char_count".to_owned())
                        .child(SharedString::from(count_text)),
                )
            })
            .child(div().flex_1())
            .child(
                components::button(strings.cancel, Variant::Ghost, metrics)
                    .id("notes.editor.cancel")
                    .debug_selector(|| "notes.editor.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_leave_editor(LeaveEditor::ToList, cx);
                    })),
            )
            .child(
                components::button(strings.save, Variant::Primary, metrics)
                    .id("notes.editor.save")
                    .debug_selector(|| "notes.editor.save".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.save_note_editor(cx);
                    })),
            );

        let leave_question = editor.confirm_leave.as_ref().map(|to| {
            let prompt = match to {
                LeaveEditor::ActivateSession(_) => strings.discard_prompt_session,
                LeaveEditor::OpenAi => strings.discard_prompt_ai,
                _ => strings.discard_prompt,
            };
            components::banner(Tone::Warning, metrics)
                .debug_selector(|| "notes.discard_confirm_bar".to_owned())
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(prompt),
                )
                .child(
                    components::compact_button(strings.discard_confirm, Variant::Danger, metrics)
                        .id("notes.discard.confirm")
                        .debug_selector(|| "notes.discard.confirm".to_owned())
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.notes_discard_draft(Some(window), cx);
                        })),
                )
                .child(
                    components::compact_button(strings.keep_editing, Variant::Ghost, metrics)
                        .id("notes.discard.keep")
                        .debug_selector(|| "notes.discard.keep".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.notes_keep_draft(cx);
                        })),
                )
        });

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "notes.editor.footer".to_owned())
            // With the keyboard on Save, Cancel or the question's buttons, the save
            // shortcut still saves: in the dialog this footer is outside the editor.
            .capture_key_down(cx.listener(Self::notes_save_shortcut))
            .when_some(editor.problem.as_ref(), |col, problem| {
                col.child(
                    components::banner(Tone::Danger, metrics)
                        .debug_selector(|| "notes.editor.problem".to_owned())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(problem.clone())),
                        ),
                )
            })
            .children(leave_question)
            .child(actions)
    }

    /// Opens one static Runbook state without saving or executing anything.
    #[cfg(feature = "ui-capture")]
    pub fn capture_notes_state(
        &mut self,
        state: crate::app::notes::NotesCaptureState,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use crate::app::notes::NotesCaptureState as State;

        if state == State::SideLongEdit {
            self.toggle_notes_side_panel(cx);
        } else {
            self.open_notes_tool(cx);
        }
        match state {
            State::LongEdit | State::SideLongEdit => {
                let id = self
                    .notes
                    .notes()
                    .iter()
                    .max_by_key(|note| note.body().len())
                    .map(Note::id)
                    .ok_or_else(|| "the long note fixture is empty".to_owned())?;
                self.notes_panel.selected = Some(id);
                self.open_edit_note(id, cx);
            }
            State::Empty | State::Browse => {}
            State::Edit | State::Dirty => {
                let id = self
                    .notes
                    .notes()
                    .first()
                    .map(Note::id)
                    .ok_or_else(|| "the note editor fixture is empty".to_owned())?;
                self.open_edit_note(id, cx);
                if state == State::Dirty {
                    if let Some(editor) = self.notes_panel.editor.as_ref() {
                        editor.body.update(cx, |body, cx| {
                            let changed =
                                format!("{}\n\nUnsaved capture-only addition.", body.text());
                            body.replace_all(&changed, cx);
                        });
                    }
                    self.notes_leave_editor(LeaveEditor::ToList, cx);
                }
            }
            State::Dangling => {
                self.notes_panel.scope_filter = NotesFilter::Dangling;
                self.ensure_selected_note();
                cx.notify();
            }
        }
        Ok(())
    }

    /// Whether the named static Runbook state is what the real dialog renders.
    #[cfg(feature = "ui-capture")]
    pub fn capture_notes_ready(
        &self,
        state: crate::app::notes::NotesCaptureState,
        cx: &App,
    ) -> Result<(), String> {
        use crate::app::notes::NotesCaptureState as State;

        if state == State::SideLongEdit {
            if !self.notes_side_panel_drawn() {
                return Err("the Runbook side panel is not on screen".to_owned());
            }
        } else if self.capture_overlay() != Some("notes") {
            return Err("the Runbook dialog is not open".to_owned());
        }
        match state {
            State::LongEdit | State::SideLongEdit => match self.notes_panel.editor.as_ref() {
                Some(editor) if editor.is_dirty(cx) => {
                    Err("the long note editor is unexpectedly dirty".to_owned())
                }
                Some(editor) if editor.body.read(cx).text().lines().count() < 40 => {
                    Err("the editor did not load the long note".to_owned())
                }
                Some(_) => Ok(()),
                None => Err("the long note editor is not open".to_owned()),
            },
            State::Empty if self.notes.notes().is_empty() => Ok(()),
            State::Empty => Err("the empty Runbook fixture contains notes".to_owned()),
            State::Browse if self.filtered_notes().len() >= 3 => Ok(()),
            State::Browse => Err("the Runbook master-detail fixture has too few rows".to_owned()),
            State::Edit => match self.notes_panel.editor.as_ref() {
                Some(editor) if !editor.is_dirty(cx) => Ok(()),
                Some(_) => Err("the clean editor fixture is unexpectedly dirty".to_owned()),
                None => Err("the note editor is not open".to_owned()),
            },
            State::Dirty => match self.notes_panel.editor.as_ref() {
                Some(editor) if editor.is_dirty(cx) && editor.confirm_leave.is_some() => Ok(()),
                Some(_) => Err("the dirty editor has no leave confirmation".to_owned()),
                None => Err("the dirty note editor is not open".to_owned()),
            },
            State::Dangling => {
                let visible = self.filtered_notes();
                if visible.is_empty() || visible.iter().any(|note| !self.note_is_dangling(note)) {
                    Err("the dangling filter is not showing only dangling notes".to_owned())
                } else {
                    Ok(())
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn notes_book_for_test(&self) -> &shellune_core::NoteBook {
        self.notes.book()
    }

    #[cfg(test)]
    pub(crate) fn notes_create_for_test(
        &mut self,
        title: &str,
        tags: Vec<String>,
        scope: NoteScope,
        body: &str,
        cx: &mut Context<Self>,
    ) -> Result<NoteId, crate::app::notes::NoteSaveError> {
        let id = self.notes.create(title, tags, scope, body)?;
        self.notes_panel.selected = Some(id);
        cx.notify();
        Ok(id)
    }

    /// The note the detail pane draws, resolved the way the page resolves it.
    #[cfg(test)]
    pub(crate) fn drawn_note_for_test(&self) -> Option<NoteId> {
        let visible = self.filtered_notes();
        self.active_note_in(&visible).map(Note::id)
    }

    /// Types `text` into the notes search field, as a person would.
    #[cfg(test)]
    pub(crate) fn notes_search_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.ensure_notes_search_field(cx);
        if let Some(field) = self.notes_panel.search.clone() {
            field.update(cx, |field, cx| field.set_text(text.to_owned(), cx));
        }
    }

    /// The text in the notes search field, for a test.
    #[cfg(test)]
    pub(crate) fn notes_search_text_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.notes_panel
            .search
            .as_ref()
            .map(|field| field.read(cx).text().to_owned())
    }

    #[cfg(test)]
    pub(crate) fn notes_select_for_test(&mut self, id: NoteId, cx: &mut Context<Self>) {
        self.notes_panel.selected = Some(id);
        // In the side panel's single column, choosing a note opens its page.
        if self.notes_side_panel_drawn() {
            self.notes_panel.side_detail = Some(id);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn note_is_dangling_for_test(&self, id: NoteId) -> bool {
        self.notes
            .get(id)
            .is_some_and(|note| self.note_is_dangling(note))
    }

    #[cfg(test)]
    pub(crate) fn notes_search_placeholder_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.notes_panel
            .search
            .as_ref()
            .map(|field| field.read(cx).placeholder().to_owned())
    }

    #[cfg(test)]
    pub(crate) fn open_notes_editor_for_test(&mut self, cx: &mut Context<Self>) {
        self.open_new_note_tool(cx);
    }

    /// Whether the notes side panel is drawn beside a terminal now, for a test.
    #[cfg(test)]
    pub(crate) fn notes_side_panel_drawn_for_test(&self) -> bool {
        self.notes_side_panel_drawn()
    }

    /// Whether the session's notes side panel is open, for a test.
    #[cfg(test)]
    pub(crate) fn notes_side_panel_open_for_test(&self) -> bool {
        self.session_side_panel == Some(super::SessionSidePanel::Notes)
    }

    /// The scope the notes list is narrowed to, for a test.
    #[cfg(test)]
    pub(crate) fn notes_scope_filter_for_test(&self) -> NotesFilter {
        self.notes_panel.scope_filter.clone()
    }

    /// Whether the note editor is open, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_open_for_test(&self) -> bool {
        self.notes_panel.editor.is_some()
    }

    /// Whether the editor asks before its unsaved changes are dropped, for a test.
    #[cfg(test)]
    pub(crate) fn notes_leave_question_for_test(&self) -> Option<LeaveEditor> {
        self.notes_panel
            .editor
            .as_ref()
            .and_then(|editor| editor.confirm_leave.clone())
    }

    /// The editor's body text, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_body_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.notes_panel
            .editor
            .as_ref()
            .map(|editor| editor.body.read(cx).text().to_owned())
    }

    /// Replaces the editor's body, as typing it would, for a test.
    #[cfg(test)]
    pub(crate) fn notes_set_editor_body_for_test(&self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            editor
                .body
                .update(cx, |body, cx| body.set_text_for_test(text, cx));
        }
    }

    /// The editor body's scroll offset, how far it scrolls, and its viewport, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_body_scroll_for_test(
        &self,
        cx: &gpui::App,
    ) -> Option<(Pixels, Pixels, gpui::Bounds<Pixels>)> {
        self.notes_panel
            .editor
            .as_ref()
            .map(|editor| editor.body.read(cx).scroll_for_test())
    }

    /// Gives the keyboard to the editor's body, for a test.
    #[cfg(test)]
    pub(crate) fn focus_notes_editor_body_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            window.focus(editor.body.read(cx).focus_handle());
        }
    }

    /// The reader title's text as last drawn, for a test.
    #[cfg(test)]
    pub(crate) fn notes_detail_title_layout_for_test(&self) -> Option<gpui::TextLayout> {
        self.notes_panel.detail_title_layout.borrow().clone()
    }

    /// Gives the keyboard to the editor's title field, for a test.
    #[cfg(test)]
    pub(crate) fn focus_notes_editor_title_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            window.focus(editor.title.read(cx).focus_handle());
        }
    }

    /// Opens the editor's scope picker as a press on its trigger does, for a test.
    #[cfg(test)]
    pub(crate) fn open_notes_editor_scope_picker_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::notes_for(self.workspace.locale());
        let count = self
            .notes_scope_choices("notes.editor.scope", strings.scope_global, None)
            .0
            .len();
        self.toggle_picker(PickerKind::NotesEditorScope, count, window, cx);
    }

    /// The editor's field rows as laid out before scrolling, the region they scroll
    /// in, and its offset, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_fields_for_test(&self) -> Option<NotesEditorFieldsForTest> {
        let scroll = &self.notes_panel.editor.as_ref()?.fields_scroll;
        let rows = (0..3)
            .filter_map(|row| scroll.bounds_for_item(row))
            .collect();
        Some((scroll.bounds(), rows, scroll.offset()))
    }

    /// The open note editor's current `(title, tags, body)`, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_values_for_test(
        &self,
        cx: &gpui::App,
    ) -> Option<(String, String, String)> {
        let editor = self.notes_panel.editor.as_ref()?;
        Some((
            editor.title.read(cx).text().to_owned(),
            format_tags_input(&editor.effective_tags(cx)),
            editor.body.read(cx).text().to_owned(),
        ))
    }

    /// The open note editor's committed tag chips, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_tag_chips_for_test(&self) -> Option<Vec<String>> {
        self.notes_panel
            .editor
            .as_ref()
            .map(|editor| editor.tag_chips.clone())
    }

    /// Sets the editor's title text, for a test.
    #[cfg(test)]
    pub(crate) fn notes_set_editor_title_for_test(&self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            editor
                .title
                .update(cx, |field, cx| field.set_text(text.to_owned(), cx));
        }
    }

    /// Sets the editor's tag input text, for a test.
    #[cfg(test)]
    pub(crate) fn notes_set_editor_tags_input_for_test(&self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            editor
                .tags
                .update(cx, |field, cx| field.set_text(text.to_owned(), cx));
        }
    }

    /// Reads the editor's current uncommitted tag input text, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_tags_input_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.notes_panel
            .editor
            .as_ref()
            .map(|editor| editor.tags.read(cx).text().to_owned())
    }

    /// Focuses the editor's tag input field, for a test.
    #[cfg(test)]
    pub(crate) fn focus_notes_editor_tags_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            window.focus(editor.tags.read(cx).focus_handle());
        }
    }

    /// Whether the editor's body is currently in monospace mode, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_monospace_for_test(&self, cx: &gpui::App) -> Option<bool> {
        self.notes_panel
            .editor
            .as_ref()
            .map(|editor| editor.monospace && editor.body.read(cx).monospace())
    }

    /// Active editor mode, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_mode_for_test(&self) -> Option<NoteEditorMode> {
        self.notes_panel.editor.as_ref().map(|editor| editor.mode)
    }

    /// Field-level invalid flags `(title_invalid, tags_invalid, body_invalid)` on the open editor.
    #[cfg(test)]
    pub(crate) fn notes_editor_invalid_fields_for_test(
        &self,
        cx: &gpui::App,
    ) -> Option<(bool, bool, bool)> {
        let editor = self.notes_panel.editor.as_ref()?;
        Some((
            editor.title_problem.is_some(),
            editor.tags_problem.is_some(),
            editor.body_problem.is_some() && editor.body.read(cx).invalid(),
        ))
    }

    /// Active tag filter in the notes panel, for a test.
    #[cfg(test)]
    pub(crate) fn notes_tag_filter_for_test(&self) -> Option<String> {
        self.notes_panel.tag_filter.clone()
    }

    /// Active sort order in the notes panel, for a test.
    #[cfg(test)]
    pub(crate) fn notes_sort_for_test(&self) -> NotesSort {
        self.notes_panel.sort
    }

    /// Ordered visible note IDs in the notes panel, for a test.
    #[cfg(test)]
    pub(crate) fn notes_visible_ids_for_test(&self) -> Vec<NoteId> {
        self.filtered_notes().into_iter().map(Note::id).collect()
    }

    /// Whether the narrow side-panel list is collapsed, for a test.
    #[cfg(test)]
    pub(crate) fn notes_side_detail_for_test(&self) -> Option<NoteId> {
        self.notes_panel.side_detail
    }

    /// Whether the `{{var}}` parameter-fill dialog is currently open, for a test.
    #[cfg(test)]
    pub(crate) fn notes_template_fill_open_for_test(&self) -> bool {
        self.notes_panel.template_fill.is_some()
    }

    /// Sets one parameter value inside the open `{{var}}` dialog by index, for a test.
    #[cfg(test)]
    pub(crate) fn notes_set_template_var_for_test(
        &self,
        index: usize,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.notes_panel.template_fill.as_ref()
            && let Some(field) = dialog.fields.get(index)
        {
            field.update(cx, |f, cx| f.set_text(value.to_owned(), cx));
        }
    }

    /// Reads every parameter field value inside the open `{{var}}` dialog, for a test.
    #[cfg(test)]
    pub(crate) fn notes_template_var_values_for_test(&self, cx: &gpui::App) -> Vec<String> {
        self.notes_panel
            .template_fill
            .as_ref()
            .map(|dialog| {
                dialog
                    .fields
                    .iter()
                    .map(|f| f.read(cx).text().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resets checked Markdown task items on `id`, for a test.
    #[cfg(test)]
    pub(crate) fn notes_reset_tasks_for_test(&mut self, id: NoteId, cx: &mut Context<Self>) {
        self.reset_note_tasks(id, cx);
    }

    /// Exports a note directly to `path`, for a test.
    #[cfg(test)]
    pub(crate) fn notes_export_to_path_for_test(
        &mut self,
        id: NoteId,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.export_note_to_path(id, path, cx)
    }

    /// Whether the standalone notes modal is wide enough for editor Split mode, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_split_available_for_test(&self, window: &Window) -> bool {
        self.notes_editor_split_available(window)
    }

    /// Triggers every `NoteProblem` field mapping helper directly, for a test.
    #[cfg(test)]
    pub(crate) fn notes_apply_problem_for_test(
        &mut self,
        problem: &NoteProblem,
        cx: &mut Context<Self>,
    ) {
        self.apply_note_problem(problem, cx);
    }
}

/// Which editor field a [`NoteProblem`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoteProblemField {
    Title,
    Tags,
    Body,
    General,
}

fn note_problem_field(problem: &NoteProblem) -> NoteProblemField {
    match problem {
        NoteProblem::EmptyTitle
        | NoteProblem::TitleTooLong { .. }
        | NoteProblem::ControlCharacterInTitle => NoteProblemField::Title,
        NoteProblem::TooManyTags { .. }
        | NoteProblem::EmptyTag
        | NoteProblem::TagTooLong { .. }
        | NoteProblem::ControlCharacterInTag => NoteProblemField::Tags,
        NoteProblem::BodyTooLong { .. } => NoteProblemField::Body,
        NoteProblem::Unknown { .. } => NoteProblemField::General,
    }
}

/// Validates and appends one tag chip, deduplicating case-insensitively and enforcing
/// [`MAX_NOTE_TAGS`] and [`check_tag`].
fn add_tag_chip(chips: &mut Vec<String>, raw: &str) -> Result<(), NoteProblem> {
    check_note_tag(raw)?;
    let trimmed = raw.trim().to_owned();
    if chips
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
    {
        return Ok(());
    }
    if chips.len() >= MAX_NOTE_TAGS {
        return Err(NoteProblem::TooManyTags { max: MAX_NOTE_TAGS });
    }
    chips.push(trimmed);
    Ok(())
}

/// Normalizes heading/title text for duplicate `# H1` detection (trim + collapse whitespace + lowercase).
fn normalized_heading_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Omits a leading `# H1` block when its plain text matches `title` (trimmed, case-insensitive, R6).
///
/// Code block indices (`MdBlock::Code(block).index`) and task line numbers (`task_line`) are
/// stored on each block independently, so removing a leading heading never disturbs them.
fn strip_duplicate_leading_h1(title: &str, mut blocks: Vec<MdBlock>) -> Vec<MdBlock> {
    let title_key = normalized_heading_key(title);
    if title_key.is_empty() {
        return blocks;
    }
    let duplicate = matches!(
        blocks.first(),
        Some(MdBlock::Heading { level: 1, inlines })
            if normalized_heading_key(
                &inlines.iter().map(MdInline::plain_text).collect::<String>(),
            ) == title_key
    );
    if duplicate {
        blocks.remove(0);
    }
    blocks
}

/// Parses `body` into Markdown blocks with any duplicate leading `# H1` matching `title` removed.
fn note_blocks_for_display(title: &str, body: &str) -> Vec<MdBlock> {
    strip_duplicate_leading_h1(title, parse_markdown(body))
}

/// Formats a Runbook note as a standalone Markdown document for Copy Markdown / Export `.md` (R6).
fn format_note_markdown(note: &Note) -> String {
    let title = note.title().trim();
    let body = note.body();
    if body.trim().is_empty() {
        return format!("# {title}\n");
    }
    let parsed = parse_markdown(body);
    let has_matching_h1 = matches!(
        parsed.first(),
        Some(MdBlock::Heading { level: 1, inlines })
            if normalized_heading_key(
                &inlines.iter().map(MdInline::plain_text).collect::<String>(),
            ) == normalized_heading_key(title)
    );
    if has_matching_h1 {
        body.to_owned()
    } else {
        format!("# {title}\n\n{body}")
    }
}

/// Builds a filesystem-safe `.md` default filename from a note title.
fn default_note_export_name(title: &str) -> String {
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

/// The editor's field-scroll region, its rows before scrolling, and its offset.
#[cfg(test)]
pub(crate) type NotesEditorFieldsForTest = (
    gpui::Bounds<Pixels>,
    Vec<gpui::Bounds<Pixels>>,
    gpui::Point<Pixels>,
);

/// What a row of the side panel's group, host, and tag drop-down narrows the notes to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SideFilterPick {
    Dangling,
    Group(GroupPath),
    Host(HostId),
    Tag(String),
}

/// What a row of the More menu of a note on the side panel's own page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SideDetailAction {
    Pin,
    CopyMarkdown,
    Duplicate,
    Export,
    ResetTasks,
    Delete,
}

/// How the list and the open note share the space they are drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotesFit {
    /// Side by side in the notes dialog: each column fills the height it is given.
    Columns,
    /// Stacked in a narrow notes dialog: each is capped and scrolls.
    Stacked,
    /// Stacked in the session side panel: the note takes the height the list leaves.
    SidePanel,
}

/// The words a list row shows for a note's body: the first text of it without the
/// Markdown marks (suppressing a leading `# H1` that repeats `title`), or the first
/// line of its first code block when it has no text (R6).
fn note_excerpt(title: &str, body: &str) -> Option<String> {
    let blocks = note_blocks_for_display(title, body);
    let text = blocks
        .iter()
        .find_map(|block| {
            let inlines = match block {
                MdBlock::Heading { inlines, .. }
                | MdBlock::Paragraph(inlines)
                | MdBlock::Quote(inlines)
                | MdBlock::Callout { inlines, .. }
                | MdBlock::ListItem { inlines, .. } => inlines,
                _ => return None,
            };
            let words: String = inlines.iter().map(MdInline::plain_text).collect();
            let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
            (!line.is_empty()).then_some(line)
        })
        .or_else(|| {
            blocks.iter().find_map(|block| match block {
                MdBlock::Code(code) => code
                    .code
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned),
                _ => None,
            })
        })?;
    if text.chars().count() <= EXCERPT_CHARS {
        return Some(text);
    }
    let mut cut: String = text.chars().take(EXCERPT_CHARS).collect();
    cut.push('…');
    Some(cut)
}

#[cfg(test)]
mod tests {
    use shellune_core::{MAX_NOTE_TAGS, Note, NoteProblem, NoteScope};

    use super::{
        NoteProblemField, add_tag_chip, default_note_export_name, format_note_markdown,
        note_blocks_for_display, note_excerpt, note_problem_field,
    };

    #[test]
    fn an_excerpt_is_the_first_text_without_its_marks_and_suppresses_duplicate_h1() {
        assert_eq!(
            note_excerpt(
                "Different title",
                "# Nginx 502\n\nCheck **upstream** with `curl`."
            )
            .as_deref(),
            Some("Nginx 502")
        );
        assert_eq!(
            note_excerpt(
                "Nginx 502",
                "# Nginx 502\n\nCheck **upstream** with `curl`."
            )
            .as_deref(),
            Some("Check upstream with curl.")
        );
        assert_eq!(
            note_excerpt("nginx  502", "# NGINX 502\n\n```sh\ndf -h\n```\n").as_deref(),
            Some("df -h")
        );
        assert_eq!(
            note_excerpt("Disk", "\n\n```sh\n\ndf -h\n```\n").as_deref(),
            Some("df -h")
        );
        assert_eq!(note_excerpt("Empty", "   \n"), None);
        let long = "word ".repeat(80);
        let cut = note_excerpt("Long", &long).expect("an excerpt");
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), super::EXCERPT_CHARS + 1);
    }

    #[test]
    fn duplicate_h1_suppression_keeps_code_block_indices_and_formats_export() {
        let note = Note::new(
            "Nginx 502",
            Vec::<String>::new(),
            NoteScope::Global,
            "# Nginx 502\n\n- [ ] Check socket\n\n```sh\nnginx -t\n```",
            100,
        )
        .expect("valid note");
        let blocks = note_blocks_for_display(note.title(), note.body());
        assert_eq!(blocks.len(), 2, "leading duplicate H1 is omitted");
        assert_eq!(format_note_markdown(&note), note.body());

        let plain = Note::new(
            "Disk triage",
            Vec::<String>::new(),
            NoteScope::Global,
            "Run `df -h`.",
            100,
        )
        .expect("valid note");
        assert_eq!(
            format_note_markdown(&plain),
            "# Disk triage\n\nRun `df -h`."
        );
        assert_eq!(
            default_note_export_name("Nginx 502 / Prod!"),
            "Nginx-502-Prod.md"
        );
        assert_eq!(default_note_export_name("///"), "runbook-note.md");
    }

    #[test]
    fn tag_chips_deduplicate_and_enforce_limits_and_every_problem_maps_to_field() {
        let mut chips = Vec::new();
        add_tag_chip(&mut chips, "ops").expect("add ops");
        add_tag_chip(&mut chips, "OPS").expect("case-insensitive dedup");
        assert_eq!(chips, vec!["ops"]);
        assert!(matches!(
            add_tag_chip(&mut chips, "   "),
            Err(NoteProblem::EmptyTag)
        ));
        for i in 1..MAX_NOTE_TAGS {
            add_tag_chip(&mut chips, &format!("t{i}")).expect("within limit");
        }
        assert!(matches!(
            add_tag_chip(&mut chips, "overflow"),
            Err(NoteProblem::TooManyTags { .. })
        ));

        assert_eq!(
            note_problem_field(&NoteProblem::EmptyTitle),
            NoteProblemField::Title
        );
        assert_eq!(
            note_problem_field(&NoteProblem::TitleTooLong { max: 120 }),
            NoteProblemField::Title
        );
        assert_eq!(
            note_problem_field(&NoteProblem::ControlCharacterInTitle),
            NoteProblemField::Title
        );
        assert_eq!(
            note_problem_field(&NoteProblem::EmptyTag),
            NoteProblemField::Tags
        );
        assert_eq!(
            note_problem_field(&NoteProblem::TagTooLong { max: 32 }),
            NoteProblemField::Tags
        );
        assert_eq!(
            note_problem_field(&NoteProblem::TooManyTags { max: 16 }),
            NoteProblemField::Tags
        );
        assert_eq!(
            note_problem_field(&NoteProblem::ControlCharacterInTag),
            NoteProblemField::Tags
        );
        assert_eq!(
            note_problem_field(&NoteProblem::BodyTooLong { max: 64_000 }),
            NoteProblemField::Body
        );
        assert_eq!(
            note_problem_field(&NoteProblem::Unknown {
                id: shellune_core::NoteId::new(),
            }),
            NoteProblemField::General
        );
    }
}
