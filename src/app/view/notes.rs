//! Runbook notes UI: standalone modal manager (`Tool::Notes`) and session
//! right-side docked panel (`SessionSidePanel::Notes`), supporting Global/Host/Group
//! scopes, search and tag filtering, dangling scope notice and rebinding,
//! plaintext non-secret warning, Markdown code block Insert/Confirm-Run actions,
//! and explicit Attach-to-AI handoff (R1, R2, R3, R4).

use std::collections::BTreeSet;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, FontWeight, KeyDownEvent, Pixels, SharedString, Stateful, Window, div, px,
};

use shellune_core::{
    GroupPath, HostId, MdBlock, MdInline, Note, NoteId, NoteScope, SessionKind, parse_markdown,
};

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::markdown::render_markdown;
use crate::app::nav::Destination;
use crate::app::notes::{
    EditorSnapshot, LeaveEditor, NoteEditor, NotesEntry, NotesFilter, format_tags_input, now_unix,
    parse_tags_input,
};
use crate::app::terminal::SnippetOffer;
use crate::app::text_area::TextArea;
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
const NOTES_EDITOR_CHROME: f32 = 184.0;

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
                self.notes_panel.reset_transient();
            }
            if self.session_side_panel == Some(super::SessionSidePanel::Notes) {
                self.session_side_panel = None;
            }
            self.ai_panel.strip_note_chips();
            if matches!(
                self.open_picker_kind(),
                Some(super::shell::PickerKind::AiAppendNote(_))
            ) {
                self.open_picker = None;
            }
            self.mcp_cancel_note_approvals();
        }
        let _ = self.persist_preferences();
        cx.notify();
    }

    /// Opens the standalone Runbook notes modal tool (R2).
    ///
    /// An edited draft is not dropped for a fresh list: it is shown with the
    /// question, and the list opens once the draft is discarded (ADR-5).
    pub fn open_notes_tool(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        if self.notes_ask_before(LeaveEditor::OpenList(NotesEntry::Tool), cx) {
            return;
        }
        self.open_notes_list_now(NotesEntry::Tool, cx);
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
                self.open_tool(Tool::Notes, cx);
            }
            NotesEntry::SidePanel => {
                self.notes_close_files_for_side_panel(cx);
                self.notes_panel.scope_filter = NotesFilter::Session;
                self.ensure_selected_note();
                self.session_side_panel = Some(super::SessionSidePanel::Notes);
                cx.notify();
            }
        }
    }

    /// The files view and the notes side panel share the session's side: the files
    /// close for the notes.
    fn notes_close_files_for_side_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.active
            && self.files.is_open(session_id)
        {
            self.toggle_files(session_id, cx);
        }
    }

    /// Whether the note editor is on screen: in the notes dialog, or in the session's
    /// notes side panel as it is drawn now.
    pub(super) fn notes_editor_shown(&self) -> bool {
        self.notes_panel.editor.is_some()
            && (self.tool == Some(Tool::Notes) || self.notes_side_panel_drawn())
    }

    /// Whether the note editor holds unsaved changes.
    pub(super) fn notes_draft_dirty(&self, cx: &App) -> bool {
        self.notes_panel
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx))
    }

    /// Asks before `to` would drop an edited draft: the draft is brought back on
    /// screen - into the notes dialog when nothing shows it - with the inline
    /// question, and `to` waits for "Discard". The first way out asked for is the
    /// one that waits. Returns whether the caller must stop here.
    pub(super) fn notes_ask_before(&mut self, to: LeaveEditor, cx: &mut Context<Self>) -> bool {
        if !self.notes_draft_dirty(cx) {
            return false;
        }
        if !self.notes_editor_shown() {
            self.ensure_notes_search_field(cx);
            self.open_tool(Tool::Notes, cx);
        }
        if let Some(editor) = self.notes_panel.editor.as_mut()
            && editor.confirm_leave.is_none()
        {
            editor.confirm_leave = Some(to);
        }
        cx.notify();
        true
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
            // Tools take the place of the notes dialog and cover the side panel.
            Destination::Transfers | Destination::Forwards => true,
            // A page change leaves the dialog over the new page; the side panel is
            // drawn only where the session's terminal is.
            Destination::Sessions => {
                self.tool != Some(Tool::Notes) && !self.shows_terminal(Destination::LocalShells)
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
            && self.shows_terminal(self.workspace.destination())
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

    /// Opens the Runbook notes manager directly on a blank new-note editor (R2).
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
        self.open_tool(Tool::Notes, cx);
    }

    /// Opens or closes the Runbook notes session side panel (R2).
    ///
    /// Coming from the AI panel with an edited draft kept behind it, the panel shows
    /// that draft and asks before a fresh list replaces it (ADR-5).
    pub fn toggle_notes_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        if self.session_side_panel == Some(super::SessionSidePanel::Notes) {
            self.notes_close_side_panel(cx);
            return;
        }
        if self.notes_draft_dirty(cx) {
            self.notes_close_files_for_side_panel(cx);
            self.ensure_notes_search_field(cx);
            self.session_side_panel = Some(super::SessionSidePanel::Notes);
            self.notes_ask_before(LeaveEditor::OpenList(NotesEntry::SidePanel), cx);
            return;
        }
        self.open_notes_list_now(NotesEntry::SidePanel, cx);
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
        let in_side_panel = self.tool != Some(Tool::Ai)
            && self.shows_terminal(self.workspace.destination())
            && self.active.is_some();
        if self.notes_draft_dirty(cx) {
            if in_side_panel {
                self.notes_close_files_for_side_panel(cx);
                self.ensure_notes_search_field(cx);
                self.session_side_panel = Some(super::SessionSidePanel::Notes);
            } else {
                self.open_tool(Tool::Notes, cx);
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
            self.notes_close_files_for_side_panel(cx);
            if self.tool == Some(Tool::Ai) || self.tool == Some(Tool::Notes) {
                self.tool = None;
            }
            self.session_side_panel = Some(super::SessionSidePanel::Notes);
        } else {
            self.open_tool(Tool::Notes, cx);
        }
        cx.notify();
    }

    /// Creates a new note from an AI reply and opens it in the notes panel (R3).
    #[cfg_attr(not(test), allow(dead_code))]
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
                self.toast_with_action(
                    Tone::Positive,
                    copy::notes_for(locale).toast_saved,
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

    fn ensure_notes_search_field(&mut self, cx: &mut Context<Self>) {
        if self.notes_panel.search.is_some() {
            return;
        }
        let placeholder = copy::notes_for(self.workspace.locale()).search_placeholder;
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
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
            | SessionKind::Serial { host } => Some(*host),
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
        let title_field =
            cx.new(|cx| TextField::with_text(strings.field_title_placeholder, title, cx));
        let tags_field =
            cx.new(|cx| TextField::with_text(strings.field_tags_placeholder, tags, cx));
        let body_area = cx.new(|cx| {
            // The body takes the height the editor leaves it and scrolls inside.
            let mut area = TextArea::new(body, least, cx);
            area.set_fills_height(true, cx);
            area.set_placeholder(strings.field_body_placeholder, cx);
            area
        });
        // Wire full Tab / Shift+Tab focus flow across title -> tags -> body (R2).
        {
            let tags_next = tags_field.downgrade();
            let body_prev = body_area.downgrade();
            title_field.update(cx, |field, _cx| {
                field.on_tab(move |shift, window, app| {
                    if shift {
                        if let Some(target) = body_prev.upgrade() {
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
            let title_prev = title_field.downgrade();
            let body_next = body_area.downgrade();
            tags_field.update(cx, |field, _cx| {
                field.on_tab(move |shift, window, app| {
                    if shift {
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
            });
            let tags_prev = tags_field.downgrade();
            body_area.update(cx, |area, _cx| {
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
        // A title typed after a refused save takes the refusal back.
        cx.observe(&title_field, |this, field, cx| {
            let filled = !field.read(cx).text().trim().is_empty();
            let Some(editor) = this.notes_panel.editor.as_mut() else {
                return;
            };
            if editor.title == field && editor.title_missing && filled {
                editor.title_missing = false;
                field.update(cx, |field, cx| field.set_invalid(false, cx));
                cx.notify();
            }
        })
        .detach();
        // The baseline is what the fields hold, not the stored text: the body area
        // turns CRLF and CR into LF, and an untouched note must not look edited.
        let original = EditorSnapshot {
            title: title_field.read(cx).text().to_owned(),
            tags: parse_tags_input(tags_field.read(cx).text()),
            scope: scope.clone(),
            body: body_area.read(cx).text().to_owned(),
        };
        self.notes_panel.pending_delete = None;
        self.markdown_selection.clear();
        self.notes_panel.editor = Some(NoteEditor {
            id,
            title: title_field,
            tags: tags_field,
            scope,
            body: body_area,
            problem: None,
            original,
            title_missing: false,
            confirm_leave: None,
            fields_scroll: gpui::ScrollHandle::new(),
            fields_revealed: std::rc::Rc::new(std::cell::Cell::new(None)),
        });
        self.focus_note_title_pending = true;
        cx.notify();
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
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        // A blank title is said at the title field, before anything is written.
        if editor.title.read(cx).text().trim().is_empty() {
            editor.title_missing = true;
            editor.confirm_leave = None;
            editor
                .title
                .update(cx, |field, cx| field.set_invalid(true, cx));
            cx.notify();
            return;
        }
        let id = editor.id;
        let title = editor.title.read(cx).text().to_owned();
        let tags = parse_tags_input(editor.tags.read(cx).text());
        let scope = editor.scope.clone();
        let body = editor.body.read(cx).text().to_owned();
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
                self.notes_panel.editor = None;
                self.notes_panel.selected = Some(saved_id);
                self.toast(
                    Tone::Positive,
                    copy::notes_for(locale).toast_saved,
                    None,
                    cx,
                );
            }
            Err(error) => {
                if let Some(editor) = self.notes_panel.editor.as_mut() {
                    editor.problem = Some(error.text(locale));
                }
            }
        }
        cx.notify();
    }

    fn delete_note_confirmed(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        match self.notes.remove(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.notes_panel.pending_delete = None;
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
        let tag = self.notes_panel.tag_filter.as_deref();
        base.into_iter()
            .filter(|note| note.matches_query(query))
            .filter(|note| tag.is_none_or(|t| note.has_tag(t)))
            .collect()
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
        let shared = copy::shared_for(self.workspace.locale());
        let dock_button = self.can_dock_side_panel(cx).then(|| {
            components::compact_button("", Variant::Ghost, metrics)
                .id("notes.modal.dock")
                .debug_selector(|| "notes.modal.dock".to_owned())
                .gap(metrics.scale(spacing::HAIRLINE))
                .tooltip(components::tooltip(shared.dock_panel_hint))
                .child(icons::icon(
                    Icon::Sidebar,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_SECONDARY),
                ))
                .child(shared.dock_panel)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.dock_modal_to_side_panel(super::SessionSidePanel::Notes, cx);
                }))
                .into_any_element()
        });
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::File),
            strings.title.to_owned(),
            editing.is_none().then(|| strings.subtitle.to_owned()),
            dock_button,
            "notes.close",
            cx,
            guarded,
        );
        let content = self.notes_body(
            false,
            self.notes_split_height(window),
            Some(self.notes_editor_height(window)),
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
                    .pb(metrics.scale(spacing::LOOSE))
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
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .p(metrics.scale(spacing::SNUG))
                    .child(self.notes_body(true, None, None, cx)),
            )
    }

    /// The notes page: banners, the search and the filters, then the list and the
    /// open note - beside each other at `split` height, or stacked - or the editor.
    fn notes_body(
        &self,
        in_side_panel: bool,
        split: Option<Pixels>,
        editor_height: Option<Pixels>,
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
            return root.child(self.notes_editor_view(editor, editor_height, cx));
        }

        // Up and Down walk the list whether the search or the list has the keyboard.
        if let Some(focus) = self.notes_panel.focus.as_ref() {
            root = root.track_focus(focus).on_key_down(cx.listener(
                |this, event: &KeyDownEvent, _window, cx| {
                    this.notes_list_key(event, cx);
                },
            ));
        }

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
        toolbar = toolbar.child(
            components::compact_button_with_state(
                strings.new_note,
                Variant::Primary,
                if self.notes.can_write() {
                    ControlState::Resting
                } else {
                    ControlState::Disabled
                },
                metrics,
            )
            .id("notes.new")
            .debug_selector(|| "notes.new".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes_start_new(cx);
            })),
        );
        root = root.child(toolbar).child(self.notes_filter_bar(cx));

        let visible = self.filtered_notes();
        if visible.is_empty() {
            return root.child(self.notes_empty_state(cx));
        }
        let fit = match (split, in_side_panel) {
            (Some(_), _) => NotesFit::Columns,
            (None, true) => NotesFit::SidePanel,
            (None, false) => NotesFit::Stacked,
        };
        let list = self.notes_list(&visible, fit, cx);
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

    /// Opens a blank editor scoped to the active session's host.
    fn notes_start_new(&mut self, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let scope = self.default_scope_for_active_session();
        self.start_note_editor(None, scope, "", "", "", cx);
    }

    /// Up and Down move the selection through the visible notes and bring the
    /// selected row into view.
    fn notes_list_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        let down = match event.keystroke.key.as_str() {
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

    /// The filters: the scope as one row of segments, then the group and the tag as
    /// drop-downs that keep one control however many groups and tags there are.
    fn notes_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let filter = self.notes_panel.scope_filter.clone();

        let mut segments = components::segmented(metrics);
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
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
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
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.empty".to_owned())
            .child(
                div()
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
    /// session's side panel, every note in the dialog.
    fn notes_base_scope(&self) -> NotesFilter {
        if self.tool != Some(Tool::Notes)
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
            .when(fit == NotesFit::Columns, |list| list.h_full().min_h_0())
            .when(fit != NotesFit::Columns, |list| {
                list.flex_none().max_h(metrics.scale(NOTE_LIST_MAX_HEIGHT))
            })
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.list_scroll);
        for (idx, note) in visible.iter().enumerate() {
            list = list.child(self.note_row(idx, note, now, cx));
        }
        list
    }

    /// One row of the list: the title and when it changed, an excerpt of the body,
    /// then the scope and the first tags.
    fn note_row(&self, idx: usize, note: &Note, now: u64, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let id = note.id();
        let selected = self.notes_panel.selected == Some(id);
        let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
        let excerpt = note_excerpt(note.body()).unwrap_or_else(|| strings.no_body.to_owned());
        let updated = copy::relative_time(note.updated_unix(), now, locale);

        let mut marks = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .child(components::chip_within(scope_label, scope_tone, metrics));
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
                if let Some(focus) = this.notes_panel.focus.clone() {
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
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .flex_1()
            .min_w(metrics.scale(NOTE_HEADING_MIN_WIDTH))
            .gap(metrics.scale(spacing::TIGHT))
            .child(components::chip_within(scope_label, scope_tone, metrics))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "notes.detail.updated".to_owned())
                    .child(SharedString::from(updated)),
            );
        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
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
        actions = actions
            .child(
                components::compact_button(strings.edit, Variant::Primary, metrics)
                    .id("notes.detail.edit")
                    .debug_selector(|| "notes.detail.edit".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_edit_note(id, cx);
                    })),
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

        // Tags row.
        if !note.tags().is_empty() {
            let mut tag_pills = div()
                .flex()
                .flex_wrap()
                .gap(metrics.scale(spacing::HAIRLINE));
            for tag in note.tags() {
                tag_pills = tag_pills.child(components::tag(format!("#{tag}"), metrics));
            }
            detail = detail.child(tag_pills);
        }

        // The body as Markdown: each fenced block once, where it was written, with
        // Copy, Insert and Run (Run always behind the terminal's confirmation, R3).
        if !note.body().trim().is_empty() {
            let blocks = parse_markdown(note.body());
            let options = self.markdown_options("notes", cx);
            detail = detail.child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "notes.detail.body".to_owned())
                    .child(render_markdown(&blocks, &options, metrics)),
            );
        }

        detail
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
    /// In the notes dialog the editor is `height` tall and its footer is drawn in the
    /// dialog's footer; in the side panel it fills the panel and draws its own footer
    /// at the bottom. When the height is short the fields above the body scroll, so
    /// the body keeps room and Save stays reachable (ADR-5).
    fn notes_editor_view(
        &self,
        editor: &NoteEditor,
        height: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());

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
            .when(editor.title_missing, |cell| {
                cell.child(
                    div()
                        .debug_selector(|| "notes.editor.title_problem".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .child(strings.problem_empty_title),
                )
            });

        // R2: the notes are plain text; one line says so while the editor is open.
        let warning = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::NARROW))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.plaintext_warning".to_owned())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(icons::icon(
                Icon::Info,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .child(strings.plaintext_warning),
            );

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
        let fields = div()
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
            .gap(metrics.scale(spacing::TIGHT))
            .overflow_y_scroll()
            .child(components::field_row(strings.field_title, metrics).child(title_cell))
            .child(components::field_row(strings.field_tags, metrics).child(editor.tags.clone()))
            .child(
                components::field_row(strings.field_scope, metrics)
                    .child(div().flex_1().min_w_0().child(scope_control)),
            )
            .child(reveal_focus)
            .child(crate::app::scrollbar::bar(
                "notes.editor.fields.scrollbar",
                editor.fields_scroll.clone(),
            ));

        // The body: its label over it, and the area filling the rest of the height.
        let body = div()
            .debug_selector(|| "notes.editor.body".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(metrics.scale(NOTE_BODY_MIN_HEIGHT))
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.field_body),
            )
            .child(editor.body.clone());

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "notes.editor".to_owned())
            .map(|column| match height {
                Some(height) => column.flex_none().h(height),
                None => column.flex_1().min_h_0(),
            })
            // Cmd/Ctrl+S and Cmd/Ctrl+Enter save from any field of the editor.
            .capture_key_down(cx.listener(Self::notes_save_shortcut))
            .child(warning)
            .child(fields)
            .child(body)
            .when(height.is_none(), |column| {
                column.child(self.notes_editor_footer(editor, cx))
            })
    }

    /// Cmd/Ctrl+S and Cmd/Ctrl+Enter save the draft. The editor and its footer both
    /// listen, since in the dialog the footer is drawn outside the editor.
    fn notes_save_shortcut(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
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
            editor.tags.read(cx).text().to_owned(),
            editor.body.read(cx).text().to_owned(),
        ))
    }
}

/// The editor's field-scroll region, its rows before scrolling, and its offset.
#[cfg(test)]
pub(crate) type NotesEditorFieldsForTest = (
    gpui::Bounds<Pixels>,
    Vec<gpui::Bounds<Pixels>>,
    gpui::Point<Pixels>,
);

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
/// Markdown marks, or the first line of its first code block when it has no text.
fn note_excerpt(body: &str) -> Option<String> {
    let blocks = parse_markdown(body);
    let text = blocks
        .iter()
        .find_map(|block| {
            let inlines = match block {
                MdBlock::Heading { inlines, .. }
                | MdBlock::Paragraph(inlines)
                | MdBlock::Quote(inlines)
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
    use super::note_excerpt;

    #[test]
    fn an_excerpt_is_the_first_text_without_its_marks() {
        assert_eq!(
            note_excerpt("# Nginx 502\n\nCheck **upstream** with `curl`.").as_deref(),
            Some("Nginx 502")
        );
        assert_eq!(
            note_excerpt("\n\n```sh\n\ndf -h\n```\n").as_deref(),
            Some("df -h")
        );
        assert_eq!(note_excerpt("   \n"), None);
        let long = "word ".repeat(80);
        let cut = note_excerpt(&long).expect("an excerpt");
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), super::EXCERPT_CHARS + 1);
    }
}
