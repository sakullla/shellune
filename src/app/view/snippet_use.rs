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
    UniformListScrollHandle, Window, div, uniform_list,
};
use shellune_core::{SnippetId, SnippetSendMode, TemplateVariable};

use super::ShelluneView;
mod fill;
mod picker;
use super::shell::{ModalBehaviour, ModalContent, Tool};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::Icon;
use crate::app::snippets::{
    CommandTarget, filled_values, render_template, static_command, template_variables,
    value_missing,
};
use crate::app::text_area::TextArea;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, spacing};

pub(super) const COMMAND_ROW_HEIGHT: f32 = 54.0;

/// The same chooser serves a terminal and an individual batch step.
pub(crate) struct SnippetPicker {
    /// The search field, which holds the keyboard while the chooser is open.
    search: Entity<TextField>,
    /// The last committed input and its ranked indices. IME pre-edit text
    /// and ordinary repaints must never change the highlighted command.
    query: String,
    results: std::rc::Rc<[usize]>,
    /// The row the keyboard is on, among the rows that match.
    cursor: usize,
    scroll: UniformListScrollHandle,
    destination: PickerDestination,
}

/// The target is captured when search opens. A different draft may reuse
/// the same step index, so check the text field identity as well.
enum PickerDestination {
    Terminal(Option<CommandTarget>),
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
    terminal: Option<CommandTarget>,
    from_library: bool,
    picker: Option<SnippetPicker>,
    step: Option<Entity<TextArea>>,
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
    inputs_scroll: gpui::ScrollHandle,
    preview_scroll: gpui::ScrollHandle,
    visible_field: std::cell::Cell<Option<usize>>,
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
}

impl ShelluneView {
    /// Bind the form to what would receive input now, including each connected
    /// member of a broadcast. An ended source may still have live peers.
    pub(super) fn command_target(&self, cx: &gpui::App) -> Option<CommandTarget> {
        if !self.shows_terminal(self.workspace.destination()) {
            return None;
        }
        let pane = self.active_pane()?.read(cx);
        let source = pane.tag();
        let broadcast = if pane.is_broadcasting() {
            Some(
                self.broadcast_paste_targets(source.session, cx)
                    .unwrap_or_default(),
            )
        } else {
            None
        };
        Some(CommandTarget { source, broadcast })
    }

    pub(super) fn command_unavailable(
        &self,
        expected: Option<&CommandTarget>,
        cx: &gpui::App,
    ) -> Option<&'static str> {
        let ux = copy::ux_for(self.workspace.locale());
        let Some(expected) = expected else {
            return Some(ux.snippet_no_terminal);
        };
        let current = self.command_target(cx);
        if current.as_ref() != Some(expected) {
            return Some(copy::snippet_vars_for(self.workspace.locale()).target_changed);
        }
        let live = match &expected.broadcast {
            Some(destinations) => !destinations.is_empty(),
            None => self
                .active_pane()
                .is_some_and(|pane| pane.read(cx).state().accepts_input()),
        };
        (!live).then_some(ux.snippet_terminal_ended)
    }

    pub(super) fn command_destination(
        &self,
        target: Option<&CommandTarget>,
        cx: &gpui::App,
    ) -> String {
        if let Some(reason) = self.command_unavailable(target, cx) {
            return reason.to_owned();
        }
        let target = target.expect("a live command target");
        let strings = copy::snippet_vars_for(self.workspace.locale());
        if let Some(peers) = target.broadcast.as_ref() {
            let count = self
                .broadcast_group_of(target.source.session)
                .map(|group| self.broadcast_reach_number(group, cx))
                .unwrap_or_else(|| peers.len().to_string());
            return copy::fill(strings.broadcast_destination, &[("count", &count)]);
        }
        let name = self
            .workspace
            .session(target.source.session)
            .map(|session| self.target_of(session))
            .unwrap_or_default();
        format!("{}  ·  {name}", strings.destination)
    }

    // -----------------------------------------------------------------------
    // Using a command
    // -----------------------------------------------------------------------

    /// Offers one saved command to the terminal on screen (R2, R6).
    ///
    /// A body with variables opens the fill-in form first; the filled-in text is then
    /// offered like any other command. A body without them is offered at once, exactly
    /// as before variables existed.
    pub(crate) fn use_snippet(&mut self, id: SnippetId, execute: bool, cx: &mut Context<Self>) {
        if self.tool == Some(Tool::Snippets)
            && let Some(reason) = self.command_unavailable(self.snippet_panel.target.as_ref(), cx)
        {
            self.toast(Tone::Warning, reason, None, cx);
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
                static_command(snippet.body()).into_owned(),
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
        let Some(command) = self.snippets.get(id).cloned() else {
            return;
        };
        let variables = command.variables();
        if variables.is_empty() {
            self.open_snippet_text_as_batch(&static_command(command.body()), cx);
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
            self.insert_snippet_into_batch_step(step_index, &static_command(snippet.body()), cx);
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
        let from_library = self.tool == Some(Tool::Snippets);
        if from_library {
            self.tool = None;
            self.remember_tool_focus_pending = false;
            self.snippet_panel.keep();
            self.snippet_panel.end_edit();
        }
        self.snippet_picker = None;
        let labels = copy::snippet_vars_for(self.workspace.locale());
        let fields: Vec<Entity<TextField>> = variables
            .iter()
            .map(|variable| {
                let default = variable.default.clone().unwrap_or_default();
                let placeholder = variable
                    .default
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(labels.fill_value)
                    .to_owned();
                cx.new(move |cx| TextField::with_text(placeholder, default, cx))
            })
            .collect();
        for field in &fields {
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
            terminal: self.command_target(cx),
            from_library,
            picker: None,
            step: match target {
                FillTarget::BatchStep(i) => self.batch.steps().get(i).cloned(),
                FillTarget::Terminal { .. } | FillTarget::BatchDraft => None,
            },
            variables,
            fields,
            missing: None,
            focus_pending: None,
            batch_focus: cx.focus_handle(),
            inputs_scroll: gpui::ScrollHandle::new(),
            preview_scroll: gpui::ScrollHandle::new(),
            visible_field: std::cell::Cell::default(),
        };
        // The keyboard starts at the first value still to be given, so a command whose
        // every variable has a default can be sent at once and one that has none starts
        // where typing is needed.
        fill.focus_pending = Some(fill.first_missing(cx).unwrap_or(0));
        self.snippet_fill = Some(fill);
        cx.notify();
    }

    fn command_fill_issue(&self, fill: &SnippetFill, cx: &gpui::App) -> Option<&'static str> {
        match fill.target {
            FillTarget::BatchDraft => None,
            FillTarget::Terminal { .. } => self.command_unavailable(fill.terminal.as_ref(), cx),
            FillTarget::BatchStep(i) => (!self.batch.view().is_editor()
                || fill.step.is_none()
                || self.batch.steps().get(i) != fill.step.as_ref())
            .then_some(copy::snippet_vars_for(self.workspace.locale()).target_changed),
        }
    }

    /// Sends the filled-in command to the terminal, or points at the value still
    /// missing (R2).
    pub(super) fn confirm_snippet_fill(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.filled_snippet_text(cx) else {
            return;
        };
        let Some(fill) = self.snippet_fill.as_ref() else {
            return;
        };
        let problem = self.command_fill_issue(fill, cx);
        if let Some(reason) = problem {
            self.toast(Tone::Warning, reason, None, cx);
            return;
        }
        let Some(fill) = self.snippet_fill.take() else {
            return;
        };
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
            Ok(text) if text.trim().is_empty() => {
                fill.focus_pending = Some(0);
                self.toast(
                    Tone::Warning,
                    copy::snippet_vars_for(self.workspace.locale()).fill_empty,
                    None,
                    cx,
                );
                cx.notify();
                None
            }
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
        self.snippet_fill = None;
        self.open_snippet_text_as_batch(&text, cx);
    }

    /// Opens the batch editor with `text` as its one step, preserving multi-line scripts
    /// verbatim (and allowing queuing even while another run is active, R8).
    pub(crate) fn open_snippet_text_as_batch(&mut self, text: &str, cx: &mut Context<Self>) {
        self.open_batch_tool(cx);
        if !self.batch.view().is_editor() {
            // Switch to the editor without interrupting any active run; user can Queue run.
            self.open_batch_preview(cx);
        }
        let command = super::batch::command_for_step(text);
        if let Some(field) = self.batch.steps().first().cloned() {
            field.update(cx, |field, cx| field.replace_all(&command, cx));
        }
        cx.notify();
    }

    /// Closes the fill-in form without using the command. The keyboard goes back to
    /// where the command was chosen for: the terminal, or the batch step.
    pub(super) fn close_snippet_fill(&mut self, cx: &mut Context<Self>) {
        let Some(fill) = self.snippet_fill.take() else {
            return;
        };
        if let Some(picker) = fill.picker {
            self.snippet_focus_pending = Some(picker.search.read(cx).focus_handle().clone());
            self.snippet_picker = Some(picker);
        } else if fill.from_library {
            self.tool = Some(Tool::Snippets);
            self.snippet_focus_pending = Some(self.preferred_snippet_list_focus(cx));
            self.snippet_panel.scroll_to_selected();
        } else {
            match fill.target {
                FillTarget::Terminal { .. } | FillTarget::BatchDraft => {
                    if self.shows_terminal(self.workspace.destination()) {
                        self.pane_focus_pending = self.active;
                    }
                }
                FillTarget::BatchStep(step_index) => self.focus_batch_step(step_index, cx),
            }
        }
        cx.notify();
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
            fill.inputs_scroll.scroll_to_item(index);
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
        self.open_command_picker(PickerDestination::Terminal(self.command_target(cx)), cx);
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
            if let Some(picker) = view.snippet_picker.as_mut()
                && picker.search == field
                && !field.read(cx).is_composing()
                && picker.query != field.read(cx).text()
            {
                picker.update_query(&view.snippets, cx);
                cx.notify();
            }
        })
        .detach();
        self.snippet_focus_pending = Some(search.read(cx).focus_handle().clone());
        self.snippet_picker = Some(SnippetPicker {
            search,
            query: String::new(),
            results: self.snippets.search_indices("").into(),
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

    #[cfg(any(test, feature = "ui-capture"))]
    pub(crate) fn snippet_picker_search(&self) -> Option<Entity<TextField>> {
        self.snippet_picker
            .as_ref()
            .map(|picker| picker.search.clone())
    }

    /// Whether the chooser is open.
    pub(super) fn snippet_picker_open(&self) -> bool {
        self.snippet_picker.is_some()
    }

    /// Uses one command from the chooser, which closes it.
    fn pick_snippet(&mut self, id: SnippetId, execute: bool, cx: &mut Context<Self>) {
        let Some(picker) = self.snippet_picker.as_ref() else {
            return;
        };
        if let PickerDestination::Terminal(expected) = &picker.destination
            && let Some(reason) = self.command_unavailable(expected.as_ref(), cx)
        {
            self.toast(Tone::Warning, reason, None, cx);
            return;
        }
        let picker = self.snippet_picker.take().expect("checked picker");
        match picker.destination {
            PickerDestination::Terminal(_) => {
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
        if let Some(fill) = self.snippet_fill.as_mut() {
            // The batch form is already an editor. Cancelling should put the
            // caret back in its step, with no second chooser over the draft.
            if matches!(picker.destination, PickerDestination::Terminal(_)) {
                fill.picker = Some(picker);
            }
        } else {
            match picker.destination {
                PickerDestination::Terminal(_) => self.pane_focus_pending = self.active,
                PickerDestination::Step { index, .. } => self.focus_batch_step(index, cx),
            }
        }
        cx.notify();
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

    /// The variable the fill-in form says is missing, if it says so.
    pub fn snippet_fill_missing_for_test(&self) -> Option<usize> {
        self.snippet_fill.as_ref().and_then(|fill| fill.missing)
    }

    /// The command the fill-in form is for.
    pub fn snippet_fill_id_for_test(&self) -> Option<SnippetId> {
        self.snippet_fill.as_ref().map(|fill| fill.id)
    }

    pub fn reload_commands_for_test(&mut self, cx: &mut Context<Self>) {
        self.reload_command_library();
        cx.notify();
    }

    /// Whether the chooser is open.
    pub fn snippet_picker_open_for_test(&self) -> bool {
        self.snippet_picker.is_some()
    }

    /// The names the chooser lists for what is typed.
    pub fn snippet_picker_names_for_test(&self) -> Vec<String> {
        self.snippet_picker
            .iter()
            .flat_map(|picker| picker.results.iter())
            .map(|&index| self.snippets.snippets()[index].name().to_owned())
            .collect()
    }
}
