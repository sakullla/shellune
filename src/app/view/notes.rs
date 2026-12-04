//! Runbook notes UI: standalone modal manager (`Tool::Notes`) and session
//! right-side docked panel (`SessionSidePanel::Notes`), supporting Global/Host/Group
//! scopes, search and tag filtering, dangling scope notice and rebinding,
//! plaintext non-secret warning, Markdown code block Insert/Confirm-Run actions,
//! and explicit Attach-to-AI handoff (R1, R2, R3, R4).

use std::collections::BTreeSet;

use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, px};

use shellune_core::{GroupPath, HostId, Note, NoteCodeBlock, NoteId, NoteScope, SessionKind};

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent, Tool};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::notes::{NoteEditor, NotesFilter, format_tags_input, parse_tags_input};
use crate::app::terminal::SnippetOffer;
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Maximum height of the Markdown body editor before scrolling, before zoom.
const NOTE_BODY_MAX_HEIGHT: f32 = 200.0;

/// Maximum height of the notes list in the modal dialog, before zoom.
const NOTE_LIST_MAX_HEIGHT: f32 = 220.0;

/// Maximum height of the note reader pane in the modal dialog, before zoom.
const NOTE_DETAIL_MAX_HEIGHT: f32 = 280.0;

/// Maximum height of a rendered code block preview before scrolling, before zoom.
const CODE_BLOCK_MAX_HEIGHT: f32 = 160.0;

/// Maximum height of scrollable host/group scope pickers before scrolling, before zoom.
const NOTE_PICKER_MAX_HEIGHT: f32 = 112.0;

/// Width of the docked session side panel for notes / AI, before zoom.
pub(super) const SIDE_PANEL_WIDTH: f32 = 360.0;

/// Modal width for the standalone Runbook notes manager, before zoom.
const NOTES_MODAL_WIDTH: f32 = 640.0;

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
    pub fn open_notes_tool(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        self.ensure_notes_search_field(cx);
        self.notes_panel.scope_filter = NotesFilter::All;
        self.notes_panel.reset_transient();
        self.ensure_selected_note();
        self.open_tool(Tool::Notes, cx);
    }

    /// Opens the standalone Runbook notes tool pre-filtered to one saved host (R2).
    pub fn open_notes_for_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        self.ensure_notes_search_field(cx);
        self.notes_panel.scope_filter = NotesFilter::Host(host_id);
        self.notes_panel.reset_transient();
        self.ensure_selected_note();
        self.open_tool(Tool::Notes, cx);
    }

    /// Opens the Runbook notes manager directly on a blank new-note editor (R2).
    pub fn open_new_note_tool(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        self.ensure_notes_search_field(cx);
        let default_scope = self.default_scope_for_active_session();
        self.start_note_editor(None, default_scope, "", "", "", cx);
        self.open_tool(Tool::Notes, cx);
    }

    /// Opens or closes the Runbook notes session side panel (R2).
    pub fn toggle_notes_side_panel(&mut self, cx: &mut Context<Self>) {
        if !self.notes_enabled {
            return;
        }
        if self.session_side_panel == Some(super::SessionSidePanel::Notes) {
            self.session_side_panel = None;
            self.notes_panel.reset_transient();
        } else {
            if let Some(session_id) = self.active
                && self.files.is_open(session_id)
            {
                self.toggle_files(session_id, cx);
            }
            self.ensure_notes_search_field(cx);
            self.notes_panel.scope_filter = NotesFilter::Session;
            self.notes_panel.reset_transient();
            self.ensure_selected_note();
            self.session_side_panel = Some(super::SessionSidePanel::Notes);
        }
        cx.notify();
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

    /// Creates a new note from an AI reply and opens it in the notes panel (R3).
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
        let title_field =
            cx.new(|cx| TextField::with_text(strings.field_title_placeholder, title, cx));
        let tags_field =
            cx.new(|cx| TextField::with_text(strings.field_tags_placeholder, tags, cx));
        let body_area = cx.new(|cx| {
            let mut area = TextArea::new(body, metrics.scale(NOTE_BODY_MAX_HEIGHT), cx);
            area.set_placeholder(strings.field_body_placeholder, cx);
            area
        });
        self.notes_panel.pending_delete = None;
        self.notes_panel.rebind_for = None;
        self.notes_panel.editor = Some(NoteEditor {
            id,
            title: title_field,
            tags: tags_field,
            scope,
            body: body_area,
            problem: None,
        });
        cx.notify();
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
        let Some(editor) = self.notes_panel.editor.as_ref() else {
            return;
        };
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
                self.notes_panel.rebind_for = None;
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

    fn scope_badge_label(&self, scope: &NoteScope) -> (String, Tone) {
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
    pub(super) fn notes_tool(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        close: fn(&mut Self, &mut Context<Self>),
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let (header, subtitle) = self.modal_header(
            Some(Icon::File),
            strings.title.to_owned(),
            Some(strings.subtitle.to_owned()),
            "notes.close",
            cx,
            close,
        );
        let content = self.notes_body(false, cx);
        let dismiss = cx.listener(move |this, _event, _window, cx| close(this, cx));
        self.modal_with(
            window,
            "tool.notes",
            NOTES_MODAL_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::LOOSE))
                    .pb(metrics.scale(spacing::LOOSE))
                    .child(content)
                    .into_any_element(),
                footer: None,
            },
            ModalBehaviour {
                dismiss: Some(Box::new(dismiss)),
                ..ModalBehaviour::default()
            },
        )
    }

    /// Renders the Runbook notes session right-side docked panel (`SessionSidePanel::Notes`).
    pub(super) fn notes_side_panel(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(icons::icon(
                Icon::File,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_SECONDARY),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.title),
            )
            .when(self.ai_enabled, |row| {
                row.child(
                    components::compact_button(
                        copy::ai_for(self.workspace.locale()).panel_title,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("notes.side.switch_ai")
                    .debug_selector(|| "notes.side.switch_ai".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.open_ai_panel(cx);
                    })),
                )
            })
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id("notes.side.close")
                    .debug_selector(|| "notes.side.close".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.session_side_panel = None;
                        this.notes_panel.reset_transient();
                        cx.notify();
                    })),
            );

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
                    .child(self.notes_body(true, cx)),
            )
    }

    fn notes_body(&self, in_side_panel: bool, cx: &mut Context<Self>) -> Div {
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
            return root.child(self.notes_editor_view(editor, cx));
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
            toolbar = toolbar.child(div().flex_1().min_w_0().child(search.clone()));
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
                if !this.notes.can_write() {
                    return;
                }
                let scope = this.default_scope_for_active_session();
                this.start_note_editor(None, scope, "", "", "", cx);
            })),
        );
        root = root.child(toolbar);

        // Scope filter pills.
        let has_dangling = self.notes.notes().iter().any(|n| self.note_is_dangling(n));
        let mut filters = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));

        if self.active.is_some() {
            let active = self.notes_panel.scope_filter == NotesFilter::Session;
            filters = filters.child(
                components::compact_button(
                    strings.scope_session,
                    if active {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("notes.filter.session")
                .debug_selector(|| "notes.filter.session".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_panel.scope_filter = NotesFilter::Session;
                    this.ensure_selected_note();
                    cx.notify();
                })),
            );
        }
        let all_active = self.notes_panel.scope_filter == NotesFilter::All;
        filters = filters.child(
            components::compact_button(
                strings.scope_all,
                if all_active {
                    Variant::Primary
                } else {
                    Variant::Ghost
                },
                metrics,
            )
            .id("notes.filter.all")
            .debug_selector(|| "notes.filter.all".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes_panel.scope_filter = NotesFilter::All;
                this.ensure_selected_note();
                cx.notify();
            })),
        );
        let global_active = self.notes_panel.scope_filter == NotesFilter::Global;
        filters = filters.child(
            components::compact_button(
                strings.scope_global,
                if global_active {
                    Variant::Primary
                } else {
                    Variant::Ghost
                },
                metrics,
            )
            .id("notes.filter.global")
            .debug_selector(|| "notes.filter.global".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.notes_panel.scope_filter = NotesFilter::Global;
                this.ensure_selected_note();
                cx.notify();
            })),
        );
        if has_dangling {
            let dangling_active = self.notes_panel.scope_filter == NotesFilter::Dangling;
            filters = filters.child(
                components::compact_button(
                    strings.scope_dangling,
                    if dangling_active {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("notes.filter.dangling")
                .debug_selector(|| "notes.filter.dangling".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_panel.scope_filter = NotesFilter::Dangling;
                    this.ensure_selected_note();
                    cx.notify();
                })),
            );
        }
        // Offer group scope filters for all existing explicit and host-derived groups.
        for (g_idx, group) in self.all_group_paths().into_iter().enumerate() {
            let group_path = group;
            let active = self.notes_panel.scope_filter == NotesFilter::Group(group_path.clone());
            filters = filters.child(
                components::compact_button(
                    group_path.to_canonical(),
                    if active {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(("notes.filter.group", g_idx))
                .debug_selector(move || format!("notes.filter.group.{g_idx}"))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.notes_panel.scope_filter = NotesFilter::Group(group_path.clone());
                    this.ensure_selected_note();
                    cx.notify();
                })),
            );
        }
        root = root.child(
            div()
                .id("notes.filter.scroll")
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(NOTE_PICKER_MAX_HEIGHT))
                .overflow_y_scroll()
                .child(filters),
        );

        // Tag filter row (when tags exist).
        let tags = self.all_note_tags();
        if !tags.is_empty() {
            let mut tag_row = div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE));
            let all_tags = self.notes_panel.tag_filter.is_none();
            tag_row = tag_row.child(
                components::compact_button(
                    strings.all_tags,
                    if all_tags {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("notes.tag.all")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.notes_panel.tag_filter = None;
                    this.ensure_selected_note();
                    cx.notify();
                })),
            );
            for (idx, tag) in tags.into_iter().enumerate() {
                let is_active = self
                    .notes_panel
                    .tag_filter
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(&tag));
                let tag_clone = tag.clone();
                tag_row = tag_row.child(
                    components::compact_button(
                        format!("#{tag}"),
                        if is_active {
                            Variant::Secondary
                        } else {
                            Variant::Ghost
                        },
                        metrics,
                    )
                    .id(("notes.tag", idx))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.notes_panel.tag_filter = Some(tag_clone.clone());
                        this.ensure_selected_note();
                        cx.notify();
                    })),
                );
            }
            root = root.child(tag_row);
        }

        // Filtered notes list.
        let visible = self.filtered_notes();
        if visible.is_empty() {
            let msg = if self.notes.notes().is_empty() {
                strings.empty
            } else {
                strings.empty_search
            };
            return root.child(
                div()
                    .py(metrics.scale(spacing::LOOSE))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "notes.empty".to_owned())
                    .child(msg),
            );
        }

        let mut list = div()
            .id("notes.list")
            .debug_selector(|| "notes.list".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .max_h(metrics.scale(NOTE_LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.notes_panel.list_scroll);

        for (idx, note) in visible.iter().enumerate() {
            let id = note.id();
            let selected = self.notes_panel.selected == Some(id);
            let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
            list = list.child(
                div()
                    .id(("notes.row", idx))
                    .debug_selector(move || format!("notes.row.{idx}"))
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::NARROW))
                    .rounded(px(radius::MEDIUM))
                    .cursor_pointer()
                    .bg(theme::swatch(if selected {
                        palette::ACCENT_TINT
                    } else {
                        palette::RAISED
                    }))
                    .border_1()
                    .border_color(theme::swatch(if selected {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.notes_panel.selected = Some(id);
                        this.notes_panel.pending_delete = None;
                        this.notes_panel.rebind_for = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(note.title().to_owned())),
                    )
                    .child(components::chip(scope_label, scope_tone, metrics)),
            );
        }
        root = root.child(list);

        // Selected note detail / reader pane (resolved strictly against visible notes).
        if let Some(note) = self.active_note_in(&visible) {
            root = root.child(self.note_detail_view(note, in_side_panel, cx));
        }

        root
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
        in_side_panel: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let id = note.id();
        let dangling = self.note_is_dangling(note);
        let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
        let code_blocks = note.code_blocks();
        let note_title = note.title().to_owned();
        let note_body = note.body().to_owned();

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
            .when(in_side_panel, |d| d.flex_1().min_h_0().overflow_y_scroll())
            .when(!in_side_panel, |d| {
                d.max_h(metrics.scale(NOTE_DETAIL_MAX_HEIGHT))
                    .overflow_y_scroll()
            })
            .track_scroll(&self.notes_panel.detail_scroll);

        // Title + action buttons.
        let mut header_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(note_title.clone())),
            )
            .child(components::chip(scope_label, scope_tone, metrics));

        if self.ai_enabled {
            header_row = header_row.child(
                components::compact_button(strings.attach_to_ai, Variant::Secondary, metrics)
                    .id("notes.detail.attach_ai")
                    .debug_selector(|| "notes.detail.attach_ai".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.attach_note_to_ai(id, cx);
                    })),
            );
        }

        header_row = header_row
            .child(
                components::compact_button(strings.edit, Variant::Ghost, metrics)
                    .id("notes.detail.edit")
                    .debug_selector(|| "notes.detail.edit".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.open_edit_note(id, cx);
                    })),
            )
            .child(
                components::compact_button(strings.delete, Variant::Danger, metrics)
                    .id("notes.detail.delete")
                    .debug_selector(|| "notes.detail.delete".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.notes_panel.pending_delete = Some(id);
                        cx.notify();
                    })),
            );
        detail = detail.child(header_row);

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
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_panel.pending_delete = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        // Dangling scope notice + one-click Rebind controls (R2).
        if dangling {
            let mut rebind_box = components::banner(Tone::Warning, metrics)
                .debug_selector(|| "notes.dangling_notice".to_owned())
                .flex_col()
                .items_start()
                .gap(metrics.scale(spacing::TIGHT))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .whitespace_normal()
                        .child(strings.dangling_notice),
                );
            let mut actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(
                    components::compact_button(strings.rebind_global, Variant::Secondary, metrics)
                        .id("notes.rebind.global")
                        .debug_selector(|| "notes.rebind.global".to_owned())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.rebind_note_scope(id, NoteScope::Global, cx);
                        })),
                );
            // Offer quick rebind to all saved SSH/desktop/serial records and all groups.
            for (h_idx, record) in self.book.records().into_iter().enumerate() {
                let host_id = record.id();
                let label = copy::fill(strings.rebind_current_host, &[("name", record.name())]);
                actions = actions.child(
                    components::compact_button(label, Variant::Ghost, metrics)
                        .id(("notes.rebind.host", h_idx))
                        .debug_selector(move || format!("notes.rebind.host.{h_idx}"))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.rebind_note_scope(id, NoteScope::Host { host_id }, cx);
                        })),
                );
            }
            for (g_idx, group_path) in self.all_group_paths().into_iter().enumerate() {
                let canonical = group_path.to_canonical();
                let label = copy::fill(strings.rebind_group, &[("path", canonical.as_str())]);
                actions = actions.child(
                    components::compact_button(label, Variant::Ghost, metrics)
                        .id(("notes.rebind.group", g_idx))
                        .debug_selector(move || format!("notes.rebind.group.{g_idx}"))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.rebind_note_scope(
                                id,
                                NoteScope::Group {
                                    group_path: group_path.clone(),
                                },
                                cx,
                            );
                        })),
                );
            }
            rebind_box = rebind_box.child(
                div()
                    .id("notes.rebind.scroll")
                    .w_full()
                    .min_w_0()
                    .max_h(metrics.scale(NOTE_PICKER_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .child(actions),
            );
            detail = detail.child(rebind_box);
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

        // Markdown body text.
        if !note_body.trim().is_empty() {
            detail = detail.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.body_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "notes.detail.body".to_owned())
                    .child(SharedString::from(note_body)),
            );
        }

        // Extracted fenced command/code blocks with Insert & Confirm & Run actions (R3).
        if !code_blocks.is_empty() {
            detail = detail.child(
                div()
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(strings.code_blocks_heading),
            );
            for block in code_blocks {
                detail = detail.child(self.render_note_code_block(block, cx));
            }
        }

        detail
    }

    fn render_note_code_block(&self, block: NoteCodeBlock, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let idx = block.index;
        let code_for_insert = block.code.clone();
        let code_for_run = block.code.clone();
        let lang = block.language.clone().unwrap_or_else(|| "sh".to_owned());

        let has_live_terminal = self
            .shows_terminal(self.workspace.destination())
            .then(|| self.active_pane())
            .flatten()
            .is_some_and(|pane| pane.read(cx).is_live());

        div()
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
            .debug_selector(move || format!("notes.code_block.{idx}"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(components::tag(lang, metrics))
                    .child(div().flex_1())
                    .child(
                        components::compact_button_with_state(
                            strings.insert_code,
                            Variant::Secondary,
                            if has_live_terminal {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id(("notes.code.insert", idx))
                        .debug_selector(move || format!("notes.code.insert.{idx}"))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.stage_terminal_command(&code_for_insert, false, false, cx);
                            },
                        )),
                    )
                    .child(
                        components::compact_button_with_state(
                            strings.run_code,
                            Variant::Primary,
                            if has_live_terminal {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id(("notes.code.run", idx))
                        .debug_selector(move || format!("notes.code.run.{idx}"))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                // R3: Runbook direct run ALWAYS requires explicit confirmation.
                                this.stage_terminal_command(&code_for_run, true, true, cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_h(metrics.scale(CODE_BLOCK_MAX_HEIGHT))
                    .overflow_hidden()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .whitespace_normal()
                    .child(SharedString::from(block.code)),
            )
    }

    fn notes_editor_view(&self, editor: &NoteEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());

        // Scope picker buttons: Global, active/saved hosts, saved groups.
        let mut scope_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                components::compact_button(
                    strings.scope_global,
                    if editor.scope.is_global() {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id("notes.editor.scope.global")
                .debug_selector(|| "notes.editor.scope.global".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.scope = NoteScope::Global;
                        cx.notify();
                    }
                })),
            );

        for (idx, record) in self.book.records().into_iter().enumerate() {
            let host_id = record.id();
            let selected = editor.scope.host_id() == Some(host_id);
            scope_row = scope_row.child(
                components::compact_button(
                    format!("{}: {}", strings.scope_host, record.name()),
                    if selected {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(("notes.editor.scope.host", idx))
                .debug_selector(move || format!("notes.editor.scope.host.{idx}"))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.scope = NoteScope::Host { host_id };
                        cx.notify();
                    }
                })),
            );
        }

        for (idx, group_path) in self.all_group_paths().into_iter().enumerate() {
            let selected = editor.scope.group_path() == Some(&group_path);
            scope_row = scope_row.child(
                components::compact_button(
                    format!("{}: {}", strings.scope_group, group_path.to_canonical()),
                    if selected {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    metrics,
                )
                .id(("notes.editor.scope.group", idx))
                .debug_selector(move || format!("notes.editor.scope.group.{idx}"))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if let Some(editor) = this.notes_panel.editor.as_mut() {
                        editor.scope = NoteScope::Group {
                            group_path: group_path.clone(),
                        };
                        cx.notify();
                    }
                })),
            );
        }

        let scope_picker = div()
            .id("notes.editor.scope.scroll")
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(NOTE_PICKER_MAX_HEIGHT))
            .overflow_y_scroll()
            .child(scope_row);

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "notes.editor".to_owned())
            // R2: Explicit plaintext non-secret warning banner.
            .child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "notes.plaintext_warning".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .whitespace_normal()
                            .child(strings.plaintext_warning),
                    ),
            )
            .child(components::field_row(strings.field_title, metrics).child(editor.title.clone()))
            .child(components::field_row(strings.field_tags, metrics).child(editor.tags.clone()))
            .child(components::field_row(strings.field_scope, metrics).child(scope_picker))
            .child(components::field_row(strings.field_body, metrics).child(editor.body.clone()))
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::button(strings.cancel, Variant::Ghost, metrics)
                            .id("notes.editor.cancel")
                            .debug_selector(|| "notes.editor.cancel".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.notes_panel.editor = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        components::button(strings.save, Variant::Primary, metrics)
                            .id("notes.editor.save")
                            .debug_selector(|| "notes.editor.save".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_note_editor(cx);
                            })),
                    ),
            )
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
}
