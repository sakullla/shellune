//! Using a shortcut command (R2): the chooser a terminal's bar opens, and the form that
//! fills in a command's variables before it reaches a terminal or a batch task.
//!
//! A body is the single source of truth for its variables (`{{name}}`,
//! `{{name:default}}`): nothing about them is stored, so the form is built from the body
//! each time it is used. A body without variables never sees the form and is offered to
//! the terminal exactly as before. The filled-in text goes through the same path as any
//! other command: the pane's own confirmation for a multi-line or risky body, and the
//! broadcast group when the pane broadcasts (R1).

use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{
    Context, Div, Entity, FocusHandle, KeyDownEvent, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use shellune_core::{SnippetId, SnippetSendMode, TemplateVariable};

use super::ShelluneView;
use super::proxy_form::StopKey;
use super::shell::{ModalBehaviour, ModalContent, Tool};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::Icon;
use crate::app::snippets::{
    filled_values, render_template, template_preview, template_variables, value_missing,
};
use crate::app::terminal::monospace_family;
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// The widest the chooser is drawn, in logical pixels before zoom.
const PICKER_WIDTH: f32 = 584.0;

/// The widest the fill-in form is drawn.
const FILL_WIDTH: f32 = 620.0;

/// The tallest the chooser's list grows before it scrolls.
const PICKER_LIST_MAX_HEIGHT: f32 = 324.0;
const PICKER_RESERVED_HEIGHT: f32 = 212.0;
pub(super) const COMMAND_ROW_HEIGHT: f32 = 54.0;
const PREVIEW_LINE_HEIGHT: f32 = 20.0;

/// The tallest the preview of the filled-in command grows before it scrolls.
const PREVIEW_MAX_HEIGHT: f32 = 140.0;

/// The same chooser serves a terminal and an individual batch step.
pub(crate) struct SnippetPicker {
    /// The search field, which holds the keyboard while the chooser is open.
    search: Entity<TextField>,
    /// What the search field holds.
    query: String,
    /// The row the keyboard is on, among the rows that match.
    cursor: usize,
    scroll: UniformListScrollHandle,
    destination: PickerDestination,
}

/// The target is captured when search opens. A different draft may reuse
/// the same step index, so check the text field identity as well.
#[derive(Clone, Copy)]
enum PickerDestination {
    Terminal(Option<shellune_core::SessionId>),
    Step { index: usize, field: gpui::EntityId },
}

/// Where a filled-in command goes (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FillTarget {
    /// The terminal on screen, submitted when `execute` is set.
    Terminal { execute: bool },
    /// One step of the open batch editor, after what the step already holds.
    BatchStep(usize),
    /// Create a new draft without first targeting a terminal.
    BatchDraft,
}

/// The form that fills in the variables of one command before it is used (R2).
pub(crate) struct SnippetFill {
    /// The command being used.
    #[cfg_attr(not(test), allow(dead_code))]
    id: SnippetId,
    /// Its name, for the title.
    name: String,
    /// Its body as it was when the form opened.
    body: String,
    /// Segmented send mode carried from the saved snippet (R6).
    send_mode: SnippetSendMode,
    /// Inter-line delay in ms carried from the saved snippet (R6).
    line_delay_ms: u32,
    /// Where the filled-in command goes.
    target: FillTarget,
    session: Option<shellune_core::SessionId>,
    step: Option<Entity<TextField>>,
    /// The variables, once each, in the order they first appear.
    variables: Vec<TemplateVariable>,
    /// One field per variable, prefilled with its default.
    fields: Vec<Entity<TextField>>,
    /// The variable the last attempt found empty, named under the fields.
    missing: Option<usize>,
    /// The field that takes the keyboard on the next draw.
    focus_pending: Option<usize>,
    /// The keyboard stop of "Run on multiple hosts…", the last stop of the Tab ring, so
    /// a batch task is reached without a pointer.
    batch_focus: FocusHandle,
}

impl SnippetFill {
    /// The values typed into the fields, by variable name.
    fn values(&self, cx: &gpui::App) -> HashMap<String, String> {
        self.variables
            .iter()
            .zip(self.fields.iter())
            .map(|(variable, field)| (variable.name.clone(), field.read(cx).text().to_owned()))
            .collect()
    }

    /// The values the command is filled in with: a field left empty stands for its
    /// variable's default, and a variable with neither is left out.
    fn filled(&self, cx: &gpui::App) -> HashMap<String, String> {
        filled_values(&self.variables, &self.values(cx))
    }

    /// The first field whose variable is still without a value: empty, and with no
    /// default to fall back to (R2).
    fn first_missing(&self, cx: &gpui::App) -> Option<usize> {
        self.variables
            .iter()
            .zip(self.fields.iter())
            .position(|(variable, field)| value_missing(variable, field.read(cx).text()))
    }

    /// Whether the batch button is offered: only a command bound for a terminal can
    /// become a new batch task.
    fn offers_batch(&self) -> bool {
        matches!(self.target, FillTarget::Terminal { .. })
    }

    /// The Tab ring of the form: its fields, then the batch button when it is offered.
    fn tab_stops(&self) -> Vec<TabStop> {
        let mut stops: Vec<TabStop> = self.fields.iter().cloned().map(TabStop::Field).collect();
        if self.offers_batch() {
            stops.push(TabStop::Control(self.batch_focus.clone()));
        }
        stops
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Using a command
    // -----------------------------------------------------------------------

    /// Offers one saved command to the terminal on screen (R2, R6).
    ///
    /// A body with variables opens the fill-in form first; the filled-in text is then
    /// offered like any other command. A body without them is offered at once, exactly
    /// as before variables existed.
    pub(crate) fn use_snippet(&mut self, id: SnippetId, execute: bool, cx: &mut Context<Self>) {
        if self.tool == Some(Tool::Snippets) && self.snippet_panel.session != self.active {
            self.toast(
                Tone::Warning,
                copy::snippet_vars_for(self.workspace.locale()).target_changed,
                None,
                cx,
            );
            return;
        }
        let Some(snippet) = self.snippets.get(id).cloned() else {
            self.toast(
                Tone::Danger,
                copy::ux().snippet_problem_unknown.to_owned(),
                None,
                cx,
            );
            return;
        };
        let variables = template_variables(snippet.body());
        if variables.is_empty() {
            self.offer_snippet_text_with_options(
                snippet.body().to_owned(),
                execute,
                snippet.send_mode(),
                snippet.line_delay_ms(),
                cx,
            );
            return;
        }
        self.open_snippet_fill(
            id,
            snippet.name().to_owned(),
            snippet.body().to_owned(),
            snippet.send_mode(),
            snippet.line_delay_ms(),
            variables,
            FillTarget::Terminal { execute },
            cx,
        );
    }

    /// Start with a command without starting a connection, even if there is
    /// no terminal. A template follows exactly the same fill rules as a step.
    pub(super) fn draft_batch_from_command(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        if self.batch_busy_for_command(cx) {
            return;
        }
        let Some(command) = self.snippets.get(id).cloned() else {
            return;
        };
        let variables = command.variables();
        if variables.is_empty() {
            self.open_snippet_text_as_batch(command.body(), cx);
        } else {
            self.open_snippet_fill(
                id,
                command.name().to_owned(),
                command.body().to_owned(),
                command.send_mode(),
                command.line_delay_ms(),
                variables,
                FillTarget::BatchDraft,
                cx,
            );
        }
    }

    fn batch_busy_for_command(&mut self, cx: &mut Context<Self>) -> bool {
        if self.batch.active_run().is_some() {
            let strings = copy::snippet_vars_for(self.workspace.locale());
            self.toast(Tone::Warning, strings.batch_busy, None, cx);
            return true;
        }
        false
    }

    /// Adds one saved command to step `step_index` of the open batch editor (R2).
    ///
    /// It is the same command a terminal would get: a body with variables is filled in
    /// first, so no `{{name}}` reaches the hosts as typed; a body without them goes in
    /// exactly as before.
    pub(super) fn use_snippet_in_batch_step(
        &mut self,
        step_index: usize,
        id: SnippetId,
        cx: &mut Context<Self>,
    ) {
        let Some(snippet) = self.snippets.get(id).cloned() else {
            return;
        };
        let variables = template_variables(snippet.body());
        if variables.is_empty() {
            self.insert_snippet_into_batch_step(step_index, snippet.body(), cx);
            return;
        }
        self.open_snippet_fill(
            id,
            snippet.name().to_owned(),
            snippet.body().to_owned(),
            snippet.send_mode(),
            snippet.line_delay_ms(),
            variables,
            FillTarget::BatchStep(step_index),
            cx,
        );
    }

    /// Opens the fill-in form for a command with variables (R2).
    #[allow(clippy::too_many_arguments)]
    fn open_snippet_fill(
        &mut self,
        id: SnippetId,
        name: String,
        body: String,
        send_mode: SnippetSendMode,
        line_delay_ms: u32,
        variables: Vec<TemplateVariable>,
        target: FillTarget,
        cx: &mut Context<Self>,
    ) {
        // The form takes the manager's place: the command was chosen, and the dialog it
        // was chosen in has done its work.
        if self.tool == Some(Tool::Snippets) {
            self.tool = None;
            self.remember_tool_focus_pending = false;
            self.snippet_panel.keep();
            self.snippet_panel.end_edit();
        }
        self.snippet_picker = None;
        let fields: Vec<Entity<TextField>> = variables
            .iter()
            .map(|variable| {
                let default = variable.default.clone().unwrap_or_default();
                let placeholder = variable.name.clone();
                cx.new(move |cx| TextField::with_text(placeholder, default, cx))
            })
            .collect();
        // Tab walks the fields and then the batch button, which answers its own Tab with
        // the same ring (see `snippet_fill_batch_key`).
        let ring_view = cx.entity().downgrade();
        TextField::wire_dynamic_tab_stops(
            &fields,
            move |app| {
                ring_view
                    .upgrade()
                    .and_then(|view| {
                        view.read(app)
                            .snippet_fill
                            .as_ref()
                            .map(SnippetFill::tab_stops)
                    })
                    .unwrap_or_default()
            },
            cx,
        );
        let count = fields.len();
        for (index, field) in fields.iter().enumerate() {
            let next = (index + 1 < count).then(|| fields[index + 1].downgrade());
            let view = cx.entity().downgrade();
            field.update(cx, |field, _cx| {
                field.on_submit(move |_text, window, app| {
                    if let Some(next) = next.as_ref().and_then(gpui::WeakEntity::upgrade) {
                        let handle = next.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return false;
                    }
                    // The field is still being updated while it reports the key, so the
                    // form reads the fields once that is over.
                    let view = view.clone();
                    app.defer(move |app| {
                        let _ = view.update(app, |view, cx| view.confirm_snippet_fill(cx));
                    });
                    false
                });
            });
            cx.observe(field, |view, field, cx| {
                // A value typed into the field that was found missing answers it: the
                // mark and the note go with it. (Only a field without a default is ever
                // found missing, so an empty one still is.)
                if field.read(cx).text().is_empty() {
                    cx.notify();
                    return;
                }
                field.update(cx, |field, cx| field.set_invalid(false, cx));
                if let Some(fill) = view.snippet_fill.as_mut()
                    && fill
                        .missing
                        .is_some_and(|index| fill.fields.get(index) == Some(&field))
                {
                    fill.missing = None;
                }
                cx.notify();
            })
            .detach();
        }
        let mut fill = SnippetFill {
            id,
            name,
            body,
            send_mode,
            line_delay_ms,
            target,
            session: self.active,
            step: match target {
                FillTarget::BatchStep(i) => self.batch.steps().get(i).cloned(),
                FillTarget::Terminal { .. } | FillTarget::BatchDraft => None,
            },
            variables,
            fields,
            missing: None,
            focus_pending: None,
            batch_focus: cx.focus_handle(),
        };
        // The keyboard starts at the first value still to be given, so a command whose
        // every variable has a default can be sent at once and one that has none starts
        // where typing is needed.
        fill.focus_pending = Some(fill.first_missing(cx).unwrap_or(0));
        self.snippet_fill = Some(fill);
        cx.notify();
    }

    /// Sends the filled-in command to the terminal, or points at the value still
    /// missing (R2).
    pub(super) fn confirm_snippet_fill(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.filled_snippet_text(cx) else {
            return;
        };
        if self
            .snippet_fill
            .as_ref()
            .is_some_and(|f| f.target == FillTarget::BatchDraft)
            && self.batch_busy_for_command(cx)
        {
            return;
        }
        let Some(fill) = self.snippet_fill.take() else {
            return;
        };
        let changed = match fill.target {
            FillTarget::BatchDraft => false,
            FillTarget::Terminal { .. } => self.active != fill.session,
            FillTarget::BatchStep(i) => {
                !self.batch.view().is_editor()
                    || fill.step.is_none()
                    || self.batch.steps().get(i) != fill.step.as_ref()
            }
        };
        if changed {
            self.toast(
                Tone::Warning,
                copy::snippet_vars_for(self.workspace.locale()).target_changed,
                None,
                cx,
            );
            cx.notify();
            return;
        }
        match fill.target {
            FillTarget::Terminal { execute } => {
                if self.shows_terminal(self.workspace.destination()) {
                    self.pane_focus_pending = self.active;
                }
                self.offer_snippet_text_with_options(
                    text,
                    execute,
                    fill.send_mode,
                    fill.line_delay_ms,
                    cx,
                );
            }
            FillTarget::BatchDraft => self.open_snippet_text_as_batch(&text, cx),
            FillTarget::BatchStep(step_index) => {
                self.insert_snippet_into_batch_step(step_index, &text, cx);
                self.focus_batch_step(step_index, cx);
            }
        }
        cx.notify();
    }

    /// Gives the keyboard back to one step of the batch editor on the next draw.
    fn focus_batch_step(&mut self, step_index: usize, cx: &gpui::App) {
        if let Some(field) = self.batch.steps().get(step_index) {
            self.snippet_focus_pending = Some(field.read(cx).focus_handle().clone());
        }
    }

    /// The filled-in text, or `None` after marking the first empty field and giving it
    /// the keyboard.
    fn filled_snippet_text(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let fill = self.snippet_fill.as_mut()?;
        if let Some(index) = fill.first_missing(cx) {
            if let Some(field) = fill.fields.get(index).cloned() {
                field.update(cx, |field, cx| field.set_invalid(true, cx));
            }
            fill.missing = Some(index);
            fill.focus_pending = Some(index);
            cx.notify();
            return None;
        }
        let values = fill.values(cx);
        match render_template(&fill.body, &values) {
            Ok(text) => Some(text),
            Err(_) => {
                // Every variable has a value or a default, so this cannot be a missing
                // one; a body that changed under the form is read again by its next
                // opening.
                fill.missing = Some(0);
                fill.focus_pending = Some(0);
                cx.notify();
                None
            }
        }
    }

    /// Opens a batch task whose step is the filled-in command (R2).
    ///
    /// The hosts are chosen in the batch editor, which confirms before anything runs,
    /// like every batch task.
    pub(super) fn snippet_fill_to_batch(&mut self, cx: &mut Context<Self>) {
        if !self
            .snippet_fill
            .as_ref()
            .is_some_and(SnippetFill::offers_batch)
        {
            return;
        }
        let Some(text) = self.filled_snippet_text(cx) else {
            return;
        };
        if self.batch_busy_for_command(cx) {
            return;
        }
        self.snippet_fill = None;
        self.open_snippet_text_as_batch(&text, cx);
    }

    /// Opens the batch editor with `text` as its one step, unless a run is going.
    pub(super) fn open_snippet_text_as_batch(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.batch_busy_for_command(cx) {
            return;
        }
        self.open_batch_tool(cx);
        if !self.batch.view().is_editor() {
            // A finished run was put back on screen; the command needs the editor.
            self.open_batch_preview(cx);
        }
        let command = super::batch::command_for_step(text);
        if let Some(field) = self.batch.steps().first().cloned() {
            field.update(cx, |field, cx| field.set_text(command, cx));
        }
        cx.notify();
    }

    /// Closes the fill-in form without using the command. The keyboard goes back to
    /// where the command was chosen for: the terminal, or the batch step.
    pub(super) fn close_snippet_fill(&mut self, cx: &mut Context<Self>) {
        let Some(fill) = self.snippet_fill.take() else {
            return;
        };
        match fill.target {
            FillTarget::Terminal { .. } => {
                if self.shows_terminal(self.workspace.destination()) {
                    self.pane_focus_pending = self.active;
                }
            }
            FillTarget::BatchDraft => {
                self.open_tool(Tool::Snippets, cx);
                self.snippet_focus_pending = Some(self.preferred_snippet_list_focus(cx));
            }
            FillTarget::BatchStep(step_index) => self.focus_batch_step(step_index, cx),
        }
        cx.notify();
    }

    /// A key on the batch button: Enter or Space presses it, Tab and Shift+Tab go on
    /// round the form. The arrows have nothing to point at here.
    fn snippet_fill_batch_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        match key {
            StopKey::Choose => {
                cx.stop_propagation();
                self.snippet_fill_to_batch(cx);
            }
            StopKey::Tab { back } => {
                cx.stop_propagation();
                let Some(fill) = self.snippet_fill.as_ref() else {
                    return;
                };
                let stops = fill.tab_stops();
                let handle = fill.batch_focus.clone();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                    TabStop::step(&stops, index, back, window, cx);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// Whether the fill-in form is open.
    pub(super) fn snippet_fill_open(&self) -> bool {
        self.snippet_fill.is_some()
    }

    /// Gives the keyboard to the field the form asked for, once it is drawn.
    pub(super) fn settle_snippet_fill_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(fill) = self.snippet_fill.as_mut() else {
            return;
        };
        let Some(index) = fill.focus_pending.take() else {
            return;
        };
        if let Some(field) = fill.fields.get(index) {
            let handle = field.read(cx).focus_handle().clone();
            if !handle.is_focused(window) {
                window.focus(&handle);
            }
        }
    }

    /// Whether `handle` is a field of the fill-in form or the chooser's search.
    pub(super) fn snippet_use_owns_focus(
        &self,
        handle: &gpui::FocusHandle,
        cx: &gpui::App,
    ) -> bool {
        self.snippet_fill.as_ref().is_some_and(|fill| {
            &fill.batch_focus == handle
                || fill
                    .fields
                    .iter()
                    .any(|field| field.read(cx).focus_handle() == handle)
        }) || self
            .snippet_picker
            .as_ref()
            .is_some_and(|picker| picker.search.read(cx).focus_handle() == handle)
    }

    /// The field that should hold the keyboard while the form or the chooser is open.
    pub(super) fn snippet_use_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        if let Some(fill) = self.snippet_fill.as_ref() {
            let index = fill.missing.unwrap_or(0);
            return fill
                .fields
                .get(index)
                .or_else(|| fill.fields.first())
                .map(|field| field.read(cx).focus_handle().clone());
        }
        self.snippet_picker
            .as_ref()
            .map(|picker| picker.search.read(cx).focus_handle().clone())
    }

    /// The fill-in form (R2): one field per variable, the text that will be sent, and
    /// what to do with it.
    pub(super) fn snippet_fill_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let fill = self.snippet_fill.as_ref()?;
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let title = copy::fill(
            if fill.target == (FillTarget::Terminal { execute: true }) {
                strings.fill_title_run
            } else {
                strings.fill_title_insert
            },
            &[("name", &fill.name)],
        );
        let hint = match fill.target {
            FillTarget::Terminal { .. } => {
                format!("{}  ·  {}", self.command_destination(cx), strings.fill_hint)
            }
            FillTarget::BatchDraft => strings.fill_batch_hint.to_owned(),
            FillTarget::BatchStep(index) => format!(
                "{}  ·  {}",
                copy::fill(
                    strings.step_destination,
                    &[("count", &(index + 1).to_string())]
                ),
                strings.fill_hint_step
            ),
        };
        let (header, subtitle) = self.modal_header(
            Some(Icon::Terminal),
            title,
            Some(hint),
            "snippet.fill.close",
            cx,
            |this, cx| this.close_snippet_fill(cx),
        );
        // A field left empty stands for its default in the preview too, so what is
        // shown is what is sent.
        let given = fill.filled(cx);
        let complete = fill.first_missing(cx).is_none();

        let mut fields = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "snippet.fill.fields".to_owned());
        for (index, (variable, field)) in fill.variables.iter().zip(fill.fields.iter()).enumerate()
        {
            let mut column = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(
                    components::field_row(variable.name.clone(), metrics).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(metrics.control_height())
                            .debug_selector(move || format!("snippet.fill.field.{index}"))
                            .child(field.clone()),
                    ),
                );
            if let Some(default) = variable.default.as_ref() {
                column = column.child(
                    components::form_hint(
                        copy::fill(strings.fill_default, &[("value", default)]),
                        metrics,
                    )
                    .debug_selector(move || format!("snippet.fill.default.{index}")),
                );
            }
            fields = fields.child(column);
        }

        let preview = template_preview(&fill.body, &given);
        let preview = match fill.target {
            FillTarget::Terminal { .. } => {
                crate::app::snippets::body_for_terminal(&preview).to_owned()
            }
            FillTarget::BatchDraft | FillTarget::BatchStep(_) => {
                super::batch::command_for_step(&preview)
            }
        };
        let mut preview_box = div()
            .id("snippet.fill.preview")
            .debug_selector(|| "snippet.fill.preview".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(PREVIEW_MAX_HEIGHT))
            .overflow_scroll()
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .font_family(monospace_family())
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY));
        for line in preview.split('\n') {
            preview_box = preview_box.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .min_h(metrics.scale(PREVIEW_LINE_HEIGHT))
                    .whitespace_normal()
                    .child(SharedString::from(line.trim_end_matches('\r').to_owned())),
            );
        }

        let missing_line = fill.missing.and_then(|index| {
            let name = fill.variables.get(index)?.name.clone();
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "snippet.fill.missing".to_owned())
                    .child(SharedString::from(copy::fill(
                        strings.fill_missing,
                        &[("name", &name)],
                    ))),
            )
        });

        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::LOOSE))
            .gap(metrics.scale(spacing::SNUG))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let modifiers = &event.keystroke.modifiers;
                if event.keystroke.key == "enter"
                    && modifiers.number_of_modifiers() == 1
                    && modifiers.secondary()
                {
                    cx.stop_propagation();
                    this.confirm_snippet_fill(cx);
                }
            }))
            .child(fields)
            .children(missing_line)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(components::section_label(strings.fill_preview, metrics))
                    .child(preview_box),
            )
            .into_any_element();

        let confirm_label = match fill.target {
            FillTarget::Terminal { execute: true } => strings.fill_run,
            FillTarget::Terminal { execute: false } => strings.fill_insert,
            FillTarget::BatchDraft => strings.fill_batch,
            FillTarget::BatchStep(_) => strings.fill_to_step,
        };
        let state = if complete {
            components::ControlState::Resting
        } else {
            components::ControlState::Disabled
        };
        // A press on the button while a value is missing does not send: it takes the
        // keyboard to that field and names it, so the reason it is unavailable is where
        // the user is looking.
        let confirm =
            components::compact_button_with_state(confirm_label, Variant::Primary, state, metrics)
                .id("snippet.fill.confirm")
                .debug_selector(|| "snippet.fill.confirm".to_owned())
                .when(!complete, |button| {
                    button.child(
                        div().debug_selector(|| "snippet.fill.confirm.unavailable".to_owned()),
                    )
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.confirm_snippet_fill(cx);
                }));
        // The batch button is the last keyboard stop of the form; with the keyboard on
        // it, it is drawn focused even while a value is still missing, so it is clear
        // where Enter goes (pressing it then names the missing value).
        let batch = fill.offers_batch().then(|| {
            let keyed = fill.batch_focus.is_focused(window);
            let batch_state = if keyed {
                components::ControlState::Focused
            } else {
                state
            };
            components::compact_button_with_state(
                strings.fill_batch,
                Variant::Secondary,
                batch_state,
                metrics,
            )
            .id("snippet.fill.batch")
            .debug_selector(|| "snippet.fill.batch".to_owned())
            .track_focus(&fill.batch_focus)
            .when(keyed, |button| {
                button
                    .border_2()
                    .border_color(theme::swatch(palette::FOCUS_RING))
            })
            .tooltip(components::tooltip(strings.fill_batch_hint))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.snippet_fill_batch_key(event, window, cx);
            }))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.snippet_fill_to_batch(cx);
            }))
        });
        let footer = components::modal_footer(metrics)
            .child(self.text_button(
                SharedString::from("snippet.fill.cancel"),
                strings.fill_cancel,
                Variant::Ghost,
                cx,
                |this, cx| this.close_snippet_fill(cx),
            ))
            .children(batch)
            .child(confirm);
        Some(self.modal_with(
            window,
            "snippet.fill",
            FILL_WIDTH,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour::default(),
        ))
    }

    // -----------------------------------------------------------------------
    // The chooser on a terminal's bar
    // -----------------------------------------------------------------------

    /// Opens the chooser for the terminal of session `id`, which becomes the active
    /// pane, so what is chosen is typed where the button was pressed (R2).
    pub(super) fn open_snippet_picker_for(
        &mut self,
        id: shellune_core::SessionId,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.layout_mut().focus_session(id) {
            self.active = Some(id);
            self.stop_inactive_line_senders(cx);
        }
        self.open_snippet_picker(cx);
    }

    /// Opens the searchable chooser of shortcut commands over the terminal on screen
    /// (R2). The search field takes the keyboard.
    pub(crate) fn open_snippet_picker(&mut self, cx: &mut Context<Self>) {
        self.open_command_picker(PickerDestination::Terminal(self.active), cx);
    }

    pub(super) fn open_batch_command_picker(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(field) = self.batch.steps().get(index) {
            self.open_command_picker(
                PickerDestination::Step {
                    index,
                    field: field.entity_id(),
                },
                cx,
            );
        }
    }

    fn open_command_picker(&mut self, destination: PickerDestination, cx: &mut Context<Self>) {
        self.session_more = None;
        self.session_menu = None;
        self.tab_menu = None;
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let search = cx.new(|cx| {
            let mut field = TextField::new(strings.picker_search, cx);
            field.set_clearable(true, cx);
            // `components::search_field` draws the frame and the magnifier; a boxed
            // field inside it drew two of each (R8).
            field.set_bare(true, cx);
            field
        });
        cx.observe(&search, |view, field, cx| {
            let query = field.read(cx).text().to_owned();
            if let Some(picker) = view.snippet_picker.as_mut()
                && picker.query != query
            {
                picker.query = query;
                picker.cursor = 0;
                picker.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
        .detach();
        self.snippet_focus_pending = Some(search.read(cx).focus_handle().clone());
        self.snippet_picker = Some(SnippetPicker {
            search,
            query: String::new(),
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            destination,
        });
        cx.notify();
    }

    /// Return focus to the control that opened search.
    pub(super) fn close_snippet_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(picker) = self.snippet_picker.take() {
            match picker.destination {
                PickerDestination::Step { index, .. } => self.focus_batch_step(index, cx),
                PickerDestination::Terminal(_)
                    if self.shows_terminal(self.workspace.destination()) =>
                {
                    self.pane_focus_pending = self.active;
                }
                _ => {}
            }
            cx.notify();
        }
    }

    /// Whether the chooser is open.
    pub(super) fn snippet_picker_open(&self) -> bool {
        self.snippet_picker.is_some()
    }

    /// The same ranking is used in the library and the batch editor.
    fn snippet_picker_matches(&self) -> Vec<SnippetId> {
        let query = self
            .snippet_picker
            .as_ref()
            .map_or("", |picker| picker.query.as_str());
        self.snippets
            .search_indices(query)
            .into_iter()
            .map(|i| self.snippets.snippets()[i].id())
            .collect()
    }

    /// Uses one command from the chooser, which closes it.
    fn pick_snippet(&mut self, id: SnippetId, execute: bool, cx: &mut Context<Self>) {
        let Some(picker) = self.snippet_picker.as_ref() else {
            return;
        };
        let destination = picker.destination;
        self.close_snippet_picker(cx);
        match destination {
            PickerDestination::Terminal(session) if self.active == session => {
                self.use_snippet(id, execute, cx);
            }
            PickerDestination::Step { index, field }
                if self.batch.view().is_editor()
                    && self
                        .batch
                        .steps()
                        .get(index)
                        .is_some_and(|step| step.entity_id() == field) =>
            {
                // Even the terminal run shortcut can only update this draft.
                self.use_snippet_in_batch_step(index, id, cx);
            }
            _ => {
                self.toast(
                    Tone::Warning,
                    copy::snippet_vars_for(self.workspace.locale()).target_changed,
                    None,
                    cx,
                );
            }
        };
    }

    /// The keys of the chooser: the arrows walk the rows, Enter fills the command in,
    /// Cmd/Ctrl+Enter runs it, Escape closes. Typing goes to the search field.
    fn snippet_picker_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(cursor) = self.snippet_picker.as_ref().map(|picker| picker.cursor) else {
            return;
        };
        let modifiers = &event.keystroke.modifiers;
        let plain = !modifiers.modified();
        let secondary = modifiers.number_of_modifiers() == 1 && modifiers.secondary();
        let matches = self.snippet_picker_matches();
        let count = matches.len();
        let next = match event.keystroke.key.as_str() {
            "down" if plain => Some(crate::app::palette::step(cursor, 1, count)),
            "up" if plain => Some(crate::app::palette::step(cursor, -1, count)),
            "enter" if plain || secondary => {
                cx.stop_propagation();
                if let Some(id) = matches.get(cursor.min(count.saturating_sub(1))).copied() {
                    self.pick_snippet(id, secondary, cx);
                }
                return;
            }
            "escape" => {
                cx.stop_propagation();
                self.close_snippet_picker(cx);
                return;
            }
            _ => return,
        };
        if let (Some(next), Some(picker)) = (next, self.snippet_picker.as_mut()) {
            picker.cursor = next;
            picker.scroll.scroll_to_item(next, ScrollStrategy::Center);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The chooser (R2): a search field over the saved commands, one row each.
    pub(super) fn snippet_picker_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let picker = self.snippet_picker.as_ref()?;
        let metrics = self.metrics();
        let strings = copy::snippet_vars_for(self.workspace.locale());
        let platform = crate::app::nav::Platform::current();
        let run_key = crate::app::keymap::keystroke_label(
            &format!("{}-enter", platform.keystroke_modifier()),
            platform,
        );
        let step = match picker.destination {
            PickerDestination::Step { index, .. } => Some(index),
            PickerDestination::Terminal(_) => None,
        };
        let (header, subtitle) = self.modal_header(
            Some(if step.is_some() {
                Icon::Layers
            } else {
                Icon::Play
            }),
            step.map_or_else(
                || strings.picker_title.to_owned(),
                |i| {
                    format!(
                        "{}  ·  {}",
                        strings.picker_title,
                        copy::fill(strings.step_destination, &[("count", &(i + 1).to_string())])
                    )
                },
            ),
            None,
            "snippet.picker.close",
            cx,
            |this, cx| this.close_snippet_picker(cx),
        );
        let matches = self.snippet_picker_matches();
        let cursor = picker.cursor.min(matches.len().saturating_sub(1));
        let focused = picker.search.read(cx).focus_handle().is_focused(window);
        let search = div()
            .w_full()
            .min_w_0()
            .debug_selector(|| "snippet.picker.search".to_owned())
            .child(components::search_field(
                picker.search.clone().into_any_element(),
                None,
                None,
                if focused {
                    components::ControlState::Focused
                } else {
                    components::ControlState::Resting
                },
                metrics,
            ));
        let count = matches.len();
        let height = Self::command_list_height(
            metrics,
            self.snippets.snippets().len(),
            metrics.scale(PICKER_LIST_MAX_HEIGHT).min(
                (window.viewport_size().height - metrics.scale(PICKER_RESERVED_HEIGHT))
                    .max(metrics.scale(COMMAND_ROW_HEIGHT * 2.0)),
            ),
        );
        let list = if matches.is_empty() {
            let empty = if self.snippets.read_problem().is_some() {
                copy::ux().snippet_unreadable_title
            } else if self.snippets.snippets().is_empty() {
                strings.picker_empty
            } else {
                strings.picker_no_match
            };
            div()
                .h(height.max(metrics.scale(COMMAND_ROW_HEIGHT)))
                .py(metrics.scale(spacing::SNUG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "snippet.picker.empty".to_owned())
                .child(empty)
        } else {
            let list = uniform_list(
                "snippet.picker.list",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|index| {
                            let id = matches[index];
                            let snippet = this.snippets.get(id)?;
                            Some(
                                this.command_result(snippet, index, index == cursor, true)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.pick_snippet(id, false, cx)
                                    })),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(picker.scroll.clone())
            .h_full()
            .w_full()
            .debug_selector(|| "snippet.picker.list".to_owned());
            div()
                .relative()
                .w_full()
                .h(height)
                .flex_none()
                .child(list)
                .child(crate::app::scrollbar::for_list(
                    "snippet.picker.scrollbar",
                    &picker.scroll,
                ))
        };
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::LOOSE))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.snippet_picker_key(event, cx);
            }))
            .child(search)
            .child(list)
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(copy::fill(
                        if step.is_some() {
                            strings.picker_step_hint
                        } else {
                            strings.picker_hint
                        },
                        &[("run_key", &run_key)],
                    ))),
            )
            .child(if step.is_some() {
                self.text_button(
                    "snippet.picker.cancel".into(),
                    strings.fill_cancel,
                    Variant::Ghost,
                    cx,
                    Self::close_snippet_picker,
                )
            } else {
                self.text_button(
                    SharedString::from("snippet.picker.manage"),
                    strings.picker_manage,
                    Variant::Ghost,
                    cx,
                    |this, cx| {
                        let picker = this.snippet_picker.take();
                        this.open_snippets(false, cx);
                        if let Some(picker) = picker {
                            if let Some(search) = this.snippet_panel.search_field() {
                                search.update(cx, |field, cx| field.set_text(&picker.query, cx));
                            }
                            this.snippet_panel.set_query(picker.query);
                            let count = this.snippet_panel.results(&this.snippets).len();
                            this.snippet_panel.select(picker.cursor, count);
                            this.snippet_panel.scroll_to_selected();
                        }
                    },
                )
            });
        let dismiss = cx.listener(|this, _event, _window, cx| this.close_snippet_picker(cx));
        Some(self.modal_with(
            window,
            "snippet.picker",
            PICKER_WIDTH,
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
}

// ---------------------------------------------------------------------------
// Test hooks
// ---------------------------------------------------------------------------

#[cfg(test)]
impl ShelluneView {
    /// The variables the open fill-in form asks for, with what each field holds.
    pub fn snippet_fill_values_for_test(&self, cx: &gpui::App) -> Option<Vec<(String, String)>> {
        let fill = self.snippet_fill.as_ref()?;
        Some(
            fill.variables
                .iter()
                .zip(fill.fields.iter())
                .map(|(variable, field)| (variable.name.clone(), field.read(cx).text().to_owned()))
                .collect(),
        )
    }

    /// The field of the fill-in form that holds the keyboard, if one does.
    pub fn snippet_fill_focused_for_test(&self, window: &Window, cx: &gpui::App) -> Option<usize> {
        let fill = self.snippet_fill.as_ref()?;
        fill.fields
            .iter()
            .position(|field| field.read(cx).focus_handle().is_focused(window))
    }

    /// Whether the fill-in form's batch button holds the keyboard.
    pub fn snippet_fill_batch_focused_for_test(&self, window: &Window) -> bool {
        self.snippet_fill
            .as_ref()
            .is_some_and(|fill| fill.batch_focus.is_focused(window))
    }

    /// Whether the fill-in form offers to open a batch task.
    pub fn snippet_fill_offers_batch_for_test(&self) -> bool {
        self.snippet_fill
            .as_ref()
            .is_some_and(SnippetFill::offers_batch)
    }

    /// Whether the fill-in form's send button is offered as available.
    pub fn snippet_fill_complete_for_test(&self, cx: &gpui::App) -> bool {
        self.snippet_fill
            .as_ref()
            .is_some_and(|fill| fill.first_missing(cx).is_none())
    }

    /// The variable the fill-in form says is missing, if it says so.
    pub fn snippet_fill_missing_for_test(&self) -> Option<usize> {
        self.snippet_fill.as_ref().and_then(|fill| fill.missing)
    }

    /// The command the fill-in form is for.
    pub fn snippet_fill_id_for_test(&self) -> Option<SnippetId> {
        self.snippet_fill.as_ref().map(|fill| fill.id)
    }

    /// Whether the chooser is open.
    pub fn snippet_picker_open_for_test(&self) -> bool {
        self.snippet_picker.is_some()
    }

    /// The chooser's search field.
    pub fn snippet_picker_search_for_test(&self) -> Option<Entity<TextField>> {
        self.snippet_picker
            .as_ref()
            .map(|picker| picker.search.clone())
    }

    /// The names the chooser lists for what is typed.
    pub fn snippet_picker_names_for_test(&self) -> Vec<String> {
        self.snippet_picker_matches()
            .into_iter()
            .filter_map(|id| self.snippets.get(id).map(|s| s.name().to_owned()))
            .collect()
    }
}
