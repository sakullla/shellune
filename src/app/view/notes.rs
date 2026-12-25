//! Runbook notes UI: standalone modal manager (`Tool::Notes`) and session
//! right-side docked panel (`SessionSidePanel::Notes`), supporting Global/Host/Group
//! scopes, search and tag filtering, dangling scope notice and rebinding,
//! plaintext non-secret warning, Markdown code block Insert/Confirm-Run actions,
//! and explicit Attach-to-AI handoff (R1, R2, R3, R4).

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, FontWeight, KeyDownEvent, Pixels, SharedString, Stateful, Window, div, px,
};

use shellune_core::{
    GroupPath, HostId, MAX_NOTE_BODY_CHARS, MAX_NOTE_TAGS, MAX_NOTE_TITLE_CHARS, MdBlock, MdInline,
    Note, NoteId, NoteProblem, NoteScope, SessionId, SessionKind, check_note_tag,
    count_markdown_tasks, extract_template_var_specs, format_note_markdown,
    parse_imported_markdown_full, parse_markdown, substitute_template_vars,
};
use shellune_terminal::BlockStatus;

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent, PickerItem, PickerKind, Tool};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::markdown::{
    CodeAction, CodeActions, MarkdownOptions, count_markdown_find_matches, render_markdown,
};
use crate::app::nav::Destination;
use crate::app::notes::{
    EditorSnapshot, LeaveEditor, NoteAnswer, NoteEditor, NoteEditorMode, NoteQuestion,
    NoteSaveError, NoteTemplateFill, NoteTemplateManagerState, NotesEntry, NotesFilter, NotesSort,
    PendingMismatchRun, PendingRunbookStep, RunbookStepRecord, RunbookStepStatus,
    clamp_captured_command_block, clamp_captured_terminal_selection, clamp_note_body,
    default_note_export_name, format_tags_input, is_builtin_template_var, now_unix,
    parse_tags_input, unique_export_filename, visible_nav_groups,
};
use crate::app::terminal::{SnippetOffer, TerminalPane, monospace_family};
use crate::app::text_area::{MarkdownFormat, TextArea};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Elevated, Elevation, Tone, palette, radius, spacing};

/// Silent debounced auto-save status shown in the Runbook editor footer (R8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NotesAutoSaveStatus {
    /// No auto-save activity since opening.
    #[default]
    Idle,
    /// Draft changed; debounce timer pending before persisting silently.
    Saving,
    /// Draft silently auto-saved.
    Saved,
}

/// Debounce interval before silently persisting Runbook draft edits (R8).
const NOTES_AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(450);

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

/// Width of the list column when the workspace or dialog shows the list beside the detail, before zoom.
const NOTES_LIST_WIDTH: f32 = 280.0;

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

/// The room the side panel's filter drop-down keeps for what it chose and the button that
/// clears it, before zoom scaling: the longest of the window's own words in it (R7).
const SIDE_FILTER_CHOICE_MIN_WIDTH: f32 = 130.0;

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

/// Minimum width of the inline tag input inside the compact metadata band, before zoom.
const TAG_INPUT_MIN_WIDTH: f32 = 96.0;

/// Maximum width of the inline Scope selector pill inside the editor metadata band, before zoom.
const EDITOR_SCOPE_MAX_WIDTH: f32 = 160.0;

/// Square button size inside the single-row Markdown formatting ribbon, before zoom.
const NOTE_TOOLBAR_BTN_SIZE: f32 = 24.0;

/// Width of the left knowledge-base navigation rail in the full-screen 3-pane workspace, before zoom.
const NOTES_NAV_RAIL_WIDTH: f32 = 212.0;

/// Minimum viewport width to show all 3 panes (nav rail + list + document canvas) inline, before zoom.
const NOTES_THREE_PANE_MIN_WIDTH: f32 = 960.0;

/// Minimum viewport width to keep the left nav rail inline while the in-place note editor is open,
/// before zoom; below this the rail auto-collapses behind its toggle so Edit | Split | Preview
/// has comfortable room at standard 1200x800 desktop widths (100% and 115% zoom).
const NOTES_THREE_PANE_EDITOR_MIN_WIDTH: f32 = 1260.0;

/// Minimum right-canvas width for side-by-side Edit | Preview split mode in the full-screen Notes
/// workspace, before zoom (~270px per column while keeping 720x480 narrow windows single-pane).
const NOTE_WORKSPACE_EDITOR_SPLIT_MIN_WIDTH: f32 = 540.0;

/// Minimum viewport width to show list + document canvas side by side in full-screen Notes, before zoom
/// (accounts for the 48px global left activity rail + 280px list + comfortable detail canvas).
const NOTES_TWO_PANE_MIN_WIDTH: f32 = 760.0;

/// Minimum viewport width to keep the middle list pane beside an open note editor in full-screen
/// Notes, before zoom; narrow 720x480 windows give the editor the full width instead.
const NOTES_TWO_PANE_EDITOR_MIN_WIDTH: f32 = 800.0;

/// Comfortable max width of the note document column in full-screen reading mode, before zoom.
const NOTES_DOC_MAX_WIDTH: f32 = 780.0;

/// Indentation step per heading depth inside the clickable document outline, before zoom.
const OUTLINE_INDENT_STEP: f32 = 12.0;

/// Minimum width of the in-note find text field, before zoom.
const FIND_INPUT_MIN_WIDTH: f32 = 140.0;

/// Maximum height of one Runbook step's captured output excerpt card, before zoom.
const RUNBOOK_OUTPUT_MAX_HEIGHT: f32 = 96.0;

/// Maximum characters stored in one Runbook step's redacted output snapshot.
const RUNBOOK_OUTPUT_MAX_CHARS: usize = 600;

/// Modal width for the custom note template manager dialog, before zoom.
const TEMPLATE_MANAGER_MODAL_WIDTH: f32 = 700.0;

/// Width of the template list column inside the custom note template manager, before zoom.
const TEMPLATE_MANAGER_LIST_WIDTH: f32 = 210.0;

/// Minimum height of the template body editor inside the custom note template manager, before zoom.
const TEMPLATE_MANAGER_BODY_MIN_HEIGHT: f32 = 140.0;

/// Maximum height of the custom template manager body area, before zoom.
const TEMPLATE_MANAGER_MAX_HEIGHT: f32 = 420.0;

/// The least width the question of leaving a draft keeps beside its buttons, before zoom.
const LEAVE_PROMPT_MIN_WIDTH: f32 = 140.0;

/// Modal width for the standalone AI assistant dialog, before zoom.
pub(super) const AI_MODAL_WIDTH: f32 = 580.0;

/// Surface framing options for [`ShelluneView::notes_editor_view`].
#[derive(Clone, Copy, Debug, Default)]
struct NotesEditorSurface {
    /// Frameless full-screen editorial canvas inside the workspace inset sheet.
    frameless_workspace: bool,
    /// Show the filter button on the editor header, when no list beside it has one.
    show_nav_toggle: bool,
    /// Show the dock-back-to-side-panel button on the editor header (only when a terminal is open).
    show_dock: bool,
}

/// Built-in starter templates available from both the blank-note strip and the editor Templates menu.
struct BuiltinNoteTemplate {
    id: &'static str,
    tag: &'static str,
    body: &'static str,
}

const BUILTIN_NOTE_TEMPLATES: [BuiltinNoteTemplate; 3] = [
    BuiltinNoteTemplate {
        id: "incident",
        tag: "incident",
        body: "## Symptoms\n\n- \n\n## Diagnostics\n\n```sh\nsystemctl status {{service:nginx}}\njournalctl -u {{service:nginx}} -n {{lines:100}} --no-pager\n```\n\n## Mitigation\n\n- [ ] Verify error rate\n- [ ] Apply fix\n- [ ] Confirm recovery\n",
    },
    BuiltinNoteTemplate {
        id: "deploy",
        tag: "deploy",
        body: "> [!WARNING]\n> Confirm backups and rollback tag before deploying.\n\n## Pre-flight\n\n- [ ] Check disk & memory (`df -h && free -h`)\n- [ ] Verify target version `{{version:latest}}`\n\n## Deploy\n\n```sh\ngit fetch --tags && git checkout {{version:latest}}\n```\n\n## Post-flight\n\n- [ ] Health check passes\n- [ ] Monitor logs for 5 minutes\n",
    },
    BuiltinNoteTemplate {
        id: "service",
        tag: "runbook",
        body: "## Health Check\n\n```sh\nsystemctl is-active {{service:nginx}}\nss -tulpn | grep {{port:80}}\n```\n\n## Safe Reload\n\n```sh\nsystemctl reload {{service:nginx}}\n```\n",
    },
];

fn builtin_template_label(id: &str, strings: &copy::NotesStrings) -> &'static str {
    match id {
        "incident" => strings.template_incident,
        "deploy" => strings.template_deploy,
        _ => strings.template_service,
    }
}

#[cfg(test)]
thread_local! {
    /// How often this test's thread was asked which Markdown files to import.
    pub(crate) static IMPORT_PROMPTS: Cell<usize> = const { Cell::new(0) };
}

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
            if self
                .right_dock
                .close(crate::app::workbench::DockTool::Notes)
                || self.session_side_panel == Some(super::SessionSidePanel::Notes)
            {
                self.sync_session_side_panel_from_dock();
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
            self.ai_cancel_note_approvals(cx);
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
    /// a fenced code block and scoped to the active session's host/group (R5).
    ///
    /// Respects unsaved-draft confirmation and safely clamps oversized selections.
    pub fn open_note_draft_from_terminal_selection(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled || !self.notes.can_write() || text.trim().is_empty() {
            return;
        }
        if self.notes_ask_before(
            LeaveEditor::PrefillTerminalSelection { text: text.clone() },
            cx,
        ) {
            return;
        }
        self.open_note_draft_from_terminal_selection_now(text, cx);
    }

    fn open_note_draft_from_terminal_selection_now(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) {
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
        let (body, truncated) = clamp_captured_terminal_selection(&text, MAX_NOTE_BODY_CHARS);
        let scope = self.default_scope_for_active_session();
        let in_side = self.side_panel_context();
        if in_side {
            self.open_notes_side_tab(cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        self.start_note_editor_with_options(None, scope, title.trim(), "", &body, false, true, cx);
        if truncated {
            self.toast(
                Tone::Warning,
                copy::notes_for(self.workspace.locale()).toast_capture_truncated,
                None,
                cx,
            );
        }
    }

    /// Opens the Runbook note editor pre-filled with a captured OSC 133/633 command block
    /// (command, working directory, exit code, and retained output) in Markdown (R5).
    ///
    /// Respects unsaved-draft confirmation and safely clamps oversized output.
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
        if self.notes_ask_before(
            LeaveEditor::PrefillCommandBlock {
                command: command.clone(),
                output: output.clone(),
                exit_code,
                cwd: cwd.clone(),
            },
            cx,
        ) {
            return;
        }
        self.open_note_draft_from_command_block_now(command, output, exit_code, cwd, cx);
    }

    fn open_note_draft_from_command_block_now(
        &mut self,
        command: String,
        output: String,
        exit_code: Option<i32>,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) {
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
        let (body, truncated) = clamp_captured_command_block(
            &command,
            &output,
            exit_code,
            cwd.as_deref(),
            MAX_NOTE_BODY_CHARS,
        );
        let scope = self.default_scope_for_active_session();
        let in_side = self.side_panel_context();
        if in_side {
            self.open_notes_side_tab(cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        self.start_note_editor_with_options(
            None,
            scope,
            title.trim(),
            "terminal",
            &body,
            false,
            true,
            cx,
        );
        if truncated {
            self.toast(
                Tone::Warning,
                copy::notes_for(self.workspace.locale()).toast_capture_truncated,
                None,
                cx,
            );
        }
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
    ///
    /// The keyboard follows from the text to the preview and back; anywhere else, such as
    /// in the title or the terminal, it stays where it is.
    pub(super) fn notes_toggle_editor_preview(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_ref() else {
            return;
        };
        let mode = match editor.mode {
            NoteEditorMode::Edit => NoteEditorMode::Preview,
            NoteEditorMode::Preview | NoteEditorMode::Split => NoteEditorMode::Edit,
        };
        let follows = self.notes_preview_focus.is_focused(window)
            || editor.body.read(cx).focus_handle().is_focused(window);
        self.notes_set_editor_mode(mode, follows, cx);
    }

    /// Shows the draft in `mode`. With `take_keyboard`, the editor has the keyboard on the
    /// next frame: the field that had it last, or the preview in place of the text.
    fn notes_set_editor_mode(
        &mut self,
        mode: NoteEditorMode,
        take_keyboard: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.notes_panel.editor.as_mut() {
            editor.mode = mode;
            self.note_mode_focus_pending = take_keyboard;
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
        if let Some(editor) = self.notes_panel.editor.as_mut() {
            editor.confirm_overwrite = false;
            editor.confirm_leave.get_or_insert(to);
            editor.focus_question();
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

    /// Switching sessions never locks behind a dirty-draft modal (R8): any pending draft
    /// auto-save is flushed silently and the editor draft stays intact for return.
    pub(super) fn notes_hold_session_switch(
        &mut self,
        id: shellune_core::SessionId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active == Some(id) {
            return false;
        }
        self.notes_flush_autosave(cx);
        false
    }

    /// Switching destinations never locks behind a dirty-draft modal (R8): any pending
    /// draft auto-save is flushed silently and the editor draft stays preserved on return.
    pub(super) fn notes_hold_destination(
        &mut self,
        destination: Destination,
        cx: &mut Context<Self>,
    ) -> bool {
        if destination != Destination::Notes && self.notes_panel.editor.is_some() {
            self.notes_flush_autosave(cx);
        }
        false
    }

    /// Schedules a silent debounced auto-save after any edit in the Runbook editor (R8).
    fn notes_schedule_autosave(&mut self, cx: &mut Context<Self>) {
        if self.notes_panel.editor.is_none() {
            return;
        }
        self.notes_autosave_seq = self.notes_autosave_seq.wrapping_add(1);
        let seq = self.notes_autosave_seq;
        self.notes_autosave_status = NotesAutoSaveStatus::Saving;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(NOTES_AUTOSAVE_DEBOUNCE)
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.notes_autosave_seq == seq {
                    view.notes_perform_autosave(cx);
                }
            });
        })
        .detach();
    }

    /// Immediately flushes any pending silent auto-save before switching sessions/views (R8).
    pub(super) fn notes_flush_autosave(&mut self, cx: &mut Context<Self>) {
        if self.notes_panel.editor.is_some()
            && (self.notes_autosave_status == NotesAutoSaveStatus::Saving
                || self.notes_draft_dirty(cx))
        {
            self.notes_autosave_seq = self.notes_autosave_seq.wrapping_add(1);
            self.notes_perform_autosave(cx);
        }
    }

    /// Silently persists changes to an existing Runbook note without closing the editor,
    /// or marks an in-memory draft preserved when the note is new/untitled (R8).
    fn notes_perform_autosave(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_ref() else {
            self.notes_autosave_status = NotesAutoSaveStatus::Idle;
            return;
        };
        if !editor.is_dirty(cx) {
            if self.notes_autosave_status == NotesAutoSaveStatus::Saving {
                self.notes_autosave_status = NotesAutoSaveStatus::Saved;
                cx.notify();
            }
            return;
        }
        // Only write to disk automatically for an existing, non-conflicting note with a valid title.
        let can_persist = self.notes.can_write()
            && editor.id.is_some()
            && !editor.removed_elsewhere
            && self.note_changed_elsewhere(editor).is_none();
        if !can_persist {
            // New/untitled or externally conflicted drafts remain safely kept in memory.
            self.notes_autosave_status = NotesAutoSaveStatus::Saved;
            cx.notify();
            return;
        }
        let existing_id = editor.id.expect("checked is_some");
        let snapshot = editor.snapshot(cx);
        if snapshot.title.trim().is_empty() {
            self.notes_autosave_status = NotesAutoSaveStatus::Saved;
            cx.notify();
            return;
        }
        if self
            .notes
            .update(
                existing_id,
                snapshot.title.clone(),
                snapshot.tags.clone(),
                snapshot.scope.clone(),
                snapshot.body.clone(),
            )
            .is_ok()
        {
            self.note_data_changed(cx);
            if let Some(editor) = self.notes_panel.editor.as_mut() {
                let updated_lib = self
                    .notes
                    .get(existing_id)
                    .map(EditorSnapshot::of_note)
                    .unwrap_or_else(|| snapshot.clone());
                editor.original = snapshot;
                editor.library = Some(updated_lib);
                editor.prefilled_unsaved = false;
                editor.confirm_leave = None;
            }
            self.notes_autosave_status = NotesAutoSaveStatus::Saved;
            cx.notify();
        }
    }

    /// Reverts the Runbook editor back to the snapshot captured when the editor opened (R8).
    fn notes_revert_editor(&mut self, cx: &mut Context<Self>) {
        let Some((snap_id, initial)) = self.notes_revert_snapshot.clone() else {
            return;
        };
        let Some((editor_id, title_field, tags_field, body_area)) =
            self.notes_panel.editor.as_mut().map(|editor| {
                editor.tag_chips = initial.tags.clone();
                editor.scope = initial.scope.clone();
                editor.problem = None;
                editor.title_problem = None;
                editor.tags_problem = None;
                editor.body_problem = None;
                editor.confirm_leave = None;
                (
                    editor.id,
                    editor.title.clone(),
                    editor.tags.clone(),
                    editor.body.clone(),
                )
            })
        else {
            return;
        };
        if editor_id != snap_id {
            return;
        }
        let title_str = initial.title.clone();
        let body_str = initial.body.clone();
        title_field.update(cx, |f, cx| {
            f.set_text(title_str, cx);
            f.set_invalid(false, cx);
        });
        tags_field.update(cx, |f, cx| {
            f.set_text("", cx);
            f.set_invalid(false, cx);
        });
        body_area.update(cx, |a, cx| {
            a.replace_all(&body_str, cx);
            a.set_invalid(false, cx);
        });
        self.notes_autosave_seq = self.notes_autosave_seq.wrapping_add(1);
        if let Some(existing_id) = editor_id
            && self.notes.can_write()
            && !initial.title.trim().is_empty()
            && self
                .notes
                .update(
                    existing_id,
                    initial.title.clone(),
                    initial.tags.clone(),
                    initial.scope.clone(),
                    initial.body.clone(),
                )
                .is_ok()
        {
            self.note_data_changed(cx);
            if let Some(editor) = self.notes_panel.editor.as_mut() {
                let updated_lib = self
                    .notes
                    .get(existing_id)
                    .map(EditorSnapshot::of_note)
                    .unwrap_or_else(|| initial.clone());
                editor.original = initial;
                editor.library = Some(updated_lib);
            }
        }
        self.notes_autosave_status = NotesAutoSaveStatus::Idle;
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        self.toast(
            Tone::Neutral,
            wb.runbook_draft_reverted.to_owned(),
            None,
            cx,
        );
        cx.notify();
    }

    /// Whether the session's notes side panel is on screen now (R3: allows coexistence with SFTP/Monitor).
    pub(super) fn notes_side_panel_drawn(&self) -> bool {
        self.notes_enabled && self.right_dock_tool_drawn(crate::app::workbench::DockTool::Notes)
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
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
        if self.notes_ask_before(LeaveEditor::NewNote, cx) {
            return;
        }
        self.open_new_note_now(cx);
    }

    /// Opens a new Runbook note prefilled with `title` and `body` (R4: Command History -> Save to Note).
    pub(super) fn open_new_note_prefilled(
        &mut self,
        title: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
        self.ensure_notes_search_field(cx);
        let default_scope = self.default_scope_for_active_session();
        self.start_note_editor(None, default_scope, title, "", body, cx);
        self.notes_show_editor(cx);
    }

    fn open_new_note_now(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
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
    ) -> Option<SnippetOffer> {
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
            return None;
        };
        if !pane.read(cx).is_live() {
            self.toast(
                Tone::Warning,
                ux.snippet_terminal_ended.to_owned(),
                Some(ux.snippet_terminal_ended_body.to_owned()),
                cx,
            );
            return None;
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
                    self.snippet_note = Some(super::SnippetNote {
                        session,
                        toast,
                        report_submission: false,
                    });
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
        Some(offer)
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
        if !self.notes.can_write() {
            return;
        }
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
        let (clamped_body, truncated) = clamp_note_body(&body, MAX_NOTE_BODY_CHARS);
        self.ensure_notes_search_field(cx);
        self.start_note_editor_with_options(
            None,
            scope,
            &clean_title,
            "ai",
            &clamped_body,
            false,
            true,
            cx,
        );
        if in_side_panel {
            self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
        } else {
            self.open_fullscreen_destination(Destination::Notes, cx);
        }
        if truncated {
            self.toast(
                Tone::Warning,
                copy::notes_for(locale).toast_capture_truncated,
                None,
                cx,
            );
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
        self.start_note_editor_with_options(id, scope, title, tags, body, false, false, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn start_note_editor_with_options(
        &mut self,
        id: Option<NoteId>,
        scope: NoteScope,
        title: &str,
        tags: &str,
        body: &str,
        pinned: bool,
        prefilled_unsaved: bool,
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
        // Wire Tab / Shift+Tab focus flow across the buttons above -> title -> tags -> body (R2, R6),
        // skipping `body` when the editor is in Preview-only mode where `body` is unmounted.
        {
            let view_for_title = cx.entity().downgrade();
            let tags_next = tags_field.downgrade();
            let body_prev = body_area.downgrade();
            title_field.update(cx, |field, _cx| {
                field.on_tab(move |shift, window, app| {
                    if shift {
                        // The buttons above the editor come before the title. The notes
                        // dialog has none there, and goes round to the last field.
                        let Some(view) = view_for_title.upgrade() else {
                            return false;
                        };
                        let view = view.read(app);
                        if view.tool != Some(Tool::Notes) {
                            return false;
                        }
                        let preview_only = view.notes_panel.editor.as_ref().map(|e| e.mode)
                            == Some(NoteEditorMode::Preview);
                        let last = if preview_only {
                            tags_next
                                .upgrade()
                                .map(|tags| tags.read(app).focus_handle().clone())
                        } else {
                            body_prev
                                .upgrade()
                                .map(|body| body.read(app).focus_handle().clone())
                        };
                        if let Some(last) = last {
                            window.focus(&last);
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
            }
            this.notes_schedule_autosave(cx);
            cx.notify();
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
                this.notes_schedule_autosave(cx);
                cx.notify();
            } else {
                last_tags = raw;
                if editor.tags_problem.is_some() {
                    editor.tags_problem = None;
                    field.update(cx, |f, cx| f.set_invalid(false, cx));
                }
                this.notes_schedule_autosave(cx);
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
            }
            this.notes_schedule_autosave(cx);
            cx.notify();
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
        self.notes_autosave_seq = self.notes_autosave_seq.wrapping_add(1);
        self.notes_autosave_status = NotesAutoSaveStatus::Idle;
        self.notes_revert_snapshot = Some((id, original.clone()));
        let library = id
            .and_then(|id| self.notes.get(id))
            .map(EditorSnapshot::of_note);
        self.notes_panel.pending_delete = None;
        self.notes_panel.pending_mismatch_run = None;
        self.notes_panel.find_open = false;
        self.notes_panel.find_query.clear();
        self.notes_panel.find_active_index = 0;
        self.markdown_selection.clear();
        self.notes_panel.editor = Some(NoteEditor {
            id,
            title: title_field,
            tag_chips: initial_chips,
            tags: tags_field,
            scope,
            pinned,
            body: body_area,
            mode: NoteEditorMode::Edit,
            monospace: false,
            preview_scroll: gpui::ScrollHandle::new(),
            last_synced_scroll_ratio: Rc::new(Cell::new(0.0)),
            problem: None,
            title_problem: None,
            tags_problem: None,
            body_problem: None,
            original,
            library,
            removed_elsewhere: false,
            confirm_overwrite: false,
            question_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            question_focus_pending: false,
            question_pressed: None,
            last_field: None,
            prefilled_unsaved,
            confirm_leave: None,
            fields_scroll: gpui::ScrollHandle::new(),
            fields_revealed: Rc::new(Cell::new(None)),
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
            // The way out asked for first is the one that waits, superseding any overwrite prompt.
            editor.confirm_overwrite = false;
            editor.confirm_leave.get_or_insert(to);
            editor.focus_question();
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
            // The find bar was for the draft, and would keep the keyboard from the list.
            if self.notes_panel.find_open {
                self.notes_close_find(cx);
            }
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

    /// Layered Escape handler for Notes (full-screen workspace, legacy modal, and side panel) (R1, R5, R10).
    ///
    /// Dismisses in order: overlay nav rail drawer -> mismatch confirmation -> the
    /// note editor's question -> in-note find bar ->
    /// outline -> delete confirmation -> note editor (with unsaved-draft guard) -> bulk select ->
    /// side-panel focus reading.
    pub(super) fn notes_handle_escape_layer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.notes_nav_drawer_open(self.viewport_width) {
            self.notes_panel.nav_rail_open = false;
            cx.notify();
            return true;
        }
        if self.notes_panel.pending_mismatch_run.take().is_some() {
            cx.notify();
            return true;
        }
        // The question has the keyboard, so it is answered before the find bar above it.
        if self.notes_question().is_some() {
            self.notes_escape_editor(cx);
            return true;
        }
        if self.notes_panel.find_open {
            self.notes_close_find(cx);
            return true;
        }
        if self.notes_panel.outline_open {
            self.notes_panel.outline_open = false;
            cx.notify();
            return true;
        }
        if self.notes_panel.pending_delete.take().is_some() {
            cx.notify();
            return true;
        }
        if self.notes_panel.editor.is_some() {
            self.notes_escape_editor(cx);
            return true;
        }
        if self.notes_panel.bulk_select_mode {
            self.notes_panel.bulk_select_mode = false;
            self.notes_panel.bulk_selected.clear();
            cx.notify();
            return true;
        }
        if self.notes_side_panel_drawn() && self.notes_panel.focus_reading {
            self.notes_panel.focus_reading = false;
            self.notes_panel.list_focus_pending = true;
            cx.notify();
            return true;
        }
        false
    }

    /// Escape on the note editor: a pending question is answered "Keep editing";
    /// otherwise the editor is left for the list, asking first when it has changes.
    /// Discarding them in full screen goes on to the terminal, where Escape leads (R8).
    pub(super) fn notes_escape_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_mut()
            && (editor.confirm_leave.take().is_some()
                || std::mem::take(&mut editor.confirm_overwrite))
        {
            cx.notify();
            return;
        }
        let to = if self.notes_draft_dirty(cx)
            && self.tool.is_none()
            && self.workspace.destination() == Destination::Notes
            && self.can_dock_to_side_panel()
        {
            LeaveEditor::ToTerminal
        } else {
            LeaveEditor::ToList
        };
        self.notes_leave_editor(to, cx);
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
            LeaveEditor::ToList => {
                self.notes_panel.list_focus_pending = true;
            }
            LeaveEditor::ToTerminal => {
                let left = window.is_some_and(|window| self.escape_fullscreen_page(window, cx));
                if !left {
                    self.notes_panel.list_focus_pending = true;
                }
            }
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
                if self
                    .right_dock
                    .close(crate::app::workbench::DockTool::Notes)
                    || self.session_side_panel == Some(super::SessionSidePanel::Notes)
                {
                    self.sync_session_side_panel_from_dock();
                    if self.right_dock.is_empty() {
                        // The terminal the panel stood beside takes the keyboard back.
                        self.pane_focus_pending = self.active;
                    }
                }
                self.markdown_selection.clear();
                self.notes_panel.reset_transient();
            }
            LeaveEditor::RevealNote(note) => {
                self.reveal_note(note, cx);
                self.notes_panel.list_focus_pending = true;
            }
            LeaveEditor::OpenList(entry) => {
                // The side panel is where the person was going: the dialog that only
                // came up to ask about the draft does not stay over it.
                if entry == NotesEntry::SidePanel {
                    self.notes_close_dialog_for_target();
                }
                self.open_notes_list_now(entry, cx);
                self.notes_panel.list_focus_pending = true;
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
            LeaveEditor::PrefillTerminalSelection { text } => {
                self.open_note_draft_from_terminal_selection_now(text, cx);
            }
            LeaveEditor::PrefillCommandBlock {
                command,
                output,
                exit_code,
                cwd,
            } => {
                self.open_note_draft_from_command_block_now(command, output, exit_code, cwd, cx);
            }
            LeaveEditor::ImportMarkdownPath(path) => {
                if self.import_note_from_path_now(&path, cx).is_err() {
                    self.notes_panel.list_focus_pending = true;
                }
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

    /// Closes the session's notes side panel cleanly, flushing silent auto-save without
    /// blocking on a dirty-draft modal and preserving any open draft for return (R8).
    pub(super) fn notes_close_side_panel(&mut self, cx: &mut Context<Self>) {
        self.notes_flush_autosave(cx);
        self.right_dock
            .close(crate::app::workbench::DockTool::Notes);
        self.sync_session_side_panel_from_dock();
        self.pane_focus_pending = self.active;
        cx.notify();
    }

    fn open_edit_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let Some(note) = self.notes.get(id).cloned() else {
            return;
        };
        let tags = format_tags_input(note.tags());
        self.start_note_editor_with_options(
            Some(id),
            note.scope().clone(),
            note.title(),
            &tags,
            note.body(),
            note.pinned(),
            false,
            cx,
        );
    }

    /// What the library holds of the note open in `editor` when that is not what the
    /// draft was taken from. `None` too while the notes cannot be read: that is not a
    /// change to the note.
    fn note_changed_elsewhere(&self, editor: &NoteEditor) -> Option<EditorSnapshot> {
        if !self.notes.can_write() {
            return None;
        }
        let latest = EditorSnapshot::of_note(self.notes.get(editor.id?)?);
        (editor.library.as_ref() != Some(&latest)).then_some(latest)
    }

    /// Follows a change made to the open note elsewhere - by the AI, MCP, a sync, an
    /// import or another window. A draft without changes of its own takes it; an edited
    /// one is kept for its save to ask about. A deleted note's draft becomes a new,
    /// unsaved note, so what may be its last copy is not dropped without a question.
    pub(super) fn notes_settle_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_ref() else {
            return;
        };
        let latest = self.note_changed_elsewhere(editor);
        let removed =
            self.notes.can_write() && editor.id.is_some_and(|id| self.notes.get(id).is_none());
        let draft = (latest.is_some()).then(|| editor.snapshot(cx));
        let edited = editor.is_dirty(cx);
        if let Some(latest) = latest {
            if draft.as_ref() == Some(&latest) {
                // The same change was made on both sides.
                if let Some(editor) = self.notes_panel.editor.as_mut() {
                    editor.original = latest.clone();
                    editor.library = Some(latest);
                    editor.confirm_overwrite = false;
                }
            } else if !edited {
                self.notes_load_into_editor(latest, cx);
            }
        } else if let Some(editor) = self.notes_panel.editor.as_mut() {
            editor.confirm_overwrite = false;
            if removed {
                editor.id = None;
                editor.library = None;
                editor.removed_elsewhere = true;
                editor.prefilled_unsaved = true;
            }
        }
    }

    /// Replaces the draft with `latest`, what the library holds of its note now.
    fn notes_load_into_editor(&mut self, latest: EditorSnapshot, cx: &mut Context<Self>) {
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        editor.title.update(cx, |field, cx| {
            field.set_text(latest.title.clone(), cx);
            field.set_invalid(false, cx);
        });
        editor.tags.update(cx, |field, cx| {
            field.set_text(String::new(), cx);
            field.set_invalid(false, cx);
        });
        editor.body.update(cx, |area, cx| {
            area.replace_all(&latest.body, cx);
            area.set_invalid(false, cx);
        });
        editor.tag_chips = latest.tags.clone();
        editor.scope = latest.scope.clone();
        editor.problem = None;
        editor.title_problem = None;
        editor.tags_problem = None;
        editor.body_problem = None;
        editor.confirm_overwrite = false;
        editor.original = editor.snapshot(cx);
        editor.library = Some(latest);
    }

    /// What the editor asks now. Leaving drops the draft, which settles the other
    /// question too, so that one is asked alone.
    pub(super) fn notes_question(&self) -> Option<NoteQuestion> {
        let editor = self.notes_panel.editor.as_ref()?;
        if editor.confirm_leave.is_some() {
            Some(NoteQuestion::Leave)
        } else if editor.confirm_overwrite && self.note_changed_elsewhere(editor).is_some() {
            Some(NoteQuestion::Overwrite)
        } else {
            None
        }
    }

    /// Gives the keyboard to "Keep editing" when the editor asks something, and back to
    /// the field it came from once that is settled, whichever way it was (R9).
    pub(super) fn notes_settle_question_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_editor_shown() {
            return;
        }
        let question = self.notes_question();
        // A palette or another dialog over the notes keeps the keyboard until it closes.
        let covered = self.palette.is_some()
            || (self.tool != Some(Tool::Notes) && self.has_blocking_modal(cx));
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        let title = editor.title.read(cx).focus_handle().clone();
        let tags = editor.tags.read(cx).focus_handle().clone();
        let body = editor.body.read(cx).focus_handle().clone();
        if let Some(field) = [&title, &tags, &body]
            .into_iter()
            .find(|field| field.is_focused(window))
        {
            editor.last_field = Some(field.clone());
        }
        if question != Some(NoteQuestion::Overwrite) {
            // The question of leaving takes its place for good: the next save asks again.
            editor.confirm_overwrite = false;
        }
        let mode_changed = std::mem::take(&mut self.note_mode_focus_pending);
        if question.is_some() {
            if !covered && std::mem::take(&mut editor.question_focus_pending) {
                window.focus(&editor.question_focus[NoteAnswer::KeepEditing as usize]);
            }
            return;
        }
        editor.question_focus_pending = false;
        editor.question_pressed = None;
        let answered = editor
            .question_focus
            .iter()
            .any(|button| button.is_focused(window));
        if answered || (mode_changed && !covered) {
            let field = editor.last_field.clone().unwrap_or(if mode_changed {
                body.clone()
            } else {
                title
            });
            // The body is not on screen in the preview.
            if editor.mode == NoteEditorMode::Preview && field == body {
                window.focus(&self.notes_preview_focus);
            } else {
                window.focus(&field);
            }
        }
    }

    /// Tab and Shift+Tab stay on the question's buttons, round and round.
    fn notes_question_tab_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if event.keystroke.key != "tab" || modifiers.control || modifiers.alt || modifiers.platform
        {
            return;
        }
        let Some(question) = self.notes_question() else {
            return;
        };
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        cx.stop_propagation();
        editor.question_pressed = None;
        let answers = question.answers();
        let at = answers
            .iter()
            .position(|answer| editor.question_focus[*answer as usize].is_focused(window))
            .unwrap_or(answers.len() - 1);
        let step = if modifiers.shift {
            answers.len() - 1
        } else {
            1
        };
        let next = answers[(at + step) % answers.len()];
        window.focus(&editor.question_focus[next as usize]);
        cx.notify();
    }

    /// Answers the editor's question.
    fn notes_answer(&mut self, answer: NoteAnswer, window: &mut Window, cx: &mut Context<Self>) {
        match answer {
            NoteAnswer::Discard => self.notes_discard_draft(Some(window), cx),
            NoteAnswer::KeepMine => self.save_note_editor_now(cx),
            NoteAnswer::LoadLatest => {
                let latest = self
                    .notes_panel
                    .editor
                    .as_ref()
                    .and_then(|editor| self.note_changed_elsewhere(editor));
                if let Some(latest) = latest {
                    self.notes_load_into_editor(latest, cx);
                }
            }
            NoteAnswer::KeepEditing => {
                if !self.notes_keep_draft(cx)
                    && let Some(editor) = self.notes_panel.editor.as_mut()
                {
                    editor.confirm_overwrite = false;
                }
            }
        }
        cx.notify();
    }

    /// The buttons of `question`. Enter and Space answer as they are let go, so a key
    /// still held does not type into the field that gets the keyboard back.
    fn notes_question_buttons(
        &self,
        editor: &NoteEditor,
        question: NoteQuestion,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let strings = copy::notes_for(self.workspace.locale());
        let mut buttons = Vec::with_capacity(question.answers().len());
        for &answer in question.answers() {
            let (id, label, variant) = match (answer, question) {
                (NoteAnswer::Discard, _) => (
                    "notes.discard.confirm",
                    strings.discard_confirm,
                    Variant::Danger,
                ),
                (NoteAnswer::KeepMine, _) => (
                    "notes.overwrite.confirm",
                    strings.overwrite_confirm,
                    Variant::Danger,
                ),
                (NoteAnswer::LoadLatest, _) => (
                    "notes.overwrite.load",
                    strings.overwrite_load,
                    Variant::Secondary,
                ),
                (NoteAnswer::KeepEditing, NoteQuestion::Leave) => {
                    ("notes.discard.keep", strings.keep_editing, Variant::Ghost)
                }
                (NoteAnswer::KeepEditing, NoteQuestion::Overwrite) => {
                    ("notes.overwrite.keep", strings.keep_editing, Variant::Ghost)
                }
            };
            let button = self
                .panel_stop(
                    components::compact_button(label, variant, self.metrics())
                        .id(id)
                        .track_focus(&editor.question_focus[answer as usize]),
                )
                .debug_selector(move || id.to_owned())
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _window, cx| {
                    let stroke = &event.keystroke;
                    if matches!(stroke.key.as_str(), "enter" | "space")
                        && stroke.modifiers.number_of_modifiers() == 0
                    {
                        cx.stop_propagation();
                        if !event.is_held
                            && let Some(editor) = this.notes_panel.editor.as_mut()
                        {
                            editor.question_pressed = Some(answer);
                        }
                    }
                }))
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        let pressed = this
                            .notes_panel
                            .editor
                            .as_mut()
                            .and_then(|editor| editor.question_pressed.take());
                        if !matches!(event, gpui::ClickEvent::Keyboard(_))
                            || pressed == Some(answer)
                        {
                            this.notes_answer(answer, window, cx);
                        }
                    }),
                );
            buttons.push(button);
        }
        buttons
    }

    /// Saves the draft. When its note was changed elsewhere meanwhile, asks first which
    /// of the two to keep.
    fn save_note_editor(&mut self, cx: &mut Context<Self>) {
        self.notes_settle_editor(cx);
        let conflict = self
            .notes_panel
            .editor
            .as_ref()
            .is_some_and(|editor| self.note_changed_elsewhere(editor).is_some());
        if conflict {
            if let Some(editor) = self.notes_panel.editor.as_mut() {
                editor.confirm_leave = None;
                editor.confirm_overwrite = true;
                editor.focus_question();
            }
            cx.notify();
            return;
        }
        self.save_note_editor_now(cx);
    }

    fn save_note_editor_now(&mut self, cx: &mut Context<Self>) {
        let Some((id, title, tags, scope, pinned, body, title_field, tags_field, body_area)) =
            self.notes_panel.editor.as_mut().map(|editor| {
                editor.confirm_overwrite = false;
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
                    editor.pinned,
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
            None => self
                .notes
                .create_with_pinned(title, tags, scope, body, pinned),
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
                self.notes_revert_snapshot = None;
                self.notes_autosave_status = NotesAutoSaveStatus::Idle;
                self.notes_panel.selected = Some(saved_id);
                self.notes_panel.list_focus_pending = true;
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
        if !self.notes.can_write() {
            return;
        }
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

    /// Creates a duplicate copy of an existing note and selects it (R5, R6).
    ///
    /// In the session side panel, immediately opens the newly duplicated copy.
    pub(super) fn duplicate_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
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
                if self.notes_side_panel_drawn() || self.notes_panel.side_detail == Some(id) {
                    self.notes_panel.side_detail = Some(new_id);
                }
                self.notes_panel.on_note_switched();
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

    /// Prompts for one or more `.md` files to import (single file opens in the Note Editor
    /// for review with unsaved-draft protection; multiple files bulk-import directly, R5).
    pub(super) fn import_note_markdown(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled || !self.notes.can_write() {
            return;
        }
        #[cfg(test)]
        IMPORT_PROMPTS.with(|count| count.set(count.get() + 1));
        // The test platform has no file dialog to open.
        if cfg!(test) {
            return;
        }
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update(cx, |view, cx| {
                if paths.len() == 1 {
                    let _ = view.import_note_from_path(&paths[0], cx);
                } else {
                    let _ = view.bulk_import_notes_from_paths(&paths, cx);
                }
            });
        })
        .detach();
    }

    /// Reads a Markdown file at `path`, parses lossless YAML frontmatter (`title`, `tags`,
    /// `scope`, `pinned`) or heading metadata, and opens the Note Editor ready for review
    /// (respecting unsaved draft protection, R5).
    pub(super) fn import_note_from_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.notes_enabled || !self.notes.can_write() {
            return Err(copy::notes_for(self.workspace.locale())
                .read_error_title
                .to_owned());
        }
        if self.notes_ask_before(LeaveEditor::ImportMarkdownPath(path.to_path_buf()), cx) {
            return Ok(());
        }
        self.import_note_from_path_now(path, cx)
    }

    fn import_note_from_path_now(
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
        let parsed = parse_imported_markdown_full(fallback_title, &raw);
        let tags_text = format_tags_input(&parsed.tags);
        let scope = parsed
            .scope
            .unwrap_or_else(|| self.default_scope_for_active_session());
        let pinned = parsed.pinned.unwrap_or(false);
        self.start_note_editor_with_options(
            None,
            scope,
            &parsed.title,
            &tags_text,
            &parsed.body,
            pinned,
            true,
            cx,
        );
        Ok(())
    }

    /// Bulk-imports multiple `.md` files with lossless YAML frontmatter restoration (R5).
    pub(super) fn bulk_import_notes_from_paths(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        if !self.notes_enabled || !self.notes.can_write() {
            return Err(copy::notes_for(self.workspace.locale())
                .read_error_title
                .to_owned());
        }
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let default_scope = self.default_scope_for_active_session();
        let mut imported = 0usize;
        let mut last_id = None;
        let mut first_error: Option<String> = None;
        for path in paths {
            let raw = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                    continue;
                }
            };
            let fallback_title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported note");
            let parsed = parse_imported_markdown_full(fallback_title, &raw);
            let scope = parsed.scope.unwrap_or_else(|| default_scope.clone());
            let pinned = parsed.pinned.unwrap_or(false);
            match self.notes.create_with_pinned(
                parsed.title,
                parsed.tags,
                scope,
                parsed.body,
                pinned,
            ) {
                Ok(id) => {
                    imported += 1;
                    last_id = Some(id);
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.text(locale));
                    }
                }
            }
        }
        if imported > 0 {
            self.note_data_changed(cx);
            if let Some(id) = last_id {
                self.notes_panel.selected = Some(id);
                self.notes_panel.on_note_switched();
            }
            self.toast(
                Tone::Positive,
                copy::fill(
                    strings.toast_bulk_imported,
                    &[("count", &imported.to_string())],
                ),
                None,
                cx,
            );
            cx.notify();
            Ok(imported)
        } else {
            let reason = first_error.unwrap_or_else(|| "no valid files".to_owned());
            let msg = copy::fill(strings.import_failed, &[("reason", reason.as_str())]);
            self.toast(Tone::Danger, msg.clone(), None, cx);
            cx.notify();
            Err(msg)
        }
    }

    /// Prompts for a target folder and exports multiple notes as `.md` files with
    /// lossless YAML frontmatter (R5).
    pub(super) fn bulk_export_notes_markdown(&mut self, ids: Vec<NoteId>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let _ = view.bulk_export_notes_to_dir(&ids, &dir, cx);
            });
        })
        .detach();
    }

    /// Writes each note in `ids` to `dir` with collision-free `.md` filenames and lossless
    /// YAML frontmatter (R5).
    pub(super) fn bulk_export_notes_to_dir(
        &mut self,
        ids: &[NoteId],
        dir: &Path,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let mut used_lower = HashSet::new();
        let mut exported = 0usize;
        for &id in ids {
            let Some(note) = self.notes.get(id) else {
                continue;
            };
            let filename = unique_export_filename(note.title(), &mut used_lower);
            let target = dir.join(filename);
            let content = format_note_markdown(note);
            if let Err(error) = std::fs::write(&target, content) {
                let reason = error.to_string();
                let text = copy::fill(strings.export_failed, &[("reason", reason.as_str())]);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                return Err(text);
            }
            exported += 1;
        }
        self.notes_panel.bulk_select_mode = false;
        self.notes_panel.bulk_selected.clear();
        let dir_label = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| dir.display().to_string());
        self.toast(
            Tone::Positive,
            copy::fill(
                strings.toast_bulk_exported,
                &[
                    ("count", &exported.to_string()),
                    ("dir", dir_label.as_str()),
                ],
            ),
            None,
            cx,
        );
        cx.notify();
        Ok(exported)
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
    /// `{{var}}` / `{{var:default}}` parameter-fill dialog when placeholders are present,
    /// always unescaping `\{{` literals even when no placeholders exist (R6).
    pub(crate) fn stage_terminal_command_or_template(
        &mut self,
        code: &str,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        self.handle_note_code_command_for_note(
            None,
            None,
            code.to_owned(),
            execute,
            always_confirm,
            true,
            cx,
        );
    }

    /// Resolves built-in non-secret session/host variable values live from the active session (R6).
    ///
    /// Never exposes passwords, private keys, passphrases, or tokens.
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
            "user" | "username" | "host_user" => record.and_then(|r| match r {
                shellune_core::ConnectionRecord::Ssh(h) => {
                    let user = h.user().trim();
                    (!user.is_empty()).then(|| user.to_owned())
                }
                shellune_core::ConnectionRecord::Rdp(h) => h
                    .user()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned),
                shellune_core::ConnectionRecord::Vnc(h) => h
                    .user()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned),
                shellune_core::ConnectionRecord::Telnet(h) => h
                    .user()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned),
                shellune_core::ConnectionRecord::Serial(_) => None,
            }),
            "cwd" | "session_cwd" => self.active_pane().and_then(|p| p.read(cx).directory()),
            _ => None,
        }
    }

    /// Returns `Some((expected_label, actual_label))` when `note` is bound to a specific
    /// host or group and the currently active terminal session belongs to a different target (R6).
    fn note_scope_mismatch(&self, note: &Note) -> Option<(String, String)> {
        self.active?;
        let (session_host, session_group) = self.active_session_host_and_group();
        let strings = copy::notes_for(self.workspace.locale());
        let actual_label = match session_host.and_then(|hid| self.book.connection(hid)) {
            Some(rec) => rec.name().to_owned(),
            None => strings.host_mismatch_local.to_owned(),
        };
        match note.scope() {
            NoteScope::Global => None,
            NoteScope::Host { host_id } => {
                if session_host == Some(*host_id) {
                    None
                } else {
                    let expected = self
                        .book
                        .connection(*host_id)
                        .map(|r| r.name().to_owned())
                        .unwrap_or_else(|| strings.dangling_host.to_owned());
                    Some((expected, actual_label))
                }
            }
            NoteScope::Group { group_path } => {
                if session_group
                    .as_ref()
                    .is_some_and(|g| g.starts_with(group_path))
                {
                    None
                } else {
                    Some((group_path.to_canonical(), actual_label))
                }
            }
        }
    }

    /// Finds an open session tab matching `scope` (`Host` or `Group`), if any (R6).
    fn find_matching_open_session(&self, scope: &NoteScope) -> Option<SessionId> {
        let target_matches = |session_id: SessionId| -> bool {
            let Some(session) = self.workspace.session(session_id) else {
                return false;
            };
            let host_id = match session.kind() {
                SessionKind::Remote { host }
                | SessionKind::Rdp { host }
                | SessionKind::Vnc { host }
                | SessionKind::Serial { host }
                | SessionKind::Telnet { host } => Some(*host),
                SessionKind::Local { .. } => None,
            };
            match scope {
                NoteScope::Global => false,
                NoteScope::Host { host_id: expected } => host_id == Some(*expected),
                NoteScope::Group { group_path } => host_id
                    .and_then(|hid| self.book.connection(hid))
                    .and_then(|rec| rec.group_path())
                    .is_some_and(|g| g.starts_with(group_path)),
            }
        };
        self.panes
            .iter()
            .map(|open| open.tag.session)
            .find(|sid| target_matches(*sid))
    }

    /// Jumps to an open session matching `scope`, or initiates a connection when `scope`
    /// points to a saved host without an open session (R6).
    fn notes_jump_or_connect_scope(
        &mut self,
        scope: &NoteScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notes_panel.pending_mismatch_run = None;
        if let Some(session_id) = self.find_matching_open_session(scope) {
            if self.workspace.destination() == Destination::Notes {
                self.open_right_dock_tool(crate::app::workbench::DockTool::Notes, cx);
                self.sync_session_side_panel_from_dock();
                if self.notes_panel.editor.is_none() {
                    self.notes_panel.side_detail = self.notes_panel.selected;
                    self.notes_panel.list_focus_pending = true;
                }
            }
            self.activate_in(session_id, window, cx);
            cx.notify();
            return;
        }
        if let NoteScope::Host { host_id } = scope
            && self.book.connection(*host_id).is_some()
        {
            if self.workspace.destination() == Destination::Notes {
                self.workspace.select(Destination::Hosts);
            }
            self.connect_saved_connection(*host_id, cx);
            cx.notify();
        }
    }

    /// Resets per-(note, session) Runbook step execution tracking (R6).
    pub(super) fn notes_reset_runbook_run(&mut self, note_id: NoteId, cx: &mut Context<Self>) {
        let key = (note_id, self.active);
        if let Some(run) = self.notes_panel.runbook_runs.get_mut(&key) {
            run.reset();
        }
        if let Some(sid) = self.active {
            self.notes_panel
                .pending_runbook_confirm
                .retain(|&session, pending| !(session == sid && pending.note_id == note_id));
        }
        self.notes_panel.pending_mismatch_run = None;
        cx.notify();
    }

    /// Manually updates a Runbook step's status (useful when a remote shell lacks OSC 133/633, R6).
    pub(super) fn notes_mark_runbook_step(
        &mut self,
        note_id: NoteId,
        step_index: usize,
        status: RunbookStepStatus,
        cx: &mut Context<Self>,
    ) {
        let key = (note_id, self.active);
        let run = self.notes_panel.runbook_runs.entry(key).or_default();
        let entry = run.steps.entry(step_index).or_default();
        entry.status = status;
        run.active_step = Some(step_index);
        cx.notify();
    }

    /// Stages a resolved command into the active terminal and tracks Runbook step
    /// status accurately across `Empty`, `Waiting` (`PendingPaste` confirmation), and
    /// `Written` outcomes (R6).
    ///
    /// * `Empty` / no live terminal: leaves step status untouched and starts no poller.
    /// * `Waiting`: records a [`PendingRunbookStep`] without marking `Submitted` yet;
    ///   [`Self::notes_on_runbook_paste_confirmed`] promotes to `Submitted` and begins
    ///   polling only when the user confirms the terminal dialog, while
    ///   [`Self::notes_on_runbook_paste_cancelled`] drops it cleanly without polling.
    /// * `Written`: immediately marks `Submitted` and begins completion observation.
    fn stage_runbook_command_and_track(
        &mut self,
        note_id: Option<NoteId>,
        step_index: Option<usize>,
        resolved: &str,
        execute: bool,
        always_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        let active_session = self.active;
        let pane_before = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane().cloned())
            .flatten();
        let prev_completed = pane_before
            .as_ref()
            .map(|p| p.read(cx).terminal_progress().completed_blocks);

        let offer = self.stage_terminal_command(resolved, execute, always_confirm, cx);

        if !execute {
            return;
        }
        let (Some(nid), Some(step_idx)) = (note_id, step_index) else {
            return;
        };
        match offer {
            Some(SnippetOffer::Written) => {
                if let (Some(pane), Some(prev_count)) = (pane_before, prev_completed) {
                    self.begin_runbook_step_watch(
                        nid,
                        step_idx,
                        active_session,
                        pane,
                        prev_count,
                        cx,
                    );
                }
            }
            Some(SnippetOffer::Waiting) => {
                if let Some(sid) = active_session {
                    let generation = self
                        .notes_panel
                        .runbook_runs
                        .get(&(nid, Some(sid)))
                        .map_or(0, |r| r.generation);
                    self.notes_panel.pending_runbook_confirm.insert(
                        sid,
                        PendingRunbookStep {
                            note_id: nid,
                            step_index: step_idx,
                            generation,
                        },
                    );
                }
            }
            Some(SnippetOffer::Empty) | None => {}
        }
    }

    /// Called when the user confirms a `PendingPaste` terminal dialog for `session_id`:
    /// promotes any staged Runbook step to `Submitted` and starts completion observation
    /// from the pane's current `completed_blocks` baseline (R6).
    pub(super) fn notes_on_runbook_paste_confirmed(
        &mut self,
        session_id: SessionId,
        pane: &gpui::Entity<TerminalPane>,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.notes_panel.pending_runbook_confirm.remove(&session_id) else {
            return;
        };
        let current_gen = self
            .notes_panel
            .runbook_runs
            .get(&(pending.note_id, Some(session_id)))
            .map_or(0, |r| r.generation);
        if current_gen != pending.generation {
            return;
        }
        let baseline = pane.read(cx).terminal_progress().completed_blocks;
        self.begin_runbook_step_watch(
            pending.note_id,
            pending.step_index,
            Some(session_id),
            pane.clone(),
            baseline,
            cx,
        );
    }

    /// Called when the user cancels a `PendingPaste` terminal dialog (or confirms an empty
    /// edited command): drops any pending Runbook confirmation without marking the step
    /// `Submitted` or polling unrelated terminal commands (R6).
    pub(super) fn notes_on_runbook_paste_cancelled(&mut self, session_id: SessionId) {
        self.notes_panel.pending_runbook_confirm.remove(&session_id);
    }

    fn begin_runbook_step_watch(
        &mut self,
        nid: NoteId,
        step_idx: usize,
        session_id: Option<SessionId>,
        pane: gpui::Entity<TerminalPane>,
        prev_count: u64,
        cx: &mut Context<Self>,
    ) {
        let key = (nid, session_id);
        let generation = {
            let run = self.notes_panel.runbook_runs.entry(key).or_default();
            run.active_step = Some(step_idx);
            run.steps.insert(
                step_idx,
                RunbookStepRecord {
                    status: RunbookStepStatus::Submitted,
                    exit_code: None,
                    output_excerpt: None,
                },
            );
            run.generation
        };
        let pane_weak = pane.downgrade();
        cx.spawn(async move |this, cx| {
            // Poll up to ~30 seconds after the command is actually written for a newly
            // completed OSC 133/633 command block.
            for _ in 0..150u32 {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let completed = match pane_weak.upgrade() {
                    Some(pane) => {
                        let Ok(block) = cx
                            .update(|app| pane.read(app).latest_completed_block_since(prev_count))
                        else {
                            return;
                        };
                        block
                    }
                    None => return,
                };
                let Some(block) = completed else {
                    // Bail early if the run was reset or the session closed/restarted.
                    let still_valid = this
                        .update(cx, |view, _cx| {
                            view.notes_panel
                                .runbook_runs
                                .get(&key)
                                .is_some_and(|run| run.generation == generation)
                        })
                        .unwrap_or(false);
                    if !still_valid {
                        return;
                    }
                    continue;
                };
                let (status, exit_code) = match block.status {
                    BlockStatus::Exited(0) => (RunbookStepStatus::Succeeded, Some(0)),
                    BlockStatus::Exited(code) => (RunbookStepStatus::Failed, Some(code)),
                    BlockStatus::Unknown => (RunbookStepStatus::Succeeded, None),
                    BlockStatus::Running => continue,
                };
                let excerpt = {
                    let trimmed = block.output.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        let redacted = shellune_mcp::redact_sensitive_text(trimmed, &[]).text;
                        let bounded: String = if redacted.chars().count() > RUNBOOK_OUTPUT_MAX_CHARS
                        {
                            let mut s: String =
                                redacted.chars().take(RUNBOOK_OUTPUT_MAX_CHARS).collect();
                            s.push('…');
                            s
                        } else {
                            redacted
                        };
                        Some(bounded)
                    }
                };
                let _ = this.update(cx, |view, cx| {
                    if let Some(run) = view.notes_panel.runbook_runs.get_mut(&key)
                        && run.generation == generation
                    {
                        run.steps.insert(
                            step_idx,
                            RunbookStepRecord {
                                status,
                                exit_code,
                                output_excerpt: excerpt,
                            },
                        );
                        cx.notify();
                    }
                });
                return;
            }
        })
        .detach();
    }

    /// Handles a code-block Insert or Run click inside a Runbook note or AI reply (R6).
    ///
    /// * Checks host/group scope mismatch on bound notes before executing on a different terminal.
    /// * Always unescapes `\{{` -> `{{` even when there are no template variables.
    /// * When `{{var}}` / `{{var:default}}` placeholders exist, opens the parameter-fill
    ///   dialog with live built-in session vars taking priority over per-session custom vars
    ///   and inline defaults.
    #[allow(clippy::too_many_arguments)]
    fn handle_note_code_command_for_note(
        &mut self,
        note_id: Option<NoteId>,
        step_index: Option<usize>,
        code: String,
        execute: bool,
        always_confirm: bool,
        bypass_mismatch: bool,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let mismatch = note_id
            .and_then(|nid| self.notes.get(nid))
            .and_then(|note| self.note_scope_mismatch(note));
        let specs = extract_template_var_specs(&code);

        if specs.is_empty() {
            if execute
                && !bypass_mismatch
                && let (Some(nid), Some((expected_label, actual_label))) = (note_id, mismatch)
            {
                self.notes_panel.pending_mismatch_run = Some(PendingMismatchRun {
                    note_id: nid,
                    step_index,
                    code,
                    execute,
                    always_confirm,
                    expected_label,
                    actual_label,
                });
                cx.notify();
                return;
            }
            // Single-pass literal substitution still unescapes `\{{` -> `{{` (R6).
            let resolved = substitute_template_vars(&code, &HashMap::new());
            self.stage_runbook_command_and_track(
                note_id,
                step_index,
                &resolved,
                execute,
                always_confirm,
                cx,
            );
            return;
        }

        let host_mismatch_notice = mismatch.map(|(expected, actual)| {
            copy::fill(
                strings.host_mismatch_body,
                &[("expected", expected.as_str()), ("actual", actual.as_str())],
            )
        });
        let vars: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
        let mut prefilled_from_builtin = Vec::with_capacity(specs.len());
        let mut prefilled_from_session = Vec::with_capacity(specs.len());
        let fields: Vec<gpui::Entity<TextField>> = specs
            .iter()
            .map(|spec| {
                let placeholder =
                    copy::fill(strings.template_var_placeholder, &[("var", &spec.name)]);
                // Priority: live built-in active-session vars > current session custom vars > inline :default.
                let initial =
                    if let Some(builtin) = self.builtin_session_template_var(&spec.name, cx) {
                        prefilled_from_builtin.push(true);
                        prefilled_from_session.push(false);
                        Some(builtin)
                    } else if !is_builtin_template_var(&spec.name)
                        && let Some(remembered) = self
                            .notes_panel
                            .remembered_session_var(self.active, &spec.name)
                    {
                        prefilled_from_builtin.push(false);
                        prefilled_from_session.push(true);
                        Some(remembered.to_owned())
                    } else if let Some(default) = spec.default.clone().filter(|d| !d.is_empty()) {
                        prefilled_from_builtin.push(false);
                        prefilled_from_session.push(false);
                        Some(default)
                    } else {
                        prefilled_from_builtin.push(false);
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
        self.notes_panel.pending_mismatch_run = None;
        self.notes_panel.template_fill = Some(NoteTemplateFill {
            note_id,
            step_index,
            template: code,
            vars,
            specs,
            prefilled_from_builtin,
            prefilled_from_session,
            fields,
            execute,
            always_confirm,
            host_mismatch_notice,
            missing_values: false,
            focus_pending: true,
        });
        cx.notify();
    }

    /// Substitutes filled parameter values literally and forwards the resolved command to
    /// [`Self::stage_runbook_command_and_track`] (preserving terminal confirmation rules, R6).
    fn confirm_note_template_fill(&mut self, cx: &mut Context<Self>) {
        let Some((note_id, step_index, template, values, execute, always_confirm)) =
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
                        dialog.note_id,
                        dialog.step_index,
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
        // Remember custom variable values scoped strictly to the active SessionId (never built-ins).
        let active_session = self.active;
        for (k, v) in &values {
            self.notes_panel
                .remember_session_var(active_session, k, v.clone());
        }
        let resolved = substitute_template_vars(&template, &values);
        self.notes_panel.template_fill = None;
        self.stage_runbook_command_and_track(
            note_id,
            step_index,
            &resolved,
            execute,
            always_confirm,
            cx,
        );
        cx.notify();
    }

    /// Ensures the in-note find [`TextField`] exists and observes query changes (R5).
    fn ensure_notes_find_field(&mut self, cx: &mut Context<Self>) {
        if self.notes_panel.find_field.is_some() {
            return;
        }
        let placeholder = copy::notes_for(self.workspace.locale()).find_placeholder;
        let view_for_submit = cx.entity().downgrade();
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field.on_submit(move |_text, _window, app| {
                let view = view_for_submit.clone();
                app.defer(move |app| {
                    let _ = view.update(app, |this, cx| this.notes_find_step(true, cx));
                });
                false
            });
            field
        });
        cx.observe(&field, |this, field, cx| {
            let next = field.read(cx).text().to_owned();
            if this.notes_panel.find_query != next {
                this.notes_panel.find_query = next.clone();
                this.notes_panel.find_active_index = 0;
                if let Some(editor) = this.notes_panel.editor.as_ref() {
                    let body = editor.body.clone();
                    body.update(cx, |area, cx| {
                        let count = area.set_find_query(Some(next.as_str()), cx);
                        if count > 0 {
                            let _ = area.select_find_match(0, cx);
                        }
                    });
                }
                cx.notify();
            }
        })
        .detach();
        self.notes_panel.find_field = Some(field);
    }

    /// Opens and focuses the in-note find bar for the current note reader or editor (R5).
    pub(super) fn notes_open_find(&mut self, cx: &mut Context<Self>) {
        self.ensure_notes_find_field(cx);
        self.notes_panel.find_open = true;
        self.notes_panel.find_focus_pending = true;
        let query = self.notes_panel.find_query.clone();
        if let Some(editor) = self.notes_panel.editor.as_ref()
            && !query.is_empty()
        {
            let body = editor.body.clone();
            body.update(cx, |area, cx| {
                let _ = area.set_find_query(Some(query.as_str()), cx);
            });
        }
        cx.notify();
    }

    /// Closes the in-note find bar and clears highlights (R5).
    pub(super) fn notes_close_find(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.find_open = false;
        self.notes_panel.find_query.clear();
        self.notes_panel.find_active_index = 0;
        self.notes_panel.find_focus_pending = false;
        if let Some(field) = self.notes_panel.find_field.clone() {
            field.update(cx, |f, cx| {
                if !f.text().is_empty() {
                    f.set_text(String::new(), cx);
                }
            });
        }
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            let body = editor.body.clone();
            body.update(cx, |area, cx| area.clear_find(cx));
        } else {
            self.notes_panel.list_focus_pending = true;
        }
        cx.notify();
    }

    /// Steps to the next (`forward = true`) or previous (`forward = false`) in-note match (R5).
    fn notes_find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let query = self.notes_panel.find_query.clone();
        if query.is_empty() {
            return;
        }
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            if editor.mode == NoteEditorMode::Preview {
                let draft_title = editor.title.read(cx).text().to_owned();
                let draft_body = editor.body.read(cx).text().to_owned();
                let blocks = note_blocks_for_display(&draft_title, &draft_body);
                let total = count_markdown_find_matches(&blocks, &query);
                if total == 0 {
                    self.notes_panel.find_active_index = 0;
                } else if forward {
                    self.notes_panel.find_active_index =
                        (self.notes_panel.find_active_index + 1) % total;
                } else {
                    self.notes_panel.find_active_index =
                        (self.notes_panel.find_active_index + total - 1) % total;
                }
                cx.notify();
                return;
            }
            let body = editor.body.clone();
            let next = body.update(cx, |area, cx| area.find_next(&query, forward, cx));
            if let Some((idx, _)) = next {
                self.notes_panel.find_active_index = idx;
            }
            cx.notify();
            return;
        }
        let total = self
            .notes_panel
            .selected
            .and_then(|id| self.notes.get(id))
            .map(|note| {
                let blocks = note_blocks_for_display(note.title(), note.body());
                count_markdown_find_matches(&blocks, &query)
            })
            .unwrap_or(0);
        if total == 0 {
            self.notes_panel.find_active_index = 0;
        } else if forward {
            self.notes_panel.find_active_index = (self.notes_panel.find_active_index + 1) % total;
        } else {
            self.notes_panel.find_active_index =
                (self.notes_panel.find_active_index + total - 1) % total;
        }
        cx.notify();
    }

    /// Renders the compact in-note find bar shared by the note reader and editor (R5).
    fn notes_find_bar(&self, total_matches: usize, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let has_query = !self.notes_panel.find_query.is_empty();
        let status_text = if !has_query {
            String::new()
        } else if total_matches == 0 {
            strings.find_no_matches.to_owned()
        } else {
            let current = (self.notes_panel.find_active_index % total_matches) + 1;
            copy::fill(
                strings.find_matches,
                &[
                    ("current", &current.to_string()),
                    ("total", &total_matches.to_string()),
                ],
            )
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "notes.find_bar".to_owned())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key.as_str() == "enter"
                    && event.keystroke.modifiers.shift
                    && event.keystroke.modifiers.number_of_modifiers() == 1
                {
                    cx.stop_propagation();
                    this.notes_find_step(false, cx);
                }
            }));
        if let Some(field) = self.notes_panel.find_field.as_ref() {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(FIND_INPUT_MIN_WIDTH))
                    .debug_selector(|| "notes.find.input".to_owned())
                    .child(field.clone()),
            );
        }
        if !status_text.is_empty() {
            bar = bar.child(
                div()
                    .flex_none()
                    .px(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(if total_matches == 0 {
                        palette::DANGER
                    } else {
                        palette::TEXT_MUTED
                    }))
                    .debug_selector(|| "notes.find.count".to_owned())
                    .child(SharedString::from(status_text)),
            );
        }
        let nav_state = if total_matches > 0 {
            ControlState::Resting
        } else {
            ControlState::Disabled
        };
        bar.child(
            components::icon_only_button_with_state(Icon::ChevronUp, nav_state, metrics)
                .id("notes.find.prev")
                .debug_selector(|| "notes.find.prev".to_owned())
                .tooltip(components::tooltip(strings.find_prev))
                .when(total_matches > 0, |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_find_step(false, cx);
                    }))
                }),
        )
        .child(
            components::icon_only_button_with_state(Icon::ChevronDown, nav_state, metrics)
                .id("notes.find.next")
                .debug_selector(|| "notes.find.next".to_owned())
                .tooltip(components::tooltip(strings.find_next))
                .when(total_matches > 0, |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_find_step(true, cx);
                    }))
                }),
        )
        .child(
            components::icon_only_button(Icon::Close, metrics)
                .id("notes.find.close")
                .debug_selector(|| "notes.find.close".to_owned())
                .tooltip(components::tooltip(strings.find_close))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_close_find(cx);
                })),
        )
    }

    /// Inserts a built-in or custom note template into the active note editor (R5).
    fn notes_apply_template_into_editor(
        &mut self,
        title_template: &str,
        tags: &[String],
        body_template: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.notes_panel.editor.as_mut() else {
            return;
        };
        let title_f = editor.title.clone();
        let body_f = editor.body.clone();
        for tag in tags {
            let _ = add_tag_chip(&mut editor.tag_chips, tag);
        }
        if !title_template.trim().is_empty() && title_f.read(cx).text().trim().is_empty() {
            title_f.update(cx, |f, cx| f.set_text(title_template.trim(), cx));
        }
        let body_empty = body_f.read(cx).text().trim().is_empty();
        body_f.update(cx, |area, cx| {
            if body_empty {
                area.replace_all(body_template, cx);
            } else {
                area.insert_text(body_template, cx);
            }
        });
        if let Some(window) = window {
            window.focus(body_f.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Inserts a saved snippet into the active note editor as a fenced shell code block (R6).
    fn notes_insert_snippet_into_editor(
        &mut self,
        snippet_body: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.notes_panel.editor.as_ref() else {
            return;
        };
        let trimmed = snippet_body.trim_end();
        if trimmed.is_empty() {
            return;
        }
        let body_f = editor.body.clone();
        let existing = body_f.read(cx).text().to_owned();
        let prefix = if existing.is_empty() || existing.ends_with("\n\n") {
            ""
        } else if existing.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        let insertion = if trimmed.starts_with("```") {
            format!("{prefix}{trimmed}\n")
        } else {
            format!("{prefix}```sh\n{trimmed}\n```\n")
        };
        body_f.update(cx, |area, cx| area.insert_text(&insertion, cx));
        if let Some(window) = window {
            window.focus(body_f.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Opens the custom note template manager modal, optionally pre-populated from the
    /// active note editor ("Save draft as template…") or from an existing template (R5).
    pub(super) fn open_note_template_manager(
        &mut self,
        editing_id: Option<String>,
        prefill_from_editor: bool,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::notes_for(self.workspace.locale());
        let metrics = self.metrics();
        let (name_init, title_init, tags_init, body_init) = if let Some(ref id) = editing_id
            && let Some(tpl) = self.notes.get_template(id)
        {
            (
                tpl.name.clone(),
                tpl.title_template.clone(),
                format_tags_input(&tpl.tags),
                tpl.body.clone(),
            )
        } else if prefill_from_editor && let Some(editor) = self.notes_panel.editor.as_ref() {
            let title = editor.title.read(cx).text().trim().to_owned();
            let tags = format_tags_input(&editor.effective_tags(cx));
            let body = editor.body.read(cx).text().to_owned();
            (title.clone(), title, tags, body)
        } else {
            (String::new(), String::new(), String::new(), String::new())
        };
        let name =
            cx.new(|cx| TextField::with_text(strings.template_name_placeholder, name_init, cx));
        let title_template =
            cx.new(|cx| TextField::with_text(strings.template_title_placeholder, title_init, cx));
        let tags = cx.new(|cx| TextField::with_text(strings.field_tags_placeholder, tags_init, cx));
        let min_h = metrics.scale(TEMPLATE_MANAGER_BODY_MIN_HEIGHT);
        let body = cx.new(|cx| {
            let mut area = TextArea::new(body_init, min_h, cx);
            area.set_fills_height(true, cx);
            area.set_placeholder(strings.field_body_placeholder, cx);
            area
        });
        TextField::wire_tab_ring(&[name.clone(), title_template.clone(), tags.clone()], cx);
        self.notes_panel.template_manager = Some(NoteTemplateManagerState {
            editing_id,
            name,
            title_template,
            tags,
            body,
            problem: None,
            focus_pending: true,
        });
        cx.notify();
    }

    /// Saves the currently edited custom template inside the template manager modal (R5).
    fn save_note_template_manager(&mut self, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let Some((editing_id, name, title_template, tags, body)) =
            self.notes_panel.template_manager.as_mut().map(|mgr| {
                mgr.problem = None;
                (
                    mgr.editing_id.clone(),
                    mgr.name.read(cx).text().to_owned(),
                    mgr.title_template.read(cx).text().to_owned(),
                    parse_tags_input(mgr.tags.read(cx).text()),
                    mgr.body.read(cx).text().to_owned(),
                )
            })
        else {
            return;
        };
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let result = match editing_id {
            Some(ref id) => self
                .notes
                .update_template(id, name, title_template, tags, body)
                .map(|()| id.clone()),
            None => self.notes.create_template(name, title_template, tags, body),
        };
        match result {
            Ok(saved_id) => {
                self.note_data_changed(cx);
                if let Some(mgr) = self.notes_panel.template_manager.as_mut() {
                    mgr.editing_id = Some(saved_id);
                    mgr.problem = None;
                }
                self.toast(Tone::Positive, strings.toast_template_saved, None, cx);
            }
            Err(error) => {
                if let Some(mgr) = self.notes_panel.template_manager.as_mut() {
                    mgr.problem = Some(error.text(locale));
                }
            }
        }
        cx.notify();
    }

    /// Deletes a custom note template by id (R5).
    fn delete_note_template(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.notes.can_write() {
            return;
        }
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        match self.notes.remove_template(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                let deleted_open = self
                    .notes_panel
                    .template_manager
                    .as_ref()
                    .is_some_and(|mgr| mgr.editing_id.as_deref() == Some(id));
                if deleted_open {
                    self.open_note_template_manager(None, false, cx);
                }
                self.toast(Tone::Positive, strings.toast_template_deleted, None, cx);
            }
            Ok(false) => {}
            Err(error) => {
                self.toast(Tone::Danger, error.text(locale), None, cx);
            }
        }
        cx.notify();
    }

    /// Renders the custom note templates manager modal overlay (R5).
    pub(super) fn notes_template_manager_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let mgr = self.notes_panel.template_manager.as_ref()?;
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let can_write = self.notes.can_write();
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.notes_panel.template_manager = None;
            cx.notify();
        };
        let (header, subtitle) = self.modal_header(
            Some(Icon::File),
            strings.template_manager_title.to_owned(),
            Some(strings.template_manager_subtitle.to_owned()),
            "notes.template_manager.close",
            cx,
            close,
        );

        let mut list_col = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(TEMPLATE_MANAGER_LIST_WIDTH))
            .min_h_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .pr(metrics.scale(spacing::TIGHT))
            .border_r_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "notes.template_manager.list".to_owned())
            .child(
                components::compact_button_with_state(
                    strings.template_new,
                    Variant::Secondary,
                    if can_write {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .w_full()
                .id("notes.template_manager.new")
                .debug_selector(|| "notes.template_manager.new".to_owned())
                .when(can_write, |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_note_template_manager(None, false, cx);
                    }))
                }),
            );
        let templates = self.notes.templates();
        if templates.is_empty() {
            list_col = list_col.child(
                div()
                    .pt(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.template_empty),
            );
        } else {
            let mut items_box = div()
                .id("notes.template_manager.items")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap(metrics.scale(spacing::HAIRLINE));
            for (idx, tpl) in templates.iter().enumerate() {
                let tpl_id = tpl.id.clone();
                let active = mgr.editing_id.as_deref() == Some(tpl.id.as_str());
                items_box = items_box.child(
                    div()
                        .id(("notes.template_manager.item", idx))
                        .debug_selector(move || format!("notes.template_manager.item.{idx}"))
                        .flex()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HALF))
                        .rounded(px(radius::SMALL))
                        .cursor_pointer()
                        .text_size(metrics.caption_size())
                        .map(|row| {
                            if active {
                                row.bg(theme::swatch(palette::ACCENT_TINT))
                                    .text_color(theme::swatch(palette::ACCENT))
                                    .font_weight(FontWeight::SEMIBOLD)
                            } else {
                                row.text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                            }
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.open_note_template_manager(Some(tpl_id.clone()), false, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(SharedString::from(tpl.name.clone())),
                        ),
                );
            }
            list_col = list_col.child(items_box);
        }

        let form_col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                components::field_row(strings.template_name_field, metrics)
                    .child(div().flex_1().min_w_0().child(mgr.name.clone())),
            )
            .child(
                components::field_row(strings.template_title_field, metrics)
                    .child(div().flex_1().min_w_0().child(mgr.title_template.clone())),
            )
            .child(
                components::field_row(strings.field_tags, metrics)
                    .child(div().flex_1().min_w_0().child(mgr.tags.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(metrics.scale(TEMPLATE_MANAGER_BODY_MIN_HEIGHT))
                    .w_full()
                    .min_w_0()
                    .child(mgr.body.clone()),
            )
            .when_some(mgr.problem.as_ref(), |col, problem| {
                col.child(
                    div()
                        .debug_selector(|| "notes.template_manager.problem".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .whitespace_normal()
                        .child(SharedString::from(problem.clone())),
                )
            });

        let body = div()
            .flex()
            .w_full()
            .min_w_0()
            .h(metrics.scale(TEMPLATE_MANAGER_MAX_HEIGHT))
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::SNUG))
            .child(list_col)
            .child(form_col)
            .into_any_element();

        let editing_id = mgr.editing_id.clone();
        let editor_open = self.notes_panel.editor.is_some();
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::LOOSE))
            .py(metrics.scale(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .when_some(editing_id, |bar, id| {
                bar.child(
                    components::button_with_state(
                        strings.delete,
                        Variant::Danger,
                        if can_write {
                            ControlState::Resting
                        } else {
                            ControlState::Disabled
                        },
                        metrics,
                    )
                    .id("notes.template_manager.delete")
                    .debug_selector(|| "notes.template_manager.delete".to_owned())
                    .when(can_write, |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            this.delete_note_template(&id, cx);
                        }))
                    }),
                )
            })
            .when(editor_open, |bar| {
                bar.child(
                    components::button(strings.template_insert_btn, Variant::Secondary, metrics)
                        .id("notes.template_manager.insert")
                        .debug_selector(|| "notes.template_manager.insert".to_owned())
                        .on_click(cx.listener(|this, _event, window, cx| {
                            let Some(mgr) = this.notes_panel.template_manager.as_ref() else {
                                return;
                            };
                            let title_tpl = mgr.title_template.read(cx).text().to_owned();
                            let tags = parse_tags_input(mgr.tags.read(cx).text());
                            let body_tpl = mgr.body.read(cx).text().to_owned();
                            this.notes_panel.template_manager = None;
                            this.notes_apply_template_into_editor(
                                &title_tpl,
                                &tags,
                                &body_tpl,
                                Some(window),
                                cx,
                            );
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                components::button(strings.cancel, Variant::Ghost, metrics)
                    .id("notes.template_manager.cancel")
                    .debug_selector(|| "notes.template_manager.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_panel.template_manager = None;
                        cx.notify();
                    })),
            )
            .child(
                components::button_with_state(
                    strings.template_save_btn,
                    Variant::Primary,
                    if can_write {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .id("notes.template_manager.save")
                .debug_selector(|| "notes.template_manager.save".to_owned())
                .when(can_write, |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.save_note_template_manager(cx);
                    }))
                }),
            );

        let dismiss = cx.listener(move |this, _event, _window, cx| close(this, cx));
        Some(self.modal_with(
            window,
            "notes.template_manager",
            TEMPLATE_MANAGER_MODAL_WIDTH,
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

    /// Builds Markdown options for the Runbook notes reader: clickable heading anchors,
    /// in-note find highlighting, Save-to-Snippet code action, read-only-guarded task
    /// checkbox toggle, and host-mismatch + `{{var}}` interception (R5, R6).
    fn notes_reader_markdown_options(&self, id: NoteId, cx: &mut Context<Self>) -> MarkdownOptions {
        let live_terminal = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live());
        let allow_save_snippet = self.snippets.can_write();
        let can_write_notes = self.notes.can_write();
        let view_for_actions = cx.entity().downgrade();
        let view_for_tasks = cx.entity().downgrade();
        let find_query = (self.notes_panel.find_open && !self.notes_panel.find_query.is_empty())
            .then(|| SharedString::from(self.notes_panel.find_query.clone()));
        let active_find = find_query
            .as_ref()
            .map(|_| self.notes_panel.find_active_index);

        let mut opts = self
            .markdown_options("notes", cx)
            .with_actions(CodeActions {
                live_terminal,
                allow_save_snippet,
                allow_save_note: false,
                on_action: Rc::new(move |action, block, _window, cx| {
                    let code = block.code.clone();
                    let block_index = block.index;
                    let copy_key = SharedString::from(format!("notes.code.copy.{block_index}"));
                    let _ = view_for_actions.update(cx, |view, cx| match action {
                        CodeAction::Copy => view.copy_text_with_feedback(code, copy_key, cx),
                        CodeAction::Insert => {
                            view.handle_note_code_command_for_note(
                                Some(id),
                                Some(block_index),
                                code,
                                false,
                                false,
                                false,
                                cx,
                            );
                        }
                        CodeAction::Run => {
                            view.handle_note_code_command_for_note(
                                Some(id),
                                Some(block_index),
                                code,
                                true,
                                true,
                                false,
                                cx,
                            );
                        }
                        CodeAction::SaveSnippet => view.open_snippet_editor_prefilled(&code, cx),
                        CodeAction::SaveNote => {
                            view.open_note_draft_from_terminal_selection(code, cx);
                        }
                    });
                }),
            })
            .with_heading_anchors(self.notes_panel.heading_anchors.clone())
            .with_find_query(find_query, active_find);

        if can_write_notes {
            opts = opts.with_on_toggle_task(Rc::new(move |line_index, _window, cx| {
                let _ = view_for_tasks.update(cx, |view, cx| {
                    view.toggle_note_task(id, line_index, cx);
                });
            }));
        }
        opts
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
                .prefilled_from_builtin
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                Some(strings.template_builtin_hint.to_owned())
            } else if dialog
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
            .when_some(dialog.host_mismatch_notice.as_ref(), |col, notice| {
                col.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "notes.template_fill.host_mismatch".to_owned())
                        .flex_col()
                        .items_start()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(strings.host_mismatch_title),
                        )
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .child(SharedString::from(notice.clone())),
                        ),
                )
            })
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
        if !self.notes.can_write() {
            return;
        }
        let locale = self.workspace.locale();
        match self.notes.remove(id) {
            Ok(true) => {
                self.note_data_changed(cx);
                self.notes_panel.pending_delete = None;
                self.notes_panel.bulk_selected.remove(&id);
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
        if !self.notes.can_write() {
            return;
        }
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
        let query = self.notes_panel.query.as_str();
        let query_lower = query.trim().to_lowercase();
        let active_tags = self.notes_panel.active_tag_filters();
        let matches_query_and_tags = |note: &&Note| -> bool {
            let query_ok = note.matches_query(query)
                || (!query_lower.is_empty()
                    && note
                        .scope()
                        .host_id()
                        .and_then(|hid| self.book.connection(hid))
                        .is_some_and(|rec| {
                            contains_lowercase_needle(rec.name(), &query_lower)
                                || match rec {
                                    shellune_core::ConnectionRecord::Ssh(h) => {
                                        contains_lowercase_needle(h.address(), &query_lower)
                                    }
                                    shellune_core::ConnectionRecord::Rdp(h) => {
                                        contains_lowercase_needle(h.address(), &query_lower)
                                    }
                                    shellune_core::ConnectionRecord::Vnc(h) => {
                                        contains_lowercase_needle(h.address(), &query_lower)
                                    }
                                    shellune_core::ConnectionRecord::Telnet(h) => {
                                        contains_lowercase_needle(h.address(), &query_lower)
                                    }
                                    shellune_core::ConnectionRecord::Serial(h) => {
                                        contains_lowercase_needle(h.device(), &query_lower)
                                    }
                                }
                        }));
            query_ok && active_tags.iter().all(|tag| note.has_tag(tag))
        };
        let mut out: Vec<&Note> = match &self.notes_panel.scope_filter {
            NotesFilter::Session => {
                let mut session_notes = self
                    .notes
                    .book()
                    .for_session(session_host, session_group.as_ref());
                session_notes.retain(|note| matches_query_and_tags(note));
                session_notes
            }
            NotesFilter::All => self
                .notes
                .notes()
                .iter()
                .filter(matches_query_and_tags)
                .collect(),
            NotesFilter::Global => self
                .notes
                .notes()
                .iter()
                .filter(|note| note.scope().is_global() && matches_query_and_tags(note))
                .collect(),
            NotesFilter::Host(host_id) => self
                .notes
                .notes()
                .iter()
                .filter(|note| {
                    note.scope().host_id() == Some(*host_id) && matches_query_and_tags(note)
                })
                .collect(),
            NotesFilter::Group(group_path) => self
                .notes
                .notes()
                .iter()
                .filter(|note| {
                    note.scope().group_path() == Some(group_path) && matches_query_and_tags(note)
                })
                .collect(),
            NotesFilter::Dangling => self
                .notes
                .notes()
                .iter()
                .filter(|note| self.note_is_dangling(note) && matches_query_and_tags(note))
                .collect(),
        };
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
                    .then_with(|| cmp_str_lowercase(a.title(), b.title())),
                NotesSort::Title => cmp_str_lowercase(a.title(), b.title())
                    .then_with(|| Reverse(a.updated_unix()).cmp(&Reverse(b.updated_unix()))),
            };
            pin_cmp
                .then(scope_cmp)
                .then(order_cmp)
                .then_with(|| a.id().cmp(&b.id()))
        });
        out
    }

    pub(super) fn ensure_selected_note(&mut self) {
        let first_id = {
            let visible = self.filtered_notes();
            if let Some(selected) = self.notes_panel.selected
                && visible.iter().any(|note| note.id() == selected)
            {
                return;
            }
            visible.first().map(|note| note.id())
        };
        self.notes_panel.selected = first_id;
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

    /// Returns every tag in the library paired with its note count (sorted case-insensitively) (R5).
    fn all_note_tags_with_counts(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut seen_in_note = HashSet::new();
        for note in self.notes.notes() {
            seen_in_note.clear();
            for tag in note.tags() {
                let key = tag.to_lowercase();
                if seen_in_note.insert(key.clone()) {
                    counts
                        .entry(key)
                        .and_modify(|(_, count)| *count += 1)
                        .or_insert_with(|| (tag.clone(), 1));
                }
            }
        }
        counts.into_values().collect()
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

    /// Whether the full-screen Notes workspace has enough width to keep the left
    /// navigation rail inline beside the inset sheet (vs collapsing behind an overlay drawer).
    fn notes_wide_three_pane(&self, viewport_width: Pixels) -> bool {
        let metrics = self.metrics();
        let threshold = if self.notes_panel.editor.is_some() {
            NOTES_THREE_PANE_EDITOR_MIN_WIDTH
        } else {
            NOTES_THREE_PANE_MIN_WIDTH
        };
        viewport_width >= metrics.scale(threshold)
    }

    /// Whether the full-screen Notes navigation rail is currently displayed as an overlay drawer.
    fn notes_nav_drawer_open(&self, viewport_width: Pixels) -> bool {
        self.workspace.destination() == Destination::Notes
            && self.tool.is_none()
            && self.notes_panel.nav_rail_open
            && !self.notes_wide_three_pane(viewport_width)
    }

    /// Whether the current Notes surface is wide enough for side-by-side editor Split
    /// mode (editor + live Markdown preview). Narrow 720×480 windows return `false` so
    /// the editor auto-falls back to single-pane Edit / Preview switching (R5, R6).
    fn notes_editor_split_available(&self, window: &Window) -> bool {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        if self.workspace.destination() == Destination::Notes && self.tool.is_none() {
            let editing = self.notes_panel.editor.is_some();
            let wide_three_pane = self.notes_wide_three_pane(viewport.width);
            let two_pane = if editing {
                viewport.width >= metrics.scale(NOTES_TWO_PANE_EDITOR_MIN_WIDTH)
            } else {
                viewport.width >= metrics.scale(NOTES_TWO_PANE_MIN_WIDTH)
            };
            if !two_pane {
                return false;
            }
            let show_list = !self.filtered_notes().is_empty();
            let canvas_width = viewport.width
                - metrics.scale(components::ACTIVITY_RAIL_WIDTH)
                - if wide_three_pane {
                    metrics.scale(NOTES_NAV_RAIL_WIDTH)
                } else {
                    px(0.0)
                }
                - if show_list {
                    metrics.scale(NOTES_LIST_WIDTH)
                } else {
                    px(0.0)
                };
            return canvas_width >= metrics.scale(NOTE_WORKSPACE_EDITOR_SPLIT_MIN_WIDTH);
        }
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

    /// The filter button beside the search: the shared face, tinted while its filters are
    /// shown or while one of them narrows the list (R7).
    fn notes_filter_button(
        &self,
        id: &'static str,
        open: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        self.panel_stop(
            components::icon_only_button(Icon::Filter, metrics)
                .flex_none()
                .id(id),
        )
        .debug_selector(move || id.to_owned())
        .when(open || self.notes_filtered(), |btn| {
            btn.bg(theme::swatch(palette::ACCENT_TINT))
                .text_color(theme::swatch(palette::ACCENT_ON_TINT))
        })
        .tooltip(components::tooltip(strings.filter_menu))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            toggle(this);
            cx.notify();
        }))
    }

    /// The full-screen workspace's filter button, which opens the navigation rail as a
    /// drawer where the window has no room for it beside the list.
    fn notes_fullscreen_nav_toggle_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.notes_filter_button(
            "notes.fullscreen.nav_toggle",
            self.notes_panel.nav_rail_open,
            |this| this.notes_panel.nav_rail_open = !this.notes_panel.nav_rail_open,
            cx,
        )
    }

    /// Dock-back button shown inside the full-screen Notes workspace only when a terminal is open.
    fn notes_fullscreen_dock_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let shared = copy::shared_for(self.workspace.locale());
        self.panel_stop(
            components::icon_only_button(Icon::SplitRight, metrics)
                .flex_none()
                .id("notes.fullscreen.dock"),
        )
        .debug_selector(|| "notes.fullscreen.dock".to_owned())
        .tooltip(components::tooltip(shared.dock_side_panel))
        .on_click(cx.listener(|this, _event, window, cx| {
            this.dock_fullscreen_to_side_panel(super::SessionSidePanel::Notes, window, cx);
        }))
    }

    /// Renders the full-screen Runbook notes workspace (`Destination::Notes`) (R3, R5).
    ///
    /// Uses the unified Chrome-sidebar + single `workspace_inset_sheet` spatial grammar:
    /// * Left Chrome navigation rail (`notes_navigation_rail`, 212px) rendered inline on `CHROME`
    ///   surface when `wide_three_pane` is true, or as an elevated overlay drawer with backdrop
    ///   scrim when toggled open at narrower widths (matching `ai_fullscreen_page`).
    /// * Right single `workspace_inset_sheet`:
    ///   - Empty (`editor.is_none() && visible.is_empty()`): single centered guided empty canvas
    ///     (no duplicate empty list + empty detail columns).
    ///   - Browse/Read (`editor.is_none() && !visible.is_empty()`): streamlined single-row list
    ///     toolbar + refined list column beside a centered editorial document canvas.
    ///   - Edit (`editor.is_some()`): clean in-place frameless editor (full sheet width when
    ///     `visible.is_empty()`, or beside the list column when notes exist on wide viewports).
    pub(super) fn notes_fullscreen_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let editing = self.notes_panel.editor.as_ref();
        let wide_three_pane = self.notes_wide_three_pane(viewport.width);
        let two_pane = if editing.is_some() {
            viewport.width >= metrics.scale(NOTES_TWO_PANE_EDITOR_MIN_WIDTH)
        } else {
            viewport.width >= metrics.scale(NOTES_TWO_PANE_MIN_WIDTH)
        };
        let rail_inline = wide_three_pane;
        let rail_overlay = !wide_three_pane && self.notes_panel.nav_rail_open;
        let can_dock = self.can_dock_to_side_panel();

        // Read/write error banners span cleanly at the top of the inset sheet.
        let mut banners = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE));
        let mut has_banners = false;
        if let Some(problem) = self.notes.read_problem() {
            has_banners = true;
            banners = banners.child(self.notes_read_error_callout(problem, cx));
        }
        if let Some(problem) = self.notes.write_problem()
            && let Some(callout) = self.notes_write_error_callout(problem)
        {
            has_banners = true;
            banners = banners.child(callout);
        }

        let visible = self.filtered_notes();
        let editor_split_available = self.notes_editor_split_available(window);

        let workspace_body: Stateful<Div> = if editing.is_none() && visible.is_empty() {
            // Single centered guided empty canvas across the whole inset sheet (eliminating
            // duplicate "No runbook notes yet" across list and detail columns, R5).
            let library_empty = self.notes.notes().is_empty();
            let narrowed = self.notes_narrowed();
            let show_search = !library_empty || !self.notes_panel.query.trim().is_empty();
            let show_top_strip = !wide_three_pane || show_search || narrowed || can_dock;

            let mut empty_sheet = div()
                .id("notes.fullscreen.body")
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll();
            if let Some(focus) = self.notes_panel.focus.as_ref() {
                empty_sheet = empty_sheet.track_focus(focus).on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        this.notes_list_key(event, false, window, cx);
                    },
                ));
            }
            if show_top_strip {
                let mut left = div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT));
                if show_search {
                    left = left.child(
                        self.notes_workspace_list_toolbar(&visible, !wide_three_pane, cx)
                            .max_w(metrics.scale(NOTES_LIST_WIDTH)),
                    );
                } else if !wide_three_pane {
                    left = left.child(self.notes_fullscreen_nav_toggle_button(cx));
                }
                let mut strip = div()
                    .flex()
                    .flex_none()
                    .items_start()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .pt(metrics.scale(spacing::SNUG))
                    .child(left);
                if can_dock {
                    strip = strip.child(self.notes_fullscreen_dock_button(cx));
                }
                empty_sheet = empty_sheet.child(strip);
            }
            empty_sheet.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::LOOSE))
                    .debug_selector(|| "notes.fullscreen.canvas".to_owned())
                    .child(self.notes_empty_state(true, cx)),
            )
        } else if let Some(editor) = editing {
            // In-place frameless editor: full sheet width when no notes exist yet (cleanly
            // avoiding any empty-state occlusion) or beside the list column on wide viewports.
            let show_list = two_pane && !visible.is_empty();
            let editor_canvas = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .px(metrics.scale(spacing::LOOSE))
                .py(metrics.scale(spacing::SNUG))
                .debug_selector(|| "notes.fullscreen.canvas".to_owned())
                .child(self.notes_editor_view(
                    editor,
                    None,
                    editor_split_available,
                    NotesEditorSurface {
                        frameless_workspace: true,
                        show_nav_toggle: !wide_three_pane && !show_list,
                        show_dock: can_dock,
                    },
                    cx,
                ));
            if show_list {
                div()
                    .id("notes.fullscreen.body")
                    .flex()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .debug_selector(|| "notes.workspace.three_pane".to_owned())
                    .child(self.notes_workspace_list_pane(&visible, !wide_three_pane, cx))
                    .child(editor_canvas)
            } else {
                div()
                    .id("notes.fullscreen.body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(editor_canvas)
            }
        } else if two_pane {
            let right_canvas = if let Some(note) = self.active_note_in(&visible) {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .debug_selector(|| "notes.fullscreen.canvas".to_owned())
                    .child(self.note_workspace_detail_view(note, can_dock, cx))
            } else {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::SNUG))
                    .debug_selector(|| "notes.fullscreen.canvas".to_owned())
                    .child(self.notes_empty_state(true, cx))
            };

            let mut row = div()
                .id("notes.fullscreen.body")
                .flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .debug_selector(|| "notes.workspace.three_pane".to_owned());
            if let Some(focus) = self.notes_panel.focus.as_ref() {
                row = row.track_focus(focus).on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        this.notes_list_key(event, false, window, cx);
                    },
                ));
            }
            row.child(self.notes_workspace_list_pane(&visible, !wide_three_pane, cx))
                .child(right_canvas)
        } else {
            // Narrow viewport (< 760px): overlay nav rail drawer + stacked list/detail.
            let mut narrow = div()
                .id("notes.fullscreen.body")
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .px(metrics.scale(spacing::SNUG))
                .py(metrics.scale(spacing::TIGHT))
                .gap(metrics.scale(spacing::TIGHT));
            if let Some(focus) = self.notes_panel.focus.as_ref() {
                narrow = narrow.track_focus(focus).on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        this.notes_list_key(event, false, window, cx);
                    },
                ));
            }
            narrow = narrow.child(self.notes_workspace_list_pane_narrow(&visible, can_dock, cx));
            if let Some(note) = self.active_note_in(&visible) {
                narrow = narrow.child(self.note_detail_view(note, NotesFit::Stacked, cx));
            }
            narrow
        };

        let sheet_inner = div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .when(has_banners, |sheet| {
                sheet.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::LOOSE))
                        .pt(metrics.scale(spacing::TIGHT))
                        .child(banners),
                )
            })
            .child(workspace_body);

        let sheet =
            super::workspace_inset_sheet(sheet_inner, !rail_inline, Some("notes.sheet"), metrics);

        let mut page = div()
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(palette::CHROME))
            .debug_selector(|| "notes.fullscreen".to_owned());
        if rail_inline {
            page = page.child(self.notes_navigation_rail(false, cx));
        }
        page = page.child(sheet);
        if rail_overlay {
            let drawer = self.notes_navigation_rail(true, cx);
            page = page.child(
                div()
                    .id("notes.nav.drawer.scrim")
                    .debug_selector(|| "notes.nav.drawer.scrim".to_owned())
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .bg(theme::scrim())
                    .child(drawer)
                    .child(div().flex_1().h_full().on_any_mouse_down(cx.listener(
                        |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.notes_panel.nav_rail_open = false;
                            cx.notify();
                        },
                    ))),
            );
        }
        page
    }

    /// Left knowledge-base navigation rail drawn directly on `CHROME` surface beside the
    /// workspace inset sheet (when `as_drawer == false`) or as an elevated overlay drawer
    /// over a backdrop scrim on narrower viewports (when `as_drawer == true`) (R3, R5).
    fn notes_navigation_rail(&self, as_drawer: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        div()
            .id("notes.nav.rail")
            .debug_selector(|| "notes.nav.rail".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(NOTES_NAV_RAIL_WIDTH))
            .h_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.nav_scroll)
            .p(metrics.scale(if as_drawer {
                spacing::SNUG
            } else {
                spacing::TIGHT
            }))
            .gap(metrics.scale(spacing::SNUG))
            .when(as_drawer, |bar| {
                bar.bg(theme::swatch(palette::OVERLAY))
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER_STRONG))
                    .rounded_r(px(radius::XLARGE))
                    .elevation(Elevation::Overlay)
            })
            .when(!as_drawer, |bar| bar.bg(theme::swatch(palette::CHROME)))
            .child(self.notes_navigation_rail_contents(as_drawer, cx))
    }

    fn notes_navigation_rail_contents(&self, as_drawer: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let all_notes = self.notes.notes();
        let total_count = all_notes.len();
        let global_count = all_notes.iter().filter(|n| n.scope().is_global()).count();
        let dangling_count = all_notes
            .iter()
            .filter(|n| self.note_is_dangling(n))
            .count();
        let filter = &self.notes_panel.scope_filter;

        let mut primary = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .child(
                components::sidebar_item(
                    Icon::Layers,
                    strings.nav_all_notes,
                    Some(total_count),
                    *filter == NotesFilter::All,
                    metrics,
                )
                .id("notes.filter.all")
                .map(|item| self.panel_stop(item))
                .debug_selector(|| "notes.filter.all".to_owned())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if as_drawer {
                        this.notes_panel.nav_rail_open = false;
                    }
                    this.notes_set_filter(NotesFilter::All, cx);
                })),
            )
            .child(
                components::sidebar_item(
                    Icon::Globe,
                    strings.nav_global_notes,
                    Some(global_count),
                    *filter == NotesFilter::Global,
                    metrics,
                )
                .id("notes.filter.global")
                .map(|item| self.panel_stop(item))
                .debug_selector(|| "notes.filter.global".to_owned())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if as_drawer {
                        this.notes_panel.nav_rail_open = false;
                    }
                    this.notes_set_filter(NotesFilter::Global, cx);
                })),
            );
        if dangling_count > 0 || *filter == NotesFilter::Dangling {
            let active = *filter == NotesFilter::Dangling;
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
            primary = primary.child(
                div()
                    .id("notes.filter.dangling")
                    .map(|item| self.panel_stop(item))
                    .debug_selector(|| "notes.filter.dangling".to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .h(metrics.control_height())
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .cursor_pointer()
                    .text_size(metrics.label_size())
                    .map(|row| {
                        if active {
                            row.bg(theme::swatch(palette::ACCENT_TINT))
                                .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                                .font_weight(metrics.medium_weight())
                        } else {
                            row.text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .hover(move |s| s.bg(hover_fill).text_color(hover_ink))
                        }
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if as_drawer {
                            this.notes_panel.nav_rail_open = false;
                        }
                        this.notes_set_filter(NotesFilter::Dangling, cx);
                    }))
                    .child(
                        icons::icon(
                            Icon::AlertTriangle,
                            metrics.icon_size(),
                            if active {
                                theme::swatch(palette::ACCENT)
                            } else {
                                theme::swatch(palette::WARNING)
                            },
                        )
                        .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(strings.scope_dangling),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(if active {
                                palette::ACCENT_ON_TINT
                            } else if dangling_count > 0 {
                                palette::WARNING
                            } else {
                                palette::TEXT_MUTED
                            }))
                            .child(SharedString::from(dangling_count.to_string())),
                    ),
            );
        }

        // Hosts with bound notes (and active host filter if any).
        let mut host_counts: HashMap<HostId, usize> = HashMap::new();
        for note in all_notes {
            if let Some(hid) = note.scope().host_id()
                && self.book.connection(hid).is_some()
            {
                *host_counts.entry(hid).or_insert(0) += 1;
            }
        }
        if let NotesFilter::Host(hid) = filter
            && self.book.connection(*hid).is_some()
        {
            host_counts.entry(*hid).or_insert(0);
        }
        let mut noted_hosts: Vec<(HostId, String, usize)> = host_counts
            .into_iter()
            .filter_map(|(hid, count)| {
                self.book
                    .connection(hid)
                    .map(|rec| (hid, rec.name().to_owned(), count))
            })
            .collect();
        noted_hosts.sort_by(|a, b| cmp_str_lowercase(&a.1, &b.1));

        // Groups with bound notes (plus active group filter if any); 0-count empty host
        // groups are suppressed by default so the rail stays clean (R5).
        let mut group_counts: HashMap<GroupPath, usize> = HashMap::new();
        for note in all_notes {
            if let Some(path) = note.scope().group_path()
                && !self.note_is_dangling(note)
            {
                *group_counts.entry(path.clone()).or_insert(0) += 1;
            }
        }
        let visible_groups = visible_nav_groups(self.all_group_paths(), &group_counts, filter);

        let tags_with_counts = self.all_note_tags_with_counts();
        let has_secondary =
            !noted_hosts.is_empty() || !visible_groups.is_empty() || !tags_with_counts.is_empty();

        let mut rail = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .child(primary);

        if has_secondary {
            rail = rail.child(
                div()
                    .flex_none()
                    .w_full()
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER)),
            );
        }

        // Expandable Hosts section
        if !noted_hosts.is_empty() {
            let expanded = self.notes_panel.nav_hosts_expanded;
            let mut section = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .child(
                    div()
                        .id("notes.nav.hosts.toggle")
                        .map(|item| self.panel_stop(item))
                        .debug_selector(|| "notes.nav.hosts.toggle".to_owned())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .cursor_pointer()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.notes_panel.nav_hosts_expanded =
                                !this.notes_panel.nav_hosts_expanded;
                            cx.notify();
                        }))
                        .child(icons::icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
                        .child(strings.nav_hosts),
                );
            if expanded {
                for (idx, (hid, name, count)) in noted_hosts.into_iter().enumerate() {
                    let active = *filter == NotesFilter::Host(hid);
                    section = section.child(
                        components::sidebar_item(Icon::Server, name, Some(count), active, metrics)
                            .id(("notes.nav.host", idx))
                            .map(|item| self.panel_stop(item))
                            .debug_selector(move || format!("notes.nav.host.{idx}"))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                if as_drawer {
                                    this.notes_panel.nav_rail_open = false;
                                }
                                this.notes_set_filter(NotesFilter::Host(hid), cx);
                            })),
                    );
                }
            }
            rail = rail.child(section);
        }

        // Expandable Groups section (only groups with notes or the active group filter).
        if !visible_groups.is_empty() {
            let expanded = self.notes_panel.nav_groups_expanded;
            let mut section = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .child(
                    div()
                        .id("notes.nav.groups.toggle")
                        .map(|item| self.panel_stop(item))
                        .debug_selector(|| "notes.nav.groups.toggle".to_owned())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .cursor_pointer()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.notes_panel.nav_groups_expanded =
                                !this.notes_panel.nav_groups_expanded;
                            cx.notify();
                        }))
                        .child(icons::icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
                        .child(strings.nav_groups),
                );
            if expanded {
                for (idx, (path, count)) in visible_groups.into_iter().enumerate() {
                    let active = *filter == NotesFilter::Group(path.clone());
                    let label = path.to_canonical();
                    section = section.child(
                        components::sidebar_item(Icon::Folder, label, Some(count), active, metrics)
                            .id(("notes.nav.group", idx))
                            .map(|item| self.panel_stop(item))
                            .debug_selector(move || format!("notes.nav.group.{idx}"))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                if as_drawer {
                                    this.notes_panel.nav_rail_open = false;
                                }
                                this.notes_set_filter(NotesFilter::Group(path.clone()), cx);
                            })),
                    );
                }
            }
            rail = rail.child(section);
        }

        // Multi-select Tags section with counts
        if !tags_with_counts.is_empty() {
            let any_tags = self.notes_panel.has_any_tag_filter();
            let mut tags_wrap = div()
                .flex()
                .flex_wrap()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::HAIRLINE))
                .gap(metrics.scale(spacing::HALF))
                .debug_selector(|| "notes.nav.tags".to_owned());
            for (idx, (tag, count)) in tags_with_counts.into_iter().enumerate() {
                let active = self.notes_panel.has_tag_filter(&tag);
                let tag_clone = tag.clone();
                tags_wrap = tags_wrap.child(
                    components::tag(format!("#{tag} ({count})"), metrics)
                        .id(("notes.nav.tag", idx))
                        .map(|item| self.panel_stop(item))
                        .debug_selector(move || format!("notes.nav.tag.{idx}"))
                        .cursor_pointer()
                        .tooltip(components::tooltip(strings.nav_tags_multi_hint))
                        .when(active, |pill| {
                            pill.bg(theme::swatch(palette::ACCENT_TINT))
                                .border_color(theme::swatch(palette::ACCENT))
                                .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                        })
                        .hover(|s| s.border_color(theme::swatch(palette::ACCENT)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.notes_panel.toggle_tag_filter(tag_clone.clone());
                            this.ensure_selected_note();
                            cx.notify();
                        })),
                );
            }
            rail = rail.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(strings.nav_tags),
                            )
                            .when(any_tags, |hdr| {
                                hdr.child(
                                    components::compact_button(
                                        strings.filter_clear,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .id("notes.nav.tags.clear")
                                    .map(|item| self.panel_stop(item))
                                    .debug_selector(|| "notes.nav.tags.clear".to_owned())
                                    .on_click(cx.listener(
                                        |this, _event, _window, cx| {
                                            this.notes_panel.clear_tag_filters();
                                            this.ensure_selected_note();
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    )
                    .child(tags_wrap),
            );
        }

        rail
    }

    /// Middle searchable list pane of the full-screen Notes workspace (R5).
    fn notes_workspace_list_pane(
        &self,
        visible: &[&Note],
        filter_button: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics.scale(NOTES_LIST_WIDTH))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(theme::swatch(palette::BORDER))
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "notes.workspace.list_pane".to_owned())
            .child(self.notes_workspace_list_toolbar(visible, filter_button, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .min_w_0()
                    .child(self.notes_list(visible, NotesFit::Columns, cx)),
            )
    }

    /// Compact list section used on narrow full-screen viewports (< 680px).
    fn notes_workspace_list_pane_narrow(
        &self,
        visible: &[&Note],
        show_dock: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .w_full()
                    .min_w_0()
                    .child(
                        self.notes_workspace_list_toolbar(visible, true, cx)
                            .flex_1(),
                    )
                    .when(show_dock, |row| {
                        row.child(self.notes_fullscreen_dock_button(cx))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .child(self.notes_list(visible, NotesFit::Stacked, cx)),
            )
    }

    /// The list's one row: the search, the filter button where the rail is not beside the
    /// list, New note, and the rest - the order, bulk actions, templates - in one menu.
    /// Under it, a way to clear the conditions while there are any, and the bulk strip in
    /// multi-select mode (R5, R7).
    fn notes_workspace_list_toolbar(
        &self,
        visible: &[&Note],
        filter_button: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let can_write = self.notes.can_write();

        let visible_ids: Vec<NoteId> = visible.iter().map(|n| n.id()).collect();
        let has_visible = !visible_ids.is_empty();
        let bulk_items = vec![
            PickerItem::new("notes.bulk.import", strings.bulk_import)
                .icon(Icon::Import)
                .enabled(can_write),
            PickerItem::new("notes.bulk.export_visible", strings.bulk_export_visible)
                .icon(Icon::Download)
                .enabled(has_visible),
            PickerItem::new(
                "notes.bulk.toggle_select",
                if self.notes_panel.bulk_select_mode {
                    strings.bulk_select_done
                } else {
                    strings.bulk_select
                },
            )
            .icon(Icon::Check)
            .enabled(has_visible),
            PickerItem::new("notes.bulk.templates", strings.template_manage).icon(Icon::File),
            PickerItem::new("notes.sort.updated", strings.sort_updated)
                .group(strings.sort_hint)
                .chosen(self.notes_panel.sort == NotesSort::Updated),
            PickerItem::new("notes.sort.title", strings.sort_title)
                .group(strings.sort_hint)
                .chosen(self.notes_panel.sort == NotesSort::Title),
        ];
        let bulk_count = bulk_items.len();

        let mut toolbar_row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.workspace.list_toolbar".to_owned());
        if let Some(search) = self.notes_panel.search.as_ref() {
            toolbar_row = toolbar_row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "notes.search".to_owned())
                    .child(search.clone()),
            );
        }
        toolbar_row = toolbar_row
            .when(filter_button, |row| {
                row.child(self.notes_fullscreen_nav_toggle_button(cx))
            })
            .child(self.notes_new_button(Variant::Primary, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .child(
                        self.panel_menu_stop(
                            components::icon_only_button(Icon::More, metrics).id("notes.bulk.menu"),
                            move |this, window, cx| {
                                this.toggle_picker(
                                    PickerKind::NotesBulkActions,
                                    bulk_count,
                                    window,
                                    cx,
                                );
                            },
                            cx,
                        )
                        .debug_selector(|| "notes.bulk.menu".to_owned())
                        .tooltip(components::tooltip(strings.more_actions)),
                    )
                    .children(self.picker_popover(
                        PickerKind::NotesBulkActions,
                        bulk_items,
                        move |this, index, _window, cx| match index {
                            0 => this.import_note_markdown(cx),
                            1 => this.bulk_export_notes_markdown(visible_ids.clone(), cx),
                            2 => {
                                this.notes_panel.bulk_select_mode =
                                    !this.notes_panel.bulk_select_mode;
                                if !this.notes_panel.bulk_select_mode {
                                    this.notes_panel.bulk_selected.clear();
                                }
                                cx.notify();
                            }
                            3 => this.open_note_template_manager(None, false, cx),
                            4 => this.set_notes_sort(NotesSort::Updated, cx),
                            5 => this.set_notes_sort(NotesSort::Title, cx),
                            _ => {}
                        },
                        cx,
                    )),
            );

        let mut col = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(toolbar_row);

        if self.notes_narrowed() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .w_full()
                    .min_w_0()
                    .child(
                        self.panel_stop(
                            components::compact_button(
                                strings.filter_clear_all,
                                Variant::Ghost,
                                metrics,
                            )
                            .id("notes.filter.clear_all"),
                        )
                        .debug_selector(|| "notes.filter.clear_all".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.notes_clear_filters(cx);
                            },
                        )),
                    ),
            );
        }

        if self.notes_panel.bulk_select_mode {
            let selected_ids: Vec<NoteId> = self
                .notes_panel
                .bulk_selected
                .iter()
                .copied()
                .filter(|id| self.notes.get(*id).is_some())
                .collect();
            let sel_count = selected_ids.len();
            let export_label = copy::fill(
                strings.bulk_export_selected,
                &[("count", &sel_count.to_string())],
            );
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::MEDIUM))
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .debug_selector(|| "notes.bulk.bar".to_owned())
                    .child(
                        components::compact_button_with_state(
                            export_label,
                            Variant::Primary,
                            if sel_count > 0 {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id("notes.bulk.export_selected")
                        .debug_selector(|| "notes.bulk.export_selected".to_owned())
                        .when(sel_count > 0, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.bulk_export_notes_markdown(selected_ids.clone(), cx);
                            }))
                        }),
                    )
                    .child(
                        components::compact_button(
                            strings.bulk_select_done,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("notes.bulk.done")
                        .debug_selector(|| "notes.bulk.done".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.notes_panel.bulk_select_mode = false;
                                this.notes_panel.bulk_selected.clear();
                                cx.notify();
                            },
                        )),
                    ),
            );
        }

        col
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
            .track_focus(self.destination_focus(Destination::Notes))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.panel_tab_key(Destination::Notes, event, window, cx);
            }))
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
                    // The same even inset as the AI and Monitor panel bodies (R5).
                    .p(metrics.scale(spacing::SNUG))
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
            root = root.child(self.notes_read_error_callout(problem, cx));
        }

        // Write error banner if the most recent save failed.
        if let Some(problem) = self.notes.write_problem() {
            root = root.children(self.notes_write_error_callout(problem));
        }

        // If editor is open, draw editor view.
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            let split_available = !in_side_panel && editor_split_available;
            return root.child(self.notes_editor_view(
                editor,
                editor_height,
                split_available,
                NotesEditorSurface::default(),
                cx,
            ));
        }

        // Up and Down walk the list whether the search or the list has the keyboard;
        // Enter opens the selected note in the side panel, and Cmd/Ctrl+F focuses search or find.
        if let Some(focus) = self.notes_panel.focus.as_ref() {
            root = root.track_focus(focus).on_key_down(cx.listener(
                move |this, event: &KeyDownEvent, window, cx| {
                    this.notes_list_key(event, in_side_panel, window, cx);
                },
            ));
        }

        let visible = self.filtered_notes();

        // The side panel is one column: Focus Reading mode OR an open note has the panel
        // to itself, with the way back to the list (or Exit focus reading) at its top (R5).
        if in_side_panel {
            let side_note = if self.notes_panel.focus_reading {
                self.notes_panel
                    .side_detail
                    .and_then(|id| self.notes.get(id))
                    .or_else(|| self.active_note_in(&visible))
            } else {
                self.notes_panel
                    .side_detail
                    .and_then(|id| self.notes.get(id))
            };
            if let Some(note) = side_note {
                return root.child(self.note_detail_view(note, NotesFit::SidePanel, cx));
            }
        }

        // Toolbar: search, the side panel's filter button, New note.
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
        if in_side_panel {
            toolbar = toolbar
                .child(self.notes_filter_button(
                    "notes.side.filter",
                    self.notes_filters_open,
                    |this| this.notes_filters_open = !this.notes_filters_open,
                    cx,
                ))
                .child(self.notes_new_button(new_button_variant, cx));
        } else {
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
                .when(self.notes.can_write(), |btn| {
                    btn.on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_start_new(cx);
                    }))
                }),
            );
        }
        root = root.child(toolbar);
        if !in_side_panel {
            root = root.child(self.notes_filter_bar(cx));
        } else if self.notes_filters_open {
            root = root.child(self.notes_side_filter_bar(cx));
        } else if self.notes_filtered() {
            root = root.child(self.notes_side_filter_summary(cx));
        }

        if visible.is_empty() {
            return root.child(self.notes_empty_state(false, cx));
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
        self.notes_panel.on_note_switched();
        self.notes_panel.list_focus_pending = true;
        cx.notify();
    }

    /// Leaves the side panel's note page for the list, keeping the note selected.
    fn notes_close_side_detail(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.side_detail = None;
        self.notes_panel.focus_reading = false;
        self.notes_panel.pending_delete = None;
        self.notes_panel.pending_mismatch_run = None;
        self.notes_panel.find_open = false;
        self.notes_panel.list_focus_pending = true;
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
        if self.notes_ask_before(LeaveEditor::NewNote, cx) {
            return;
        }
        let scope = self.default_scope_for_active_session();
        self.start_note_editor(None, scope, "", "", "", cx);
    }

    /// Starts a new note pre-populated from a built-in or custom template (R5).
    fn notes_start_new_from_template(
        &mut self,
        title_template: &str,
        tags: &[String],
        body_template: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.notes.can_write() {
            return;
        }
        if self.notes_ask_before(LeaveEditor::NewNote, cx) {
            return;
        }
        let scope = self.default_scope_for_active_session();
        let tags_str = format_tags_input(tags);
        self.start_note_editor_with_options(
            None,
            scope,
            title_template.trim(),
            &tags_str,
            body_template,
            false,
            false,
            cx,
        );
    }

    /// Up and Down move the selection through the visible notes; Enter opens the
    /// selected note in the side panel; Cmd/Ctrl+F opens in-note find while reading a note
    /// or focuses the library search box in the list.
    pub(super) fn notes_list_key(
        &mut self,
        event: &KeyDownEvent,
        in_side_panel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "f" && modifiers.number_of_modifiers() == 1 && modifiers.secondary() {
            let search_focused = self
                .notes_panel
                .search
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle().is_focused(window));
            let in_reader_surface = (in_side_panel
                && (self.notes_panel.side_detail.is_some() || self.notes_panel.focus_reading))
                || (!in_side_panel
                    && !search_focused
                    && self.notes_panel.selected.is_some()
                    && (self.notes_panel.find_open
                        || self.workspace.destination() == Destination::Notes));
            if in_reader_surface {
                self.notes_open_find(cx);
                cx.stop_propagation();
            } else if let Some(search) = self.notes_panel.search.as_ref() {
                window.focus(search.read(cx).focus_handle());
                cx.stop_propagation();
            }
            return;
        }
        if modifiers.number_of_modifiers() != 0 {
            return;
        }
        if key == "enter" && in_side_panel {
            // On a button beside the search Enter presses the button.
            let on_list = [
                self.notes_panel.focus.clone(),
                self.notes_panel
                    .search
                    .as_ref()
                    .map(|search| search.read(cx).focus_handle().clone()),
            ]
            .into_iter()
            .flatten()
            .any(|focus| focus.is_focused(window));
            if !on_list {
                return;
            }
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
        self.notes_panel.on_note_switched();
        self.notes_panel.list_scroll.scroll_to_item(next);
        cx.stop_propagation();
        cx.notify();
    }

    /// Clears the search, the tags and the scope, so every note is listed again.
    fn notes_clear_filters(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.scope_filter = NotesFilter::All;
        self.notes_panel.clear_tag_filters();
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

    /// Clears the tags and goes back to the scope the surface opens with. The search
    /// stays: it has a way to clear it of its own.
    fn notes_reset_filter(&mut self, cx: &mut Context<Self>) {
        self.notes_panel.clear_tag_filters();
        self.notes_set_filter(self.notes_base_scope(), cx);
    }

    /// The New note button beside a search.
    fn notes_new_button(&self, variant: Variant, cx: &mut Context<Self>) -> Stateful<Div> {
        let can_write = self.notes.can_write();
        let state = if can_write {
            ControlState::Resting
        } else {
            ControlState::Disabled
        };
        let button = components::variant_icon_button(Icon::Plus, variant, state, self.metrics())
            .id("notes.new")
            .debug_selector(|| "notes.new".to_owned())
            .tooltip(components::tooltip(
                copy::notes_for(self.workspace.locale()).new_note,
            ));
        if !can_write {
            return button;
        }
        self.panel_stop(button)
            .on_click(cx.listener(|this, _event, _window, cx| this.notes_start_new(cx)))
    }

    /// The side panel head's Import button: beside the filters it was out of sight until
    /// they were opened, though it filters nothing (R7).
    pub(super) fn notes_import_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let can_write = self.notes.can_write();
        let state = if can_write {
            ControlState::Resting
        } else {
            ControlState::Disabled
        };
        let button = components::icon_only_button_with_state(Icon::Import, state, self.metrics())
            .flex_none()
            .id("notes.import")
            .debug_selector(|| "notes.import".to_owned())
            .tooltip(components::tooltip(
                copy::notes_for(self.workspace.locale()).import_markdown,
            ));
        if !can_write {
            return button;
        }
        self.panel_stop(button)
            .on_click(cx.listener(|this, _event, _window, cx| this.import_note_markdown(cx)))
    }

    /// What the side panel's filters narrow the list to, in their own words.
    fn notes_filter_words(&self) -> Vec<String> {
        let strings = copy::notes_for(self.workspace.locale());
        let mut words = Vec::new();
        match &self.notes_panel.scope_filter {
            NotesFilter::Host(host_id) => words.push(self.book.connection(*host_id).map_or_else(
                || strings.dangling_host.to_owned(),
                |record| format!("{}: {}", strings.scope_host, record.name()),
            )),
            NotesFilter::Group(path) => words.push(path.to_canonical()),
            NotesFilter::Dangling => words.push(strings.scope_dangling.to_owned()),
            NotesFilter::All | NotesFilter::Session | NotesFilter::Global => {}
        }
        for tag in self.notes_panel.active_tag_filters() {
            words.push(format!("#{tag}"));
        }
        words
    }

    /// While the side panel's filters are put away and one of them narrows the list: what
    /// it is, and the way to clear it.
    fn notes_side_filter_summary(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let mut words = self.notes_filter_words();
        if self.notes_panel.scope_filter == NotesFilter::Global {
            words.insert(0, strings.scope_global.to_owned());
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.side.filter_summary".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(words.join(" · "))),
            )
            .child(self.notes_clear_filter_button(
                "notes.side.filter_clear",
                |this, cx| this.notes_reset_filter(cx),
                cx,
            ))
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
        self.panel_stop(components::segment(label, selected, self.metrics()).id(selector))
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
        self.panel_stop(
            components::icon_only_button(Icon::Close, metrics)
                .flex_none()
                .size(metrics.compact_control_height())
                .id(selector),
        )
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

    /// The side panel's filters, shown by the button beside the search, on one row (ADR-3)
    /// that goes on in a second only where what the drop-down chose would be cut (R7): the
    /// scope segments, one drop-down of the groups and tags (and the unlinked notes when
    /// there are any) with the way to clear what it chose, and the sort order as an
    /// icon at the end.
    fn notes_side_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let filter = self.notes_panel.scope_filter.clone();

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
        noted_hosts.sort_by(|a, b| cmp_str_lowercase(&a.1, &b.1));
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
            let chosen = self.notes_panel.has_tag_filter(&tag);
            items.push(
                PickerItem::new(format!("notes.tag.{index}"), format!("#{tag}"))
                    .group(strings.filter_tag)
                    .chosen(chosen),
            );
            picks.push(SideFilterPick::Tag(tag));
        }

        // What the drop-down narrows to now.
        let chosen = self.notes_filter_words();
        let narrowed = !chosen.is_empty();

        let mut bar = div()
            .flex()
            .flex_none()
            .when(narrowed, |bar| bar.flex_wrap())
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
            let control = self.panel_select(
                PickerKind::NotesGroupFilter,
                "notes.filter.combined.trigger",
                label,
                None,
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
                            this.notes_panel.set_single_tag_filter(Some(tag));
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
                    .debug_selector(|| "notes.filter.combined".to_owned())
                    .flex()
                    .flex_1()
                    .items_center()
                    .min_w(if narrowed {
                        metrics.scale(SIDE_FILTER_CHOICE_MIN_WIDTH)
                    } else {
                        px(0.0)
                    })
                    .gap(metrics.scale(spacing::HALF))
                    .tooltip(components::tooltip(strings.filter_menu_hint))
                    .child(control)
                    .when(narrowed, |slot| {
                        slot.child(self.notes_clear_filter_button(
                            "notes.filter.combined.clear",
                            |this, _cx| {
                                this.notes_panel.clear_tag_filters();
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
            div()
                .relative()
                .flex()
                .flex_none()
                .child(
                    self.panel_menu_stop(
                        components::icon_only_button(Icon::Rows, metrics)
                            .id("notes.filter.sort.trigger"),
                        move |this, window, cx| {
                            this.toggle_picker(PickerKind::NotesSort, sort_count, window, cx);
                        },
                        cx,
                    )
                    .debug_selector(|| "notes.filter.sort.trigger".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{}: {sort_label}",
                        strings.sort_hint
                    ))),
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
                        this.notes_panel.toggle_tag_filter(tag);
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
                            |this, _cx| this.notes_panel.clear_tag_filters(),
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

    /// Why the notes could not be read, and the way on: the file is left alone, and is
    /// read again once it is repaired (R4, R7).
    fn notes_read_error_callout(&self, problem: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        components::callout(
            Tone::Danger,
            "notes.read_error",
            strings.read_error_title,
            Some(format!("{problem}\n{}", strings.read_error_hint).into()),
            metrics,
        )
        .flex_wrap()
        .child(
            self.panel_stop(
                components::compact_button(strings.read_retry, Variant::Secondary, metrics)
                    .flex_none()
                    .id("notes.read_error.retry"),
            )
            .debug_selector(|| "notes.read_error.retry".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes.reload_after_read_problem();
                this.ensure_selected_note();
                cx.notify();
            })),
        )
    }

    /// Why the last change was not saved, and what to do about it. An editor whose save
    /// failed says so beside its Save button instead.
    fn notes_write_error_callout(&self, problem: &str) -> Option<Div> {
        let editor_says_so = self
            .notes_panel
            .editor
            .as_ref()
            .is_some_and(|editor| editor.problem.is_some());
        let strings = copy::notes_for(self.workspace.locale());
        (!editor_says_so).then(|| {
            components::callout(
                Tone::Danger,
                "notes.write_error",
                strings.write_error_title,
                Some(format!("{problem}\n{}", strings.write_error_hint).into()),
                self.metrics(),
            )
        })
    }

    /// What an empty list says: how to start when there are no notes (with guided template
    /// and Markdown import actions in the full-screen canvas), or how to get the notes back
    /// when search or filters hide them all (R5, R6).
    fn notes_empty_state(&self, guided_actions: bool, cx: &mut Context<Self>) -> Div {
        #[derive(Clone)]
        enum EmptyTemplateAction {
            Apply {
                title: String,
                tags: Vec<String>,
                body: String,
            },
            Manage,
        }

        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let can_write = self.notes.can_write();

        let (kind, icon, title, subtitle, actions) = if self.notes.notes().is_empty() {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(metrics.scale(spacing::TIGHT))
                .pt(metrics.scale(spacing::HAIRLINE));
            if can_write {
                row = row.child(
                    components::button("", Variant::Primary, metrics)
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .id("notes.empty.new")
                        .debug_selector(|| "notes.empty.new".to_owned())
                        .child(icons::icon(
                            Icon::Plus,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ON_ACCENT),
                        ))
                        .child(strings.new_note)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.notes_start_new(cx);
                        })),
                );
                if guided_actions {
                    let mut tpl_items = Vec::new();
                    let mut tpl_actions = Vec::new();
                    for (idx, builtin) in BUILTIN_NOTE_TEMPLATES.iter().enumerate() {
                        let label = builtin_template_label(builtin.id, strings);
                        tpl_items.push(
                            PickerItem::new(format!("notes.empty.tpl.builtin.{idx}"), label)
                                .group(strings.templates_builtin_group)
                                .icon(Icon::File),
                        );
                        tpl_actions.push(EmptyTemplateAction::Apply {
                            title: label.to_owned(),
                            tags: vec![builtin.tag.to_owned()],
                            body: builtin.body.to_owned(),
                        });
                    }
                    for (idx, custom) in self.notes.templates().iter().enumerate() {
                        tpl_items.push(
                            PickerItem::new(
                                format!("notes.empty.tpl.custom.{idx}"),
                                custom.name.clone(),
                            )
                            .group(strings.templates_custom_group)
                            .icon(Icon::Star),
                        );
                        tpl_actions.push(EmptyTemplateAction::Apply {
                            title: custom.title_template.clone(),
                            tags: custom.tags.clone(),
                            body: custom.body.clone(),
                        });
                    }
                    tpl_items.push(
                        PickerItem::new("notes.empty.tpl.manage", strings.template_manage)
                            .icon(Icon::Settings),
                    );
                    tpl_actions.push(EmptyTemplateAction::Manage);
                    let tpl_count = tpl_items.len();

                    let template_btn = div()
                        .relative()
                        .flex()
                        .flex_none()
                        .child(
                            components::button(strings.from_template, Variant::Secondary, metrics)
                                .id("notes.empty.from_template")
                                .debug_selector(|| "notes.empty.from_template".to_owned())
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_picker(
                                        PickerKind::NotesTemplates,
                                        tpl_count,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .children(self.picker_popover(
                            PickerKind::NotesTemplates,
                            tpl_items,
                            move |this, index, _window, cx| match tpl_actions.get(index) {
                                Some(EmptyTemplateAction::Apply { title, tags, body }) => {
                                    this.notes_start_new_from_template(title, tags, body, cx);
                                }
                                Some(EmptyTemplateAction::Manage) => {
                                    this.open_note_template_manager(None, false, cx);
                                }
                                None => {}
                            },
                            cx,
                        ));

                    let import_btn = components::button(
                        strings.import_markdown_action,
                        Variant::Secondary,
                        metrics,
                    )
                    .id("notes.empty.import")
                    .debug_selector(|| "notes.empty.import".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.import_note_markdown(cx);
                    }));

                    row = row.child(template_btn).child(import_btn);
                }
            }
            (
                "library",
                Icon::File,
                SharedString::from(strings.empty),
                SharedString::from(strings.empty_body),
                can_write.then_some(row),
            )
        } else if self.notes_only_searching() {
            // Only the search hides them: the words are said back, and the search is
            // what is cleared.
            let query = self.notes_panel.query.trim();
            let mut echo: String = query.chars().take(QUERY_ECHO_CHARS).collect();
            if query.chars().count() > QUERY_ECHO_CHARS {
                echo.push('…');
            }
            let row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(metrics.scale(spacing::TIGHT))
                .pt(metrics.scale(spacing::HAIRLINE))
                .child(
                    self.panel_stop(
                        components::button(strings.clear_search, Variant::Secondary, metrics)
                            .id("notes.empty.clear_search"),
                    )
                    .debug_selector(|| "notes.empty.clear_search".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_clear_search(cx);
                    })),
                );
            (
                "search",
                Icon::Search,
                SharedString::from(copy::fill(strings.empty_query, &[("query", echo.as_str())])),
                SharedString::from(strings.empty_query_body),
                Some(row),
            )
        } else {
            let row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(metrics.scale(spacing::TIGHT))
                .pt(metrics.scale(spacing::HAIRLINE))
                .child(
                    self.panel_stop(
                        components::button(strings.filter_clear_all, Variant::Secondary, metrics)
                            .id("notes.empty.clear"),
                    )
                    .debug_selector(|| "notes.empty.clear".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_clear_filters(cx);
                    })),
                );
            (
                "filter",
                Icon::Filter,
                SharedString::from(strings.empty_search),
                SharedString::from(strings.empty_search_body),
                Some(row),
            )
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
                components::empty_state(icon, title, Some(subtitle), None, metrics)
                    .px(metrics.scale(spacing::SNUG))
                    .debug_selector(move || format!("notes.empty.{kind}"))
                    .children(actions.map(|row| row.w_full())),
            )
    }

    /// Whether a search is all that narrows the list: no tag, and the scope the
    /// surface opens with (every note in the dialog, the session in the side panel)
    /// or every note.
    fn notes_only_searching(&self) -> bool {
        !self.notes_panel.query.trim().is_empty()
            && !self.notes_panel.has_any_tag_filter()
            && (self.notes_panel.scope_filter == NotesFilter::All
                || self.notes_panel.scope_filter == self.notes_base_scope())
    }

    /// The scope the surface showing the list opens with: the session in the
    /// session's side panel, every note in the full-screen workspace or dialog.
    fn notes_base_scope(&self) -> NotesFilter {
        if self.workspace.destination() != Destination::Notes
            && self.tool != Some(Tool::Notes)
            && self
                .right_dock
                .contains(crate::app::workbench::DockTool::Notes)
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
        !self.notes_panel.query.trim().is_empty() || self.notes_filtered()
    }

    /// Whether a tag or a scope other than the surface's own narrows the list, whatever
    /// the search says.
    fn notes_filtered(&self) -> bool {
        let scope = &self.notes_panel.scope_filter;
        self.notes_panel.has_any_tag_filter()
            || (*scope != NotesFilter::All && *scope != self.notes_base_scope())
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
                NotesFit::Columns | NotesFit::Workspace => list.h_full().min_h_0(),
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
            .child(
                match note.scope() {
                    // A host's or a group's name may be cut; the window's own word is not.
                    NoteScope::Global => components::chip(scope_label, scope_tone, metrics),
                    NoteScope::Host { host_id } if self.book.connection(*host_id).is_none() => {
                        components::chip(scope_label, scope_tone, metrics)
                    }
                    _ => components::chip_within(scope_label, scope_tone, metrics),
                }
                .debug_selector(move || format!("notes.row.{idx}.scope")),
            );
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

        // Refined note row: soft rounded active tint with a subtle left accent marker
        // and clean hover highlight on resting rows (R5, R6).
        let hover = theme::swatch(palette::SURFACE_HOVER);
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
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::LARGE))
            .cursor_pointer()
            .border_1()
            .map(|row| {
                if selected {
                    row.bg(theme::swatch(palette::ACCENT_TINT))
                        .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.28))
                        .child(
                            div()
                                .debug_selector(move || format!("notes.row.{idx}.marker"))
                                .absolute()
                                .left(px(0.0))
                                .top(metrics.scale(spacing::TIGHT))
                                .bottom(metrics.scale(spacing::TIGHT))
                                .w(metrics.scale(ROW_MARKER_WIDTH))
                                .rounded_full()
                                .bg(theme::swatch(palette::ACCENT)),
                        )
                } else {
                    row.border_color(theme::clear())
                        .hover(move |style| style.bg(hover))
                }
            })
            .on_click(cx.listener(move |this, _event, window, cx| {
                if this.notes_panel.bulk_select_mode && !opens_page {
                    if !this.notes_panel.bulk_selected.remove(&id) {
                        this.notes_panel.bulk_selected.insert(id);
                    }
                    cx.notify();
                    return;
                }
                let changed = this.notes_panel.selected != Some(id);
                this.notes_panel.selected = Some(id);
                if changed {
                    this.notes_panel.on_note_switched();
                } else {
                    this.notes_panel.pending_delete = None;
                }
                if opens_page {
                    this.notes_open_side_detail(id, cx);
                }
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
                    .when(self.notes_panel.bulk_select_mode && !opens_page, |row| {
                        let checked = self.notes_panel.bulk_selected.contains(&id);
                        row.child(
                            div()
                                .flex_none()
                                .debug_selector(move || format!("notes.row.{idx}.bulk_check"))
                                .child(icons::icon(
                                    if checked { Icon::Check } else { Icon::Rows },
                                    metrics.small_icon_size(),
                                    theme::swatch(if checked {
                                        palette::ACCENT
                                    } else {
                                        palette::TEXT_MUTED
                                    }),
                                )),
                        )
                    })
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

    fn note_detail_view(&self, note: &Note, fit: NotesFit, cx: &mut Context<Self>) -> Div {
        self.render_note_detail(note, fit, false, cx)
    }

    fn note_workspace_detail_view(
        &self,
        note: &Note,
        show_dock: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_note_detail(note, NotesFit::Workspace, show_dock, cx)
    }

    fn render_note_detail(
        &self,
        note: &Note,
        fit: NotesFit,
        show_dock: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let id = note.id();
        let can_write = self.notes.can_write();
        let focus_reading = fit == NotesFit::SidePanel && self.notes_panel.focus_reading;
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

        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT));
        let mut workspace_bar: Option<Div> = None;

        let title_text = gpui::StyledText::new(SharedString::from(note_title.clone()));
        #[cfg(test)]
        self.notes_panel
            .detail_title_layout
            .replace(Some(title_text.layout().clone()));
        let title = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(if fit == NotesFit::Workspace {
                metrics.title_size()
            } else {
                metrics.emphasis_size()
            })
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .debug_selector(|| "notes.detail.title".to_owned())
            .child(title_text);
        let (tasks_done, tasks_total) = count_markdown_tasks(note.body());
        let blocks_for_detail = note_blocks_for_display(note.title(), note.body());
        let code_blocks = note.code_blocks();
        let mut outline_headings: Vec<(usize, u8, String)> = Vec::new();
        let mut heading_ordinal = 0usize;
        for block in &blocks_for_detail {
            if let MdBlock::Heading { level, inlines } = block {
                let ord = heading_ordinal;
                heading_ordinal += 1;
                let text: String = inlines.iter().map(MdInline::plain_text).collect();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    outline_headings.push((ord, *level, trimmed.to_owned()));
                }
            }
        }
        let has_outline = outline_headings.len() >= 2;
        let scope_mismatch = self.note_scope_mismatch(note);

        // One-click Jump-to-session or Connect-host button when note is bound to a host/group (R6).
        let target_session_action: Option<Stateful<Div>> = if !dangling {
            let note_scope = note.scope().clone();
            let matching_session = self.find_matching_open_session(&note_scope);
            let already_active = matching_session.is_some() && matching_session == self.active;
            if already_active {
                None
            } else if matching_session.is_some() {
                Some(
                    components::compact_button(
                        strings.jump_to_session,
                        Variant::Secondary,
                        metrics,
                    )
                    .flex_none()
                    .id("notes.detail.jump_session")
                    .debug_selector(|| "notes.detail.jump_session".to_owned())
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.notes_jump_or_connect_scope(&note_scope, window, cx);
                    })),
                )
            } else if let NoteScope::Host { host_id } = note.scope()
                && let Some(rec) = self.book.connection(*host_id)
            {
                let label = copy::fill(strings.connect_target_host, &[("name", rec.name())]);
                Some(
                    components::compact_button(label, Variant::Secondary, metrics)
                        .flex_none()
                        .id("notes.detail.connect_host")
                        .debug_selector(|| "notes.detail.connect_host".to_owned())
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.notes_jump_or_connect_scope(&note_scope, window, cx);
                        })),
                )
            } else {
                None
            }
        } else {
            None
        };

        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .flex_1()
            .min_w(metrics.scale(NOTE_HEADING_MIN_WIDTH))
            .gap(metrics.space(spacing::TIGHT))
            .child(components::chip_within(
                scope_label.clone(),
                scope_tone,
                metrics,
            ))
            .children(target_session_action)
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

        if focus_reading {
            // Distraction-free Focus Reading header in the terminal side panel (R5).
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF))
                    .w_full()
                    .min_w_0()
                    .pb(metrics.scale(spacing::HAIRLINE))
                    .border_b_1()
                    .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                    .debug_selector(|| "notes.side.focus_view".to_owned())
                    .child(
                        components::icon_only_button(Icon::FullscreenExit, metrics)
                            .flex_none()
                            .id("notes.side.focus_reading")
                            .debug_selector(|| "notes.side.focus_reading".to_owned())
                            .bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT))
                            .tooltip(components::tooltip(strings.exit_focus_reading))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_panel.focus_reading = false;
                                this.notes_panel.list_focus_pending = true;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().min_w_0().child(title))
                    .child(
                        components::icon_only_button(Icon::Search, metrics)
                            .flex_none()
                            .id("notes.detail.find")
                            .debug_selector(|| "notes.detail.find".to_owned())
                            .when(self.notes_panel.find_open, |btn| {
                                btn.bg(theme::swatch(palette::ACCENT_TINT))
                                    .text_color(theme::swatch(palette::ACCENT))
                            })
                            .tooltip(components::tooltip(strings.find_in_note))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if this.notes_panel.find_open {
                                    this.notes_close_find(cx);
                                } else {
                                    this.notes_open_find(cx);
                                }
                            })),
                    )
                    .when(has_outline, |bar| {
                        let open = self.notes_panel.outline_open;
                        bar.child(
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
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.notes_panel.outline_open = !this.notes_panel.outline_open;
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        components::icon_only_button_with_state(
                            Icon::Pencil,
                            if can_write {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .flex_none()
                        .id("notes.detail.edit")
                        .debug_selector(|| "notes.detail.edit".to_owned())
                        .tooltip(components::tooltip(strings.edit))
                        .when(can_write, |btn| {
                            btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.open_edit_note(id, cx);
                            }))
                        }),
                    ),
            );
        } else if fit == NotesFit::SidePanel {
            content = content.child(self.note_side_detail_head(note, title, heading, cx));
        } else {
            let mut actions = div()
                .flex()
                .flex_wrap()
                .min_w_0()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));
            let pinned = note.pinned();
            let copy_md_copied = self.is_copied_feedback("notes.detail.copy_md");
            let shared = copy::shared_for(locale);
            actions = actions
                .child(
                    components::icon_only_button(Icon::Search, metrics)
                        .id("notes.detail.find")
                        .debug_selector(|| "notes.detail.find".to_owned())
                        .when(self.notes_panel.find_open, |btn| {
                            btn.bg(theme::swatch(palette::ACCENT_TINT))
                                .text_color(theme::swatch(palette::ACCENT))
                        })
                        .tooltip(components::tooltip(strings.find_in_note))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            if this.notes_panel.find_open {
                                this.notes_close_find(cx);
                            } else {
                                this.notes_open_find(cx);
                            }
                        })),
                )
                .child(
                    components::icon_only_button_with_state(
                        if pinned { Icon::StarFilled } else { Icon::Star },
                        if can_write {
                            ControlState::Resting
                        } else {
                            ControlState::Disabled
                        },
                        metrics,
                    )
                    .id("notes.detail.pin")
                    .debug_selector(|| "notes.detail.pin".to_owned())
                    .when(pinned && can_write, |btn| {
                        btn.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT))
                    })
                    .tooltip(components::tooltip(if pinned {
                        strings.unpin
                    } else {
                        strings.pin
                    }))
                    .when(can_write, |btn| {
                        btn.on_click(cx.listener(move |this, _event, _window, cx| {
                            this.toggle_note_pinned(id, cx);
                        }))
                    }),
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
                    .enabled(can_write),
                PickerItem::new("notes.detail.export", strings.export_markdown)
                    .icon(Icon::Download),
            ];
            let has_reset = tasks_done > 0;
            if has_reset {
                more_items.push(
                    PickerItem::new("notes.detail.reset_tasks", strings.reset_checklist)
                        .icon(Icon::Refresh)
                        .enabled(can_write),
                );
            }
            let more_count = more_items.len();
            actions = actions.child(
                components::compact_button_with_state(
                    strings.edit,
                    Variant::Secondary,
                    if can_write {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .id("notes.detail.edit")
                .debug_selector(|| "notes.detail.edit".to_owned())
                .when(can_write, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_edit_note(id, cx);
                    }))
                }),
            );
            if fit == NotesFit::Workspace && show_dock {
                actions = actions.child(self.notes_fullscreen_dock_button(cx));
            }
            actions = actions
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
                .child(if can_write {
                    components::danger_icon_button(Icon::Trash, metrics)
                        .id("notes.detail.delete")
                        .debug_selector(|| "notes.detail.delete".to_owned())
                        .tooltip(components::tooltip(strings.delete_hint))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.notes_panel.pending_delete = Some(id);
                            cx.notify();
                        }))
                } else {
                    components::icon_only_button_with_state(
                        Icon::Trash,
                        ControlState::Disabled,
                        metrics,
                    )
                    .id("notes.detail.delete")
                    .debug_selector(|| "notes.detail.delete".to_owned())
                    .tooltip(components::tooltip(strings.delete_hint))
                });
            if fit == NotesFit::Workspace {
                let bar = div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::TIGHT))
                    .border_b_1()
                    .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                    .debug_selector(|| "notes.detail.header".to_owned());
                workspace_bar = Some(bar.child(heading).child(actions));
                content = content.child(title);
            } else {
                content = content.child(title).child(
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
        }

        // In-note find bar (when open in reader, R5).
        if self.notes_panel.find_open {
            let total_matches = if self.notes_panel.find_query.is_empty() {
                0
            } else {
                count_markdown_find_matches(&blocks_for_detail, &self.notes_panel.find_query)
            };
            content = content.child(self.notes_find_bar(total_matches, cx));
        }

        // Delete confirmation bar.
        if can_write && self.notes_panel.pending_delete == Some(id) {
            content = content.child(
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

        // Host/group mismatch warning banner with one-click Switch / Connect (R6).
        if let Some((expected, actual)) = scope_mismatch {
            let note_scope = note.scope().clone();
            let matching_session = self.find_matching_open_session(&note_scope);
            let switch_btn = if matching_session.is_some() {
                Some(
                    components::compact_button(strings.jump_to_session, Variant::Primary, metrics)
                        .id("notes.mismatch.jump")
                        .debug_selector(|| "notes.mismatch.jump".to_owned())
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.notes_jump_or_connect_scope(&note_scope, window, cx);
                        })),
                )
            } else if let NoteScope::Host { host_id } = note.scope()
                && let Some(rec) = self.book.connection(*host_id)
            {
                let label = copy::fill(strings.connect_target_host, &[("name", rec.name())]);
                Some(
                    components::compact_button(label, Variant::Primary, metrics)
                        .id("notes.mismatch.connect")
                        .debug_selector(|| "notes.mismatch.connect".to_owned())
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.notes_jump_or_connect_scope(&note_scope, window, cx);
                        })),
                )
            } else {
                None
            };
            let body_msg = copy::fill(
                strings.host_mismatch_body,
                &[("expected", expected.as_str()), ("actual", actual.as_str())],
            );
            content = content.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "notes.detail.host_mismatch".to_owned())
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(strings.host_mismatch_title),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .whitespace_normal()
                                    .child(SharedString::from(body_msg)),
                            ),
                    )
                    .children(switch_btn),
            );
        }

        // Explicit confirmation bar when user attempts to run a command on a mismatched terminal (R6).
        if let Some(pending) = self
            .notes_panel
            .pending_mismatch_run
            .as_ref()
            .filter(|p| p.note_id == id)
            .cloned()
        {
            let msg = copy::fill(
                strings.host_mismatch_body,
                &[
                    ("expected", pending.expected_label.as_str()),
                    ("actual", pending.actual_label.as_str()),
                ],
            );
            content = content.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "notes.detail.mismatch_confirm".to_owned())
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(SharedString::from(msg)),
                    )
                    .child(
                        components::compact_button(
                            strings.host_mismatch_run_anyway,
                            Variant::Danger,
                            metrics,
                        )
                        .id("notes.mismatch.confirm")
                        .debug_selector(|| "notes.mismatch.confirm".to_owned())
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.notes_panel.pending_mismatch_run = None;
                                this.handle_note_code_command_for_note(
                                    Some(pending.note_id),
                                    pending.step_index,
                                    pending.code.clone(),
                                    pending.execute,
                                    pending.always_confirm,
                                    true,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        components::compact_button(strings.cancel, Variant::Ghost, metrics)
                            .id("notes.mismatch.cancel")
                            .debug_selector(|| "notes.mismatch.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_panel.pending_mismatch_run = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        // Dangling scope notice with a searchable rebind drop-down (R2).
        if dangling && !focus_reading {
            content = content.child(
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

        // Compact collapsible summary strip in narrow side-panel mode (R8):
        // collapses tags, outline toggle, and Runbook stepper into one strip above Markdown
        // so prose and executable code blocks appear immediately above the fold, while
        // keeping host-mismatch guardrails unconditionally visible.
        let side_compact = fit == NotesFit::SidePanel && !focus_reading;
        let has_collapsible_meta =
            !note.tags().is_empty() || code_blocks.len() >= 2 || tasks_total > 0 || has_outline;
        if side_compact {
            let wb = copy::workbench_ux::workbench_ux_for(locale);
            let expanded = self.notes_side_header_expanded;
            let mut summary_strip = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::HAIRLINE))
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::HAIRLINE))
                .rounded(metrics.radius_small())
                .border_1()
                .border_color(theme::swatch(palette::BORDER))
                .bg(theme::swatch(palette::SURFACE))
                .debug_selector(|| "notes.side.summary_strip".to_owned());

            let mut left_pills = div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .overflow_hidden()
                .child(components::chip_within(scope_label, scope_tone, metrics));
            if let Some(first_tag) = note.tags().first() {
                let extra = note.tags().len().saturating_sub(1);
                let tag_text = if extra > 0 {
                    format!("#{first_tag} +{extra}")
                } else {
                    format!("#{first_tag}")
                };
                left_pills = left_pills.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(tag_text)),
                );
            }
            if code_blocks.len() >= 2 {
                let step_key = (id, self.active);
                let done_steps = self
                    .notes_panel
                    .runbook_runs
                    .get(&step_key)
                    .map(|run| {
                        run.steps
                            .values()
                            .filter(|r| r.status == RunbookStepStatus::Succeeded)
                            .count()
                    })
                    .unwrap_or(0);
                let steps_label = copy::fill(
                    wb.runbook_steps_summary,
                    &[
                        ("done", &done_steps.to_string()),
                        ("total", &code_blocks.len().to_string()),
                    ],
                );
                left_pills = left_pills.child(
                    components::chip_within(steps_label, Tone::Accent, metrics)
                        .flex_none()
                        .debug_selector(|| "notes.side.summary_strip.steps".to_owned()),
                );
            }

            let mut right_actions = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE));
            if has_outline {
                let outline_open = self.notes_panel.outline_open;
                right_actions = right_actions.child(
                    components::compact_button(
                        strings.outline_button,
                        if outline_open {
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
                );
            }
            if has_collapsible_meta {
                right_actions = right_actions.child(
                    components::compact_button(
                        if expanded {
                            wb.runbook_header_collapse
                        } else {
                            wb.runbook_header_expand
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .flex_none()
                    .id("notes.side.summary_strip.toggle")
                    .debug_selector(|| "notes.side.summary_strip.toggle".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_side_header_expanded = !this.notes_side_header_expanded;
                        cx.notify();
                    })),
                );
            }
            summary_strip = summary_strip.child(left_pills).child(right_actions);
            content = content.child(summary_strip);
        }

        // Clickable #tag pills: shown in full workspace or when narrow summary strip is expanded.
        let show_expanded_meta = !side_compact || self.notes_side_header_expanded;
        if !focus_reading && show_expanded_meta && !note.tags().is_empty() {
            let mut tag_pills = div()
                .flex()
                .flex_wrap()
                .gap(metrics.space(spacing::HAIRLINE));
            for (idx, tag) in note.tags().iter().enumerate() {
                let active = self.notes_panel.has_tag_filter(tag);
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
                        this.notes_panel.toggle_tag_filter(tag_owned.clone());
                        this.ensure_selected_note();
                        cx.notify();
                    }));
                tag_pills = tag_pills.child(pill);
            }
            content = content.child(tag_pills);
        }

        // Multi-step Runbook stepper bar when the note holds >= 2 executable code blocks (R6).
        // In narrow side panel mode, collapsed inside the summary strip by default so Markdown
        // and code blocks appear immediately above the fold (R8).
        if show_expanded_meta && code_blocks.len() >= 2 {
            content = content.child(self.notes_runbook_stepper_card(id, &code_blocks, cx));
        }

        // Collapsible clickable outline card scrolling smoothly to target headings (R5).
        if has_outline && self.notes_panel.outline_open {
            let mut toc = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .p(metrics.scale(spacing::TIGHT))
                .rounded(px(radius::MEDIUM))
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
                .map(|(_, lvl, _)| *lvl)
                .min()
                .unwrap_or(1);
            for (hidx, &(heading_ord, level, ref heading_text)) in
                outline_headings.iter().enumerate()
            {
                let indent = f32::from(level.saturating_sub(min_level)) * OUTLINE_INDENT_STEP;
                toc = toc.child(
                    div()
                        .id(("notes.detail.outline.item", hidx))
                        .debug_selector(move || format!("notes.detail.outline.{hidx}"))
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::HAIRLINE))
                        .pl(metrics.scale(spacing::HAIRLINE + indent))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .cursor_pointer()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .hover(|s| {
                            s.bg(theme::swatch(palette::SURFACE_HOVER))
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.notes_panel
                                .heading_anchors
                                .scroll_to_heading(heading_ord, &this.notes_panel.detail_scroll);
                            cx.notify();
                        }))
                        .child(SharedString::from(heading_text.clone())),
                );
            }
            content = content.child(toc);
        }

        // The body as Markdown: duplicate leading `# H1` suppressed, clickable heading anchors,
        // in-note find highlights, Save-to-Snippet action, interactive task checkboxes (when
        // writable), and `{{var}}` code blocks routed through parameter fill (R3, R5, R6).
        if !note.body().trim().is_empty() {
            let options = self.notes_reader_markdown_options(id, cx);
            content = content.child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "notes.detail.body".to_owned())
                    .child(render_markdown(&blocks_for_detail, &options, metrics)),
            );
        }

        let detail = div()
            .id("notes.detail")
            .debug_selector(|| "notes.detail".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .map(|detail| match fit {
                NotesFit::Workspace => detail
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .px(metrics.scale(spacing::LOOSE))
                    .py(metrics.scale(spacing::LOOSE))
                    .child(content.max_w(metrics.scale(NOTES_DOC_MAX_WIDTH))),
                NotesFit::Columns => detail
                    .h_full()
                    .min_h_0()
                    .p(metrics.scale(spacing::SNUG))
                    .rounded(px(radius::LARGE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::CANVAS))
                    .child(content),
                NotesFit::SidePanel => detail
                    .flex_1()
                    .min_h_0()
                    .p(metrics.scale(spacing::SNUG))
                    .rounded(px(radius::LARGE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::CANVAS))
                    .child(content),
                NotesFit::Stacked => detail
                    .max_h(metrics.scale(NOTE_DETAIL_MAX_HEIGHT))
                    .p(metrics.scale(spacing::SNUG))
                    .rounded(px(radius::LARGE))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::CANVAS))
                    .child(content),
            })
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.detail_scroll);

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .when(fit != NotesFit::Stacked, |wrap| wrap.flex_1().min_h_0())
            .children(workspace_bar)
            .child(detail)
    }

    /// Multi-step Runbook guided execution card tracking step status, exit codes, redacted
    /// output excerpts, Run next, and Reset (R6).
    fn notes_runbook_stepper_card(
        &self,
        note_id: NoteId,
        code_blocks: &[shellune_core::NoteCodeBlock],
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let total = code_blocks.len();
        let key = (note_id, self.active);
        let run = self.notes_panel.runbook_runs.get(&key);
        let done = run.map_or(0, |r| r.succeeded_count(total));
        let has_any_status = run.is_some_and(|r| !r.steps.is_empty());
        let next_step = run.map_or(Some(0), |r| r.next_pending_step(total));
        let live_terminal = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live());

        let progress_text = copy::fill(
            strings.runbook_progress,
            &[("done", &done.to_string()), ("total", &total.to_string())],
        );
        let progress_tone = if done == total {
            Tone::Positive
        } else {
            Tone::Info
        };

        let mut header_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(icons::icon(
                        Icon::Play,
                        metrics.small_icon_size(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.runbook_steps_title),
                    ),
            )
            .child(
                components::chip_within(progress_text, progress_tone, metrics)
                    .flex_none()
                    .debug_selector(|| "notes.runbook.progress".to_owned()),
            )
            .child(div().flex_1());

        if let Some(next_idx) = next_step
            && let Some(next_block) = code_blocks.get(next_idx)
        {
            let next_code = next_block.code.clone();
            let next_block_idx = next_block.index;
            header_row = header_row.child(
                components::compact_button_with_state(
                    strings.runbook_run_next,
                    Variant::Primary,
                    if live_terminal {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .id("notes.runbook.run_next")
                .debug_selector(|| "notes.runbook.run_next".to_owned())
                .when(live_terminal, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_note_code_command_for_note(
                            Some(note_id),
                            Some(next_block_idx),
                            next_code.clone(),
                            true,
                            true,
                            false,
                            cx,
                        );
                    }))
                }),
            );
        }

        if has_any_status {
            header_row = header_row.child(
                components::compact_button(strings.runbook_reset, Variant::Ghost, metrics)
                    .id("notes.runbook.reset")
                    .debug_selector(|| "notes.runbook.reset".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.notes_reset_runbook_run(note_id, cx);
                    })),
            );
        }

        let mut steps_col = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE));

        for (idx, block) in code_blocks.iter().enumerate() {
            let record = run.and_then(|r| r.steps.get(&block.index));
            let status = record.map_or(RunbookStepStatus::Pending, |r| r.status);
            let (status_label, status_tone) = match status {
                RunbookStepStatus::Pending => (strings.runbook_status_pending, Tone::Neutral),
                RunbookStepStatus::Submitted => (strings.runbook_status_submitted, Tone::Info),
                RunbookStepStatus::Succeeded => (strings.runbook_status_succeeded, Tone::Positive),
                RunbookStepStatus::Failed => (strings.runbook_status_failed, Tone::Danger),
            };
            let preview_line = block
                .code
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let step_label = copy::fill(
                strings.runbook_step_label,
                &[("index", &(idx + 1).to_string())],
            );
            let code_owned = block.code.clone();
            let block_idx = block.index;

            let mut step_row = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .bg(theme::swatch(palette::CANVAS))
                .border_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                .debug_selector(move || format!("notes.runbook.step.{idx}"))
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
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(SharedString::from(step_label)),
                        )
                        .child(
                            components::chip_within(status_label, status_tone, metrics).flex_none(),
                        )
                        .when_some(record.and_then(|r| r.exit_code), |row, code| {
                            let exit_text = copy::fill(
                                strings.runbook_exit_code,
                                &[("code", &code.to_string())],
                            );
                            row.child(
                                components::chip_within(
                                    exit_text,
                                    if code == 0 {
                                        Tone::Positive
                                    } else {
                                        Tone::Danger
                                    },
                                    metrics,
                                )
                                .flex_none(),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(preview_line.to_owned())),
                        )
                        .child(
                            components::icon_only_button(Icon::Check, metrics)
                                .flex_none()
                                .id(("notes.runbook.step.done", idx))
                                .debug_selector(move || format!("notes.runbook.step.{idx}.done"))
                                .tooltip(components::tooltip(strings.runbook_mark_done))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.notes_mark_runbook_step(
                                        note_id,
                                        block_idx,
                                        RunbookStepStatus::Succeeded,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            components::icon_only_button(Icon::AlertCircle, metrics)
                                .flex_none()
                                .id(("notes.runbook.step.fail", idx))
                                .debug_selector(move || format!("notes.runbook.step.{idx}.fail"))
                                .tooltip(components::tooltip(strings.runbook_mark_failed))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.notes_mark_runbook_step(
                                        note_id,
                                        block_idx,
                                        RunbookStepStatus::Failed,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            components::compact_button_with_state(
                                strings.runbook_run_step,
                                Variant::Secondary,
                                if live_terminal {
                                    ControlState::Resting
                                } else {
                                    ControlState::Disabled
                                },
                                metrics,
                            )
                            .flex_none()
                            .id(("notes.runbook.step.run", idx))
                            .debug_selector(move || format!("notes.runbook.step.{idx}.run"))
                            .when(live_terminal, |btn| {
                                btn.on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_note_code_command_for_note(
                                        Some(note_id),
                                        Some(block_idx),
                                        code_owned.clone(),
                                        true,
                                        true,
                                        false,
                                        cx,
                                    );
                                }))
                            }),
                        ),
                );
            if let Some(excerpt) = record.and_then(|r| r.output_excerpt.as_ref()) {
                step_row = step_row.child(
                    div()
                        .id(("notes.runbook.step.output", idx))
                        .debug_selector(move || format!("notes.runbook.step.{idx}.output"))
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(RUNBOOK_OUTPUT_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .bg(theme::swatch(palette::SURFACE))
                        .font_family(monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .whitespace_normal()
                        .child(SharedString::from(excerpt.clone())),
                );
            }
            steps_col = steps_col.child(step_row);
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "notes.detail.runbook".to_owned())
            .child(header_row)
            .child(steps_col)
    }

    /// The head of a note on the side panel's own page (ADR-3, R5): Back, the title,
    /// Focus Reading toggle, Find, Edit, Attach to AI and More on one row, and where the
    /// note belongs and when it changed under them.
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
        let can_write = self.notes.can_write();
        let pinned = note.pinned();
        let (tasks_done, _) = count_markdown_tasks(note.body());
        let mut menu = vec![
            (
                PickerItem::new(
                    "notes.detail.pin",
                    if pinned { strings.unpin } else { strings.pin },
                )
                .icon(if pinned { Icon::StarFilled } else { Icon::Star })
                .enabled(can_write),
                SideDetailAction::Pin,
            ),
            (
                PickerItem::new("notes.detail.copy_md", strings.copy_markdown).icon(Icon::Copy),
                SideDetailAction::CopyMarkdown,
            ),
            (
                PickerItem::new("notes.detail.duplicate", strings.duplicate)
                    .icon(Icon::Copy)
                    .enabled(can_write),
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
                    .enabled(can_write),
                SideDetailAction::ResetTasks,
            ));
        }
        menu.push((
            PickerItem::new("notes.detail.delete", strings.delete)
                .icon(Icon::Trash)
                .tooltip(strings.delete_hint)
                .enabled(can_write),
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
                components::icon_only_button(Icon::Zoom, metrics)
                    .id("notes.side.focus_reading")
                    .map(|button| self.panel_stop(button))
                    .debug_selector(|| "notes.side.focus_reading".to_owned())
                    .tooltip(components::tooltip(strings.focus_reading))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.notes_panel.focus_reading = true;
                        this.notes_panel.list_focus_pending = true;
                        cx.notify();
                    })),
            )
            .child(
                components::icon_only_button(Icon::Search, metrics)
                    .id("notes.detail.find")
                    .map(|button| self.panel_stop(button))
                    .debug_selector(|| "notes.detail.find".to_owned())
                    .when(self.notes_panel.find_open, |btn| {
                        btn.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT))
                    })
                    .tooltip(components::tooltip(strings.find_in_note))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if this.notes_panel.find_open {
                            this.notes_close_find(cx);
                        } else {
                            this.notes_open_find(cx);
                        }
                    })),
            )
            .child(
                components::icon_only_button_with_state(
                    Icon::Pencil,
                    if can_write {
                        ControlState::Resting
                    } else {
                        ControlState::Disabled
                    },
                    metrics,
                )
                .id("notes.detail.edit")
                .map(|button| self.panel_stop(button))
                .debug_selector(|| "notes.detail.edit".to_owned())
                .tooltip(components::tooltip(strings.edit))
                .when(can_write, |btn| {
                    btn.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_edit_note(id, cx);
                    }))
                }),
            );
        if self.ai_enabled {
            buttons = buttons.child(
                components::icon_only_button(Icon::Sparkle, metrics)
                    .id("notes.detail.attach_ai")
                    .map(|button| self.panel_stop(button))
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
                    self.panel_menu_stop(
                        components::icon_only_button(Icon::More, metrics).id("notes.detail.more"),
                        move |this, window, cx| {
                            this.toggle_picker(PickerKind::NotesDetailMore(id), count, window, cx);
                        },
                        cx,
                    )
                    .debug_selector(|| "notes.detail.more".to_owned())
                    .tooltip(components::tooltip(strings.more_actions)),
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
                        Some(SideDetailAction::Delete) if this.notes.can_write() => {
                            this.notes_panel.pending_delete = Some(id);
                            cx.notify();
                        }
                        _ => {}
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
                            .map(|button| self.panel_stop(button))
                            .debug_selector(|| "notes.detail.back".to_owned())
                            .tooltip(components::tooltip(strings.back_to_list))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_close_side_detail(cx);
                            })),
                    )
                    .child(div().flex_1().min_w_0().child(title))
                    .child(buttons),
            )
            .when(self.notes_side_header_expanded, |col| col.child(heading))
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
        surface: NotesEditorSurface,
        cx: &mut Context<Self>,
    ) -> Div {
        let frameless_workspace = surface.frameless_workspace;
        let show_nav_toggle = surface.show_nav_toggle;
        let show_dock = surface.show_dock;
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

        // Compact wrapping metadata band: Scope pill + removable tag chips + inline
        // "+ Add tag…" input + subtle ⓘ shortcut hint, with autocomplete pills below (R6, R8).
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
        let mut meta_inline = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .max_w(metrics.scale(EDITOR_SCOPE_MAX_WIDTH))
                    .min_w_0()
                    .child(scope_control),
            );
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
            meta_inline = meta_inline.child(chips_row);
        }
        meta_inline = meta_inline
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
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .tooltip(components::tooltip(strings.tags_format_hint))
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .child(icons::icon(
                        Icon::Info,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_MUTED),
                    )),
            );

        let mut meta_cell = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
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
            }))
            .child(meta_inline);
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
            meta_cell = meta_cell.child(suggest_row);
        }
        if let Some(problem) = editor.tags_problem.as_ref() {
            meta_cell = meta_cell.child(
                div()
                    .debug_selector(|| "notes.editor.tags_problem".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .whitespace_normal()
                    .child(SharedString::from(problem.clone())),
            );
        }

        // Compact single-line editor header: heading + ⓘ plaintext notice on left,
        // and non-wrapping Edit | [Split |] Preview mode switch on right (R6, R8).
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
                    this.notes_set_editor_mode(NoteEditorMode::Edit, true, cx);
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
                    this.notes_set_editor_mode(NoteEditorMode::Split, true, cx);
                })),
            );
        }
        mode_segments = mode_segments.child(
            components::segment(
                strings.mode_preview,
                effective_mode == NoteEditorMode::Preview,
                metrics,
            )
            .id("notes.editor.mode.preview")
            .debug_selector(|| "notes.editor.mode.preview".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes_set_editor_mode(NoteEditorMode::Preview, true, cx);
            })),
        );
        let plaintext_notice = div()
            .id("notes.plaintext_warning")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .debug_selector(|| "notes.plaintext_warning".to_owned())
            .tooltip(components::tooltip(strings.plaintext_warning))
            .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
            .child(
                icons::icon(
                    Icon::Info,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )
                .flex_none(),
            );

        let mut top_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HALF))
            .w_full()
            .min_w_0()
            .debug_selector(|| "notes.editor.header".to_owned());
        if frameless_workspace && show_nav_toggle {
            top_bar = top_bar.child(self.notes_fullscreen_nav_toggle_button(cx));
        }
        top_bar = top_bar
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "notes.editor.heading".to_owned())
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(heading_label),
            )
            .child(plaintext_notice)
            .child(div().flex_1().min_w_0())
            .child(mode_segments);
        if frameless_workspace && show_dock {
            top_bar = top_bar.child(self.notes_fullscreen_dock_button(cx));
        }

        // The two compact metadata rows (Title, inline Scope + Tags band) keep their
        // height down to the smallest window at large text, scrolling only if forced.
        let title_focus = editor.title.read(cx).focus_handle().clone();
        let tags_focus = editor.tags.read(cx).focus_handle().clone();
        let scope_open = self.picker_is_open(PickerKind::NotesEditorScope);
        let fields_scroll = editor.fields_scroll.clone();
        let revealed = editor.fields_revealed.clone();
        let reveal_focus = gpui::canvas(
            move |_bounds, window, cx| {
                let row = if title_focus.contains_focused(window, cx) {
                    Some(0)
                } else if tags_focus.contains_focused(window, cx) || scope_open {
                    Some(1)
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
            .gap(metrics.scale(spacing::HALF))
            .overflow_y_scroll()
            .child(title_cell)
            .child(meta_cell)
            .child(reveal_focus)
            .child(crate::app::scrollbar::bar(
                "notes.editor.fields.scrollbar",
                editor.fields_scroll.clone(),
            ));

        // Compact single-row symbol/icon Markdown formatting ribbon (R8).
        // Mode switching lives in `top_bar` above so the ribbon stays ~30-32px tall.
        let btn_size = metrics.scale(NOTE_TOOLBAR_BTN_SIZE);
        let fmt_symbol_btn = |id: &'static str,
                              symbol: &'static str,
                              mono: bool,
                              weight: FontWeight,
                              hint: &'static str,
                              fmt: MarkdownFormat,
                              cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(btn_size)
                .min_w(btn_size)
                .px(metrics.scale(spacing::HALF))
                .rounded(px(radius::SMALL))
                .cursor_pointer()
                .text_size(metrics.caption_size())
                .font_weight(weight)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .when(mono, |el| el.font_family(monospace_family()))
                .hover(|style| {
                    style
                        .bg(theme::swatch(palette::SURFACE_HOVER))
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                })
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
                .child(symbol)
        };
        let fmt_icon_btn = |id: &'static str,
                            icon: Icon,
                            hint: &'static str,
                            fmt: MarkdownFormat,
                            cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(btn_size)
                .h(btn_size)
                .rounded(px(radius::SMALL))
                .cursor_pointer()
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .hover(|style| {
                    style
                        .bg(theme::swatch(palette::SURFACE_HOVER))
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                })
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
                .child(icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_SECONDARY),
                ))
        };

        // Grouped secondary formatting & insert overflow popover (R8).
        let more_fmt_entries: [(
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            MarkdownFormat,
        ); 11] = [
            (
                "notes.editor.fmt.h1",
                strings.fmt_h1,
                "# ",
                strings.fmt_h1_hint,
                strings.fmt_group_text,
                MarkdownFormat::H1,
            ),
            (
                "notes.editor.fmt.h3",
                strings.fmt_h3,
                "### ",
                strings.fmt_h3_hint,
                strings.fmt_group_text,
                MarkdownFormat::H3,
            ),
            (
                "notes.editor.fmt.italic",
                strings.toolbar_italic,
                "*text*",
                strings.toolbar_italic_hint,
                strings.fmt_group_text,
                MarkdownFormat::Italic,
            ),
            (
                "notes.editor.fmt.strike",
                strings.fmt_strike,
                "~~text~~",
                strings.fmt_strike_hint,
                strings.fmt_group_text,
                MarkdownFormat::Strikethrough,
            ),
            (
                "notes.editor.fmt.bullet",
                strings.fmt_bullet,
                "- ",
                strings.fmt_bullet_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::BulletList,
            ),
            (
                "notes.editor.fmt.numbered",
                strings.fmt_numbered,
                "1. ",
                strings.fmt_numbered_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::NumberedList,
            ),
            (
                "notes.editor.fmt.quote",
                strings.toolbar_quote,
                "> ",
                strings.toolbar_quote_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Quote,
            ),
            (
                "notes.editor.fmt.callout",
                strings.fmt_callout,
                "[!NOTE]",
                strings.fmt_callout_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Callout,
            ),
            (
                "notes.editor.fmt.table",
                strings.fmt_table,
                "| | |",
                strings.fmt_table_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Table,
            ),
            (
                "notes.editor.fmt.link",
                strings.toolbar_link,
                "[](url)",
                strings.toolbar_link_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Link,
            ),
            (
                "notes.editor.fmt.var",
                strings.fmt_var,
                "{{var}}",
                strings.fmt_var_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::TemplateVar,
            ),
        ];
        let more_fmt_items: Vec<PickerItem> = more_fmt_entries
            .iter()
            .map(|(sel, label, detail, hint, group, _)| {
                PickerItem::new(*sel, *label)
                    .detail(*detail)
                    .group(*group)
                    .tooltip(*hint)
            })
            .collect();
        let more_fmt_actions: Vec<MarkdownFormat> = more_fmt_entries
            .iter()
            .map(|(_, _, _, _, _, fmt)| *fmt)
            .collect();
        let more_fmt_count = more_fmt_items.len();
        let more_fmt_open = self.picker_is_open(PickerKind::NotesFormatMore);
        let more_fmt_btn = div()
            .relative()
            .flex()
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(btn_size)
                    .h(btn_size)
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .when(more_fmt_open, |el| {
                        el.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .when(!more_fmt_open, |el| {
                        el.text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .hover(|style| {
                                style
                                    .bg(theme::swatch(palette::SURFACE_HOVER))
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            })
                    })
                    .id("notes.editor.fmt.more")
                    .debug_selector(|| "notes.editor.fmt.more".to_owned())
                    .tooltip(components::tooltip(strings.fmt_more_hint))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        this.toggle_picker(PickerKind::NotesFormatMore, more_fmt_count, window, cx);
                    }))
                    .child(icons::icon(
                        Icon::More,
                        metrics.small_icon_size(),
                        if more_fmt_open {
                            theme::swatch(palette::ACCENT_ON_TINT)
                        } else {
                            theme::swatch(palette::TEXT_SECONDARY)
                        },
                    )),
            )
            .children(self.picker_popover(
                PickerKind::NotesFormatMore,
                more_fmt_items,
                move |this, index, window, cx| {
                    if let Some(&fmt) = more_fmt_actions.get(index)
                        && let Some(editor) = this.notes_panel.editor.as_ref()
                    {
                        let body = editor.body.clone();
                        body.update(cx, |area, cx| area.apply_markdown_format(fmt, cx));
                        window.focus(body.read(cx).focus_handle());
                        cx.notify();
                    }
                },
                cx,
            ));

        let mono_active = editor.monospace;
        let mono_button = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(btn_size)
            .min_w(btn_size)
            .px(metrics.scale(spacing::HALF))
            .rounded(px(radius::SMALL))
            .cursor_pointer()
            .font_family(monospace_family())
            .text_size(metrics.caption_size())
            .font_weight(FontWeight::MEDIUM)
            .id("notes.editor.fmt.mono")
            .debug_selector(|| "notes.editor.fmt.mono".to_owned())
            .when(mono_active, |btn| {
                btn.bg(theme::swatch(palette::ACCENT_TINT))
                    .border_1()
                    .border_color(theme::faded(theme::swatch(palette::ACCENT), 0.45))
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            })
            .when(!mono_active, |btn| {
                btn.text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|style| {
                        style
                            .bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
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
            }))
            .child("M");

        // Always-available Templates picker menu (built-in + custom + save/manage, R5, R8).
        let mut tpl_items = Vec::new();
        let mut tpl_actions: Vec<EditorTemplateAction> = Vec::new();
        for (idx, builtin) in BUILTIN_NOTE_TEMPLATES.iter().enumerate() {
            let label = builtin_template_label(builtin.id, strings);
            tpl_items.push(
                PickerItem::new(format!("notes.editor.tpl_menu.builtin.{idx}"), label)
                    .group(strings.templates_builtin_group)
                    .icon(Icon::File),
            );
            tpl_actions.push(EditorTemplateAction::Apply {
                title: label.to_owned(),
                tags: vec![builtin.tag.to_owned()],
                body: builtin.body.to_owned(),
            });
        }
        for (idx, custom) in self.notes.templates().iter().enumerate() {
            tpl_items.push(
                PickerItem::new(
                    format!("notes.editor.tpl_menu.custom.{idx}"),
                    custom.name.clone(),
                )
                .group(strings.templates_custom_group)
                .icon(Icon::Star),
            );
            tpl_actions.push(EditorTemplateAction::Apply {
                title: custom.title_template.clone(),
                tags: custom.tags.clone(),
                body: custom.body.clone(),
            });
        }
        tpl_items.push(
            PickerItem::new("notes.editor.tpl_menu.save_as", strings.template_save_as)
                .icon(Icon::Plus)
                .enabled(self.notes.can_write()),
        );
        tpl_actions.push(EditorTemplateAction::SaveDraftAsTemplate);
        tpl_items.push(
            PickerItem::new("notes.editor.tpl_menu.manage", strings.template_manage)
                .icon(Icon::Settings),
        );
        tpl_actions.push(EditorTemplateAction::Manage);
        let tpl_count = tpl_items.len();
        let tpl_open = self.picker_is_open(PickerKind::NotesTemplates);

        let templates_menu_btn = div()
            .relative()
            .flex()
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(btn_size)
                    .h(btn_size)
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .when(tpl_open, |el| {
                        el.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .when(!tpl_open, |el| {
                        el.text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .hover(|style| {
                                style
                                    .bg(theme::swatch(palette::SURFACE_HOVER))
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            })
                    })
                    .id("notes.editor.templates.trigger")
                    .debug_selector(|| "notes.editor.templates.trigger".to_owned())
                    .tooltip(components::tooltip(strings.starter_templates))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        this.toggle_picker(PickerKind::NotesTemplates, tpl_count, window, cx);
                    }))
                    .child(icons::icon(
                        Icon::File,
                        metrics.small_icon_size(),
                        if tpl_open {
                            theme::swatch(palette::ACCENT_ON_TINT)
                        } else {
                            theme::swatch(palette::TEXT_SECONDARY)
                        },
                    )),
            )
            .children(self.picker_popover(
                PickerKind::NotesTemplates,
                tpl_items,
                move |this, index, window, cx| match tpl_actions.get(index) {
                    Some(EditorTemplateAction::Apply { title, tags, body }) => {
                        this.notes_apply_template_into_editor(title, tags, body, Some(window), cx);
                    }
                    Some(EditorTemplateAction::SaveDraftAsTemplate) => {
                        this.open_note_template_manager(None, true, cx);
                    }
                    Some(EditorTemplateAction::Manage) => {
                        this.open_note_template_manager(None, false, cx);
                    }
                    None => {}
                },
                cx,
            ));

        // Insert saved Snippet into editor body (compact icon button, R6, R8).
        let saved_snippets = self.snippets.snippets();
        let has_snippets = !saved_snippets.is_empty();
        let snippet_items: Vec<PickerItem> = saved_snippets
            .iter()
            .enumerate()
            .map(|(idx, snippet)| {
                let first_line = snippet
                    .body()
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
                    .to_owned();
                PickerItem::new(
                    format!("notes.editor.snippet.{idx}"),
                    snippet.name().to_owned(),
                )
                .detail(first_line)
                .icon(Icon::Terminal)
            })
            .collect();
        let snippet_bodies: Vec<String> =
            saved_snippets.iter().map(|s| s.body().to_owned()).collect();
        let snippet_count = snippet_items.len();
        let snippet_open = self.picker_is_open(PickerKind::NotesInsertSnippet);
        let insert_snippet_btn = div()
            .relative()
            .flex()
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(btn_size)
                    .h(btn_size)
                    .rounded(px(radius::SMALL))
                    .when(has_snippets && snippet_open, |el| {
                        el.cursor_pointer().bg(theme::swatch(palette::ACCENT_TINT))
                    })
                    .when(has_snippets && !snippet_open, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    })
                    .id("notes.editor.insert_snippet")
                    .debug_selector(|| "notes.editor.insert_snippet".to_owned())
                    .tooltip(components::tooltip(if has_snippets {
                        strings.insert_snippet_hint
                    } else {
                        strings.insert_snippet_empty
                    }))
                    .when(has_snippets, |btn| {
                        btn.on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.toggle_picker(
                                PickerKind::NotesInsertSnippet,
                                snippet_count,
                                window,
                                cx,
                            );
                        }))
                    })
                    .child(icons::icon(
                        Icon::Terminal,
                        metrics.small_icon_size(),
                        if !has_snippets {
                            theme::swatch(palette::DISABLED_TEXT)
                        } else if snippet_open {
                            theme::swatch(palette::ACCENT_ON_TINT)
                        } else {
                            theme::swatch(palette::TEXT_SECONDARY)
                        },
                    )),
            )
            .children(self.picker_popover(
                PickerKind::NotesInsertSnippet,
                snippet_items,
                move |this, index, window, cx| {
                    if let Some(body) = snippet_bodies.get(index) {
                        this.notes_insert_snippet_into_editor(body, Some(window), cx);
                    }
                },
                cx,
            ));

        let find_active = self.notes_panel.find_open;
        let find_btn = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(btn_size)
            .h(btn_size)
            .rounded(px(radius::SMALL))
            .cursor_pointer()
            .id("notes.editor.find")
            .debug_selector(|| "notes.editor.find".to_owned())
            .when(find_active, |btn| {
                btn.bg(theme::swatch(palette::ACCENT_TINT))
            })
            .when(!find_active, |btn| {
                btn.hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
            })
            .tooltip(components::tooltip(strings.find_in_note))
            .on_click(cx.listener(|this, _event, _window, cx| {
                if this.notes_panel.find_open {
                    this.notes_close_find(cx);
                } else {
                    this.notes_open_find(cx);
                }
            }))
            .child(icons::icon(
                Icon::Search,
                metrics.small_icon_size(),
                if find_active {
                    theme::swatch(palette::ACCENT_ON_TINT)
                } else {
                    theme::swatch(palette::TEXT_SECONDARY)
                },
            ));

        // Single-row compact symbol/icon ribbon (~30-32px tall, R8).
        let toolbar = if effective_mode == NoteEditorMode::Preview {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_end()
                .gap(metrics.scale(spacing::HAIRLINE))
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::HALF))
                .py(metrics.scale(spacing::HAIRLINE))
                .bg(theme::swatch(palette::SURFACE))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "notes.editor.toolbar".to_owned())
                .child(find_btn)
        } else {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HALF))
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::HALF))
                .py(metrics.scale(spacing::HAIRLINE))
                .bg(theme::swatch(palette::SURFACE))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .debug_selector(|| "notes.editor.toolbar".to_owned())
                .child(fmt_symbol_btn(
                    "notes.editor.fmt.h2",
                    "H",
                    false,
                    FontWeight::SEMIBOLD,
                    strings.fmt_h2_hint,
                    MarkdownFormat::H2,
                    cx,
                ))
                .child(fmt_symbol_btn(
                    "notes.editor.fmt.bold",
                    "B",
                    false,
                    FontWeight::BOLD,
                    strings.fmt_bold_hint,
                    MarkdownFormat::Bold,
                    cx,
                ))
                .child(fmt_symbol_btn(
                    "notes.editor.fmt.code",
                    "`",
                    true,
                    FontWeight::SEMIBOLD,
                    strings.fmt_code_hint,
                    MarkdownFormat::InlineCode,
                    cx,
                ))
                .child(fmt_symbol_btn(
                    "notes.editor.fmt.code_block",
                    "</>",
                    true,
                    FontWeight::MEDIUM,
                    strings.fmt_code_block_hint,
                    MarkdownFormat::CodeBlock,
                    cx,
                ))
                .child(fmt_icon_btn(
                    "notes.editor.fmt.checklist",
                    Icon::Check,
                    strings.fmt_checklist_hint,
                    MarkdownFormat::Checklist,
                    cx,
                ))
                .child(more_fmt_btn)
                .child(div().flex_1().min_w_0())
                .child(templates_menu_btn)
                .child(insert_snippet_btn)
                .child(find_btn)
                .child(mono_button)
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
                .track_focus(&self.notes_preview_focus)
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
                let find_query = (self.notes_panel.find_open
                    && !self.notes_panel.find_query.is_empty())
                .then(|| SharedString::from(self.notes_panel.find_query.clone()));
                let active_find = find_query
                    .as_ref()
                    .map(|_| self.notes_panel.find_active_index);
                let options = MarkdownOptions::new("notes.preview", locale)
                    .with_selection(self.markdown_selection.clone())
                    .with_find_query(find_query, active_find);
                pane = pane.child(render_markdown(&blocks, &options, metrics));
            }
            pane
        };

        let body_content: gpui::AnyElement = match effective_mode {
            NoteEditorMode::Edit => editor.body.clone().into_any_element(),
            NoteEditorMode::Preview => render_preview().into_any_element(),
            NoteEditorMode::Split => {
                // Keep split live preview scroll position synchronized with the editor's scroll ratio (R5).
                let body_for_sync = editor.body.clone();
                let preview_scroll_sync = editor.preview_scroll.clone();
                let last_ratio = editor.last_synced_scroll_ratio.clone();
                let sync_canvas = gpui::canvas(
                    move |_bounds, window, cx| {
                        let ratio = body_for_sync.read(cx).scroll_ratio();
                        if (ratio - last_ratio.get()).abs() > 0.0005 {
                            last_ratio.set(ratio);
                            body_for_sync
                                .read(cx)
                                .sync_scroll_handle(&preview_scroll_sync);
                            window.on_next_frame(|window, _cx| window.refresh());
                        }
                    },
                    |_bounds, (), _window, _cx| {},
                )
                .absolute()
                .size_0();
                div()
                    .debug_selector(|| "notes.editor.split".to_owned())
                    .relative()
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
                    .child(sync_canvas)
                    .into_any_element()
            }
        };

        // Unified editor card (frameless in full-screen document canvas, bordered in modal/side panel).
        let body_invalid = editor.body_problem.is_some();
        let show_starter_templates = editor.id.is_none()
            && editor.title.read(cx).text().trim().is_empty()
            && editor.body.read(cx).text().trim().is_empty()
            && effective_mode != NoteEditorMode::Preview;
        let starter_bar = show_starter_templates.then(|| {
            let mut bar = div()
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
                );
            for builtin in &BUILTIN_NOTE_TEMPLATES {
                let id_str = match builtin.id {
                    "incident" => "notes.editor.tpl.incident",
                    "deploy" => "notes.editor.tpl.deploy",
                    _ => "notes.editor.tpl.service",
                };
                let label = builtin_template_label(builtin.id, strings);
                let tag = builtin.tag.to_owned();
                let body_str = builtin.body.to_owned();
                bar = bar.child(
                    components::compact_button(label, Variant::Ghost, metrics)
                        .flex_none()
                        .id(id_str)
                        .debug_selector(move || id_str.to_owned())
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.notes_apply_template_into_editor(
                                label,
                                std::slice::from_ref(&tag),
                                &body_str,
                                Some(window),
                                cx,
                            );
                        })),
                );
            }
            for (idx, custom) in self.notes.templates().iter().take(4).enumerate() {
                let title_tpl = custom.title_template.clone();
                let tags = custom.tags.clone();
                let body_tpl = custom.body.clone();
                bar = bar.child(
                    components::compact_button(custom.name.clone(), Variant::Ghost, metrics)
                        .flex_none()
                        .id(("notes.editor.tpl.custom", idx))
                        .debug_selector(move || format!("notes.editor.tpl.custom.{idx}"))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.notes_apply_template_into_editor(
                                &title_tpl,
                                &tags,
                                &body_tpl,
                                Some(window),
                                cx,
                            );
                        })),
                );
            }
            bar
        });

        let editor_find_bar = self.notes_panel.find_open.then(|| {
            let total = if self.notes_panel.find_query.is_empty() {
                0
            } else if effective_mode == NoteEditorMode::Preview {
                let draft_title = editor.title.read(cx).text().to_owned();
                let draft_body = editor.body.read(cx).text().to_owned();
                let blocks = note_blocks_for_display(&draft_title, &draft_body);
                count_markdown_find_matches(&blocks, &self.notes_panel.find_query)
            } else {
                editor
                    .body
                    .read(cx)
                    .find_matches(&self.notes_panel.find_query)
                    .len()
            };
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .border_b_1()
                .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
                .bg(theme::swatch(palette::SURFACE))
                .child(self.notes_find_bar(total, cx))
        });

        let body_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .min_w_0()
            .map(|card| {
                if frameless_workspace && !body_invalid {
                    card.border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .bg(theme::swatch(palette::CANVAS))
                } else {
                    card.rounded(px(radius::MEDIUM))
                        .border_1()
                        .border_color(theme::swatch(if body_invalid {
                            palette::DANGER
                        } else {
                            palette::BORDER_STRONG
                        }))
                        .bg(theme::swatch(palette::CANVAS))
                }
            })
            .overflow_hidden()
            .child(toolbar)
            .children(editor_find_bar)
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

        let editor_col = div()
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
            });

        if frameless_workspace && effective_mode != NoteEditorMode::Split {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(editor_col.max_w(metrics.scale(NOTES_DOC_MAX_WIDTH)))
        } else {
            editor_col
        }
    }

    /// Cmd/Ctrl+S and Cmd/Ctrl+Enter save the draft; Cmd/Ctrl+B/I/E/K apply Markdown
    /// formatting when the body editor is focused. Preview toggling is dispatched via
    /// the configurable `notes.toggle_preview` keymap action.
    pub(super) fn notes_save_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "f" && modifiers.number_of_modifiers() == 1 && modifiers.secondary() {
            cx.stop_propagation();
            self.notes_open_find(cx);
            return;
        }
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

    /// Whether what `editor` holds is what the library holds: a saved note without changes
    /// here or elsewhere, whose last save did not fail.
    fn notes_editor_saved(&self, editor: &NoteEditor, cx: &App) -> bool {
        editor.problem.is_none()
            && !editor.is_dirty(cx)
            && editor
                .id
                .and_then(|id| self.notes.get(id))
                .is_some_and(|note| editor.library == Some(EditorSnapshot::of_note(note)))
    }

    /// Under the editor: a refused save, the question before the draft is dropped,
    /// then whether the note is saved, Cancel and Save. It never scrolls with the body.
    fn notes_editor_footer(&self, editor: &NoteEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let save_keys = if cfg!(target_os = "macos") {
            "⌘S"
        } else {
            "Ctrl+S"
        };
        let saved = self.notes_editor_saved(editor, cx);
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let can_revert = self
            .notes_revert_snapshot
            .as_ref()
            .is_some_and(|(snap_id, initial)| {
                *snap_id == editor.id && editor.snapshot(cx) != *initial
            });
        let (status_label, status_tone_token) = match self.notes_autosave_status {
            NotesAutoSaveStatus::Saving => (wb.runbook_saving_draft, palette::TEXT_MUTED),
            NotesAutoSaveStatus::Saved => (wb.runbook_auto_saved, palette::TEXT_MUTED),
            NotesAutoSaveStatus::Idle => {
                if saved {
                    (strings.state_saved, palette::TEXT_MUTED)
                } else {
                    (strings.state_unsaved, palette::WARNING)
                }
            }
        };
        let body_chars = editor.body.read(cx).text().chars().count();
        let near_limit = body_chars >= MAX_NOTE_BODY_CHARS.saturating_mul(85) / 100;
        let over_limit = body_chars > MAX_NOTE_BODY_CHARS;
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .debug_selector(move || {
                        if saved {
                            "notes.editor.saved".to_owned()
                        } else {
                            "notes.editor.unsaved".to_owned()
                        }
                    })
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(status_tone_token))
                    .child(
                        div()
                            .debug_selector(|| "notes.editor.autosave_status".to_owned())
                            .child(status_label),
                    ),
            )
            .when(can_revert, |row| {
                row.child(
                    components::compact_button(wb.runbook_revert, Variant::Ghost, metrics)
                        .id("notes.editor.revert")
                        .debug_selector(|| "notes.editor.revert".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.notes_revert_editor(cx);
                        })),
                )
            })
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
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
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
                            .tooltip(components::tooltip(format!(
                                "{} ({save_keys})",
                                strings.save
                            )))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_note_editor(cx);
                            })),
                    ),
            );

        let leave_question = editor.confirm_leave.as_ref().map(|to| {
            let prompt = match to {
                LeaveEditor::ActivateSession(_) => strings.discard_prompt_session,
                LeaveEditor::OpenAi => strings.discard_prompt_ai,
                _ => strings.discard_prompt,
            };
            components::banner(Tone::Warning, metrics)
                .debug_selector(|| "notes.discard_confirm_bar".to_owned())
                .on_key_down(cx.listener(Self::notes_question_tab_key))
                // One row when the text keeps a readable width beside the buttons, else
                // the buttons go under it.
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .debug_selector(|| "notes.discard.prompt".to_owned())
                        .flex_1()
                        .min_w(metrics.scale(LEAVE_PROMPT_MIN_WIDTH))
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(prompt),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(metrics.scale(spacing::TIGHT))
                        .children(self.notes_question_buttons(editor, NoteQuestion::Leave, cx)),
                )
        });

        let changed_elsewhere = self.note_changed_elsewhere(editor).is_some();
        let asks_overwrite = self.notes_question() == Some(NoteQuestion::Overwrite);
        // A short panel has no room for a notice beside the question of leaving.
        let notice = if editor.confirm_leave.is_some() {
            None
        } else if editor.removed_elsewhere {
            Some(("notes.editor.removed_elsewhere", strings.removed_elsewhere))
        } else if changed_elsewhere && !asks_overwrite {
            Some(("notes.editor.changed_elsewhere", strings.changed_elsewhere))
        } else {
            None
        }
        .map(|(selector, text)| {
            components::banner(Tone::Warning, metrics)
                .debug_selector(move || selector.to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(text),
                )
        });
        let overwrite_question = asks_overwrite.then(|| {
            components::banner(Tone::Warning, metrics)
                .debug_selector(|| "notes.overwrite_confirm_bar".to_owned())
                .on_key_down(cx.listener(Self::notes_question_tab_key))
                .flex_col()
                .items_start()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(strings.overwrite_prompt),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .children(self.notes_question_buttons(editor, NoteQuestion::Overwrite, cx)),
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
            .children(notice)
            .children(leave_question)
            // The question's buttons stand in for Cancel and Save, so a short panel holds it.
            .map(|footer| match overwrite_question {
                Some(question) => footer.child(question),
                None => footer.child(actions),
            })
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
        } else if self.workspace.destination() != Destination::Notes
            && self.capture_overlay() != Some("notes")
        {
            return Err("the Runbook workspace is not open".to_owned());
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
    pub(crate) fn open_notes_editor_for_test(&mut self, cx: &mut Context<Self>) {
        self.open_new_note_tool(cx);
    }

    /// Whether the notes side panel is drawn beside a terminal now, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_saved_for_test(&self, cx: &App) -> Option<bool> {
        let editor = self.notes_panel.editor.as_ref()?;
        Some(self.notes_editor_saved(editor, cx))
    }

    /// Whether the side panel's filters are put on show, for a test.
    #[cfg(test)]
    pub(crate) fn notes_filters_open_for_test(&self) -> bool {
        self.notes_filters_open
    }

    /// How often the import has asked for files, for a test.
    #[cfg(test)]
    pub(crate) fn notes_import_prompts_for_test(&self) -> usize {
        IMPORT_PROMPTS.with(Cell::get)
    }

    /// Why the notes could not be read, for a test.
    #[cfg(test)]
    pub(crate) fn notes_read_problem_for_test(&self) -> Option<&str> {
        self.notes.read_problem()
    }

    #[cfg(test)]
    pub(crate) fn notes_side_panel_drawn_for_test(&self) -> bool {
        self.notes_side_panel_drawn()
    }

    /// Whether the session's notes side panel is open, for a test.
    #[cfg(test)]
    pub(crate) fn notes_side_panel_open_for_test(&self) -> bool {
        self.right_dock
            .contains(crate::app::workbench::DockTool::Notes)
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

    /// Opens the notes dialog over the page, for a test.
    #[cfg(test)]
    pub(crate) fn open_notes_dialog_for_test(&mut self, cx: &mut Context<Self>) {
        self.ensure_notes_search_field(cx);
        self.ensure_selected_note();
        self.open_tool(Tool::Notes, cx);
    }

    /// Whether the find bar is open, for a test.
    #[cfg(test)]
    pub(crate) fn notes_find_open_for_test(&self) -> bool {
        self.notes_panel.find_open
    }

    /// Whether the notes list has the keyboard, for a test.
    #[cfg(test)]
    pub(crate) fn notes_list_focused_for_test(&self, window: &Window) -> bool {
        self.notes_panel
            .focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window))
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

    /// Whether the editor asks which version of its note to keep, for a test.
    #[cfg(test)]
    pub(crate) fn notes_asks_overwrite_for_test(&self) -> bool {
        self.notes_question() == Some(NoteQuestion::Overwrite)
    }

    /// Which of the editor's title, tags and body has the keyboard, for a test.
    #[cfg(test)]
    pub(crate) fn notes_editor_focused_field_for_test(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<usize> {
        let editor = self.notes_panel.editor.as_ref()?;
        [
            editor.title.read(cx).focus_handle(),
            editor.tags.read(cx).focus_handle(),
            editor.body.read(cx).focus_handle(),
        ]
        .into_iter()
        .position(|focus| focus.is_focused(window))
    }

    /// What holds the keyboard for the draft's preview, for a test.
    #[cfg(test)]
    pub(crate) fn notes_preview_focus_for_test(&self) -> &gpui::FocusHandle {
        &self.notes_preview_focus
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

    #[cfg(test)]
    pub(crate) fn notes_autosave_status_for_test(&self) -> &'static str {
        match self.notes_autosave_status {
            NotesAutoSaveStatus::Idle => "idle",
            NotesAutoSaveStatus::Saving => "saving",
            NotesAutoSaveStatus::Saved => "saved",
        }
    }

    #[cfg(test)]
    pub(crate) fn notes_side_header_expanded_for_test(&self) -> bool {
        self.notes_side_header_expanded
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

/// Action dispatched from the editor's Templates menu (R5).
#[derive(Clone, Debug)]
enum EditorTemplateAction {
    Apply {
        title: String,
        tags: Vec<String>,
        body: String,
    },
    SaveDraftAsTemplate,
    Manage,
}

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
    /// Full-screen 3-pane document canvas: frameless full-height reading surface (R5).
    Workspace,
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

/// Zero-allocation case-insensitive lexicographical comparison equivalent to
/// `a.to_lowercase().cmp(&b.to_lowercase())` (R13).
fn cmp_str_lowercase(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()));
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// Case-insensitive substring match against an already-lowercased needle, avoiding
/// heap allocations on ASCII strings (R13).
fn contains_lowercase_needle(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let needle = needle_lower.as_bytes();
        return haystack.as_bytes().windows(needle.len()).any(|window| {
            window
                .iter()
                .zip(needle)
                .all(|(h, n)| h.to_ascii_lowercase() == *n)
        });
    }
    haystack.to_lowercase().contains(needle_lower)
}

#[cfg(test)]
mod tests {
    use shellune_core::{
        MAX_NOTE_TAGS, Note, NoteProblem, NoteScope, format_note_markdown,
        parse_imported_markdown_full,
    };

    use super::{
        NoteProblemField, add_tag_chip, default_note_export_name, note_blocks_for_display,
        note_excerpt, note_problem_field,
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
    fn duplicate_h1_suppression_keeps_code_block_indices_and_formats_lossless_frontmatter() {
        let note = Note::new(
            "Nginx 502",
            vec!["ops".to_owned(), "nginx".to_owned()],
            NoteScope::Global,
            "# Nginx 502\n\n- [ ] Check socket\n\n```sh\nnginx -t\n```",
            100,
        )
        .expect("valid note");
        let blocks = note_blocks_for_display(note.title(), note.body());
        assert_eq!(blocks.len(), 2, "leading duplicate H1 is omitted");

        let exported = format_note_markdown(&note);
        assert!(exported.starts_with("---\n"));
        let imported = parse_imported_markdown_full("fallback", &exported);
        assert_eq!(imported.title, note.title());
        assert_eq!(imported.tags, note.tags());
        assert_eq!(imported.scope, Some(NoteScope::Global));
        assert_eq!(imported.pinned, Some(false));
        assert_eq!(imported.body, note.body());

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

    #[test]
    fn zero_alloc_lowercase_helpers_match_std_to_lowercase() {
        for (a, b) in [
            ("Alpha", "beta"),
            ("beta", "ALPHA"),
            ("nginx-prod", "NGINX-PROD"),
            ("运维笔记", "运维笔记"),
            ("Straße", "strasse"),
            ("", "a"),
        ] {
            assert_eq!(
                super::cmp_str_lowercase(a, b),
                a.to_lowercase().cmp(&b.to_lowercase()),
                "cmp mismatch for ({a:?}, {b:?})"
            );
        }
        for (haystack, needle) in [
            ("prod-web-01.example.com", "web-01"),
            ("10.0.0.15", "0.0.1"),
            ("生产主机-DB", "db"),
            ("生产主机-DB", "主机"),
            ("short", "much-longer"),
            ("anything", ""),
        ] {
            let expected = haystack.to_lowercase().contains(needle);
            assert_eq!(
                super::contains_lowercase_needle(haystack, needle),
                expected,
                "contains mismatch for ({haystack:?}, {needle:?})"
            );
        }
    }
}
