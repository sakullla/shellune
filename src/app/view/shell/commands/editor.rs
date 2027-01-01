//! A fresh draft per opening. Validate in the visual order of the form
//! and only mark the save complete after the library accepts the change.

use std::path::Path;

use super::*;
use crate::app::snippets::{self, CommandDraft, SnippetEditor};
use crate::app::text_area::{MarkdownFormat, TextArea};
use shellune_core::{SnippetProblem, SnippetSendMode};
use shellune_storage::SnippetExportFormat;

const BODY_HEIGHT: f32 = 134.;

fn copy_name(name: &str, suffix: &str) -> String {
    let keep = shellune_core::MAX_SNIPPET_NAME_CHARS.saturating_sub(suffix.chars().count());
    let name = name.chars().take(keep).collect::<String>();
    format!("{}{suffix}", name.trim_end())
}

impl ShelluneView {
    pub(in crate::app::view::shell) fn open_snippet_editor(
        &mut self,
        id: Option<SnippetId>,
        cx: &mut Context<Self>,
    ) {
        self.edit_command(id, false, cx);
    }

    pub(super) fn duplicate_command(&mut self, id: SnippetId, cx: &mut Context<Self>) {
        self.edit_command(Some(id), true, cx);
    }

    fn edit_command(&mut self, id: Option<SnippetId>, duplicate: bool, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let ux = copy::ux_for(locale);
        let labels = copy::snippet_vars_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let metrics = self.metrics();
        let original = id.and_then(|id| self.snippets.get(id).cloned());
        if id.is_some() && original.is_none() {
            self.toast(Tone::Warning, ux.snippet_problem_unknown, None, cx);
            return;
        }
        let mut initial = original
            .as_ref()
            .map(CommandDraft::from)
            .unwrap_or_default();
        if duplicate {
            initial.name = copy_name(&initial.name, labels.copy_suffix);
        }
        let name =
            cx.new(|cx| TextField::with_text(ux.snippet_name_placeholder, &initial.name, cx));
        let tags = cx.new(|cx| TextField::with_text(labels.tags_placeholder, &initial.tags, cx));
        let folder =
            cx.new(|cx| TextField::with_text(labels.folder_placeholder, &initial.folder, cx));
        let line_delay = cx.new(|cx| {
            TextField::with_text(ops.snippet_line_delay_placeholder, &initial.line_delay, cx)
        });
        let shortcut =
            cx.new(|cx| TextField::with_text(labels.shortcut_placeholder, &initial.shortcut, cx));
        let body = cx.new(|cx| {
            let mut area = TextArea::new(&initial.body, metrics.scale(BODY_HEIGHT), cx);
            area.set_placeholder(ux.snippet_body_placeholder, cx);
            area.set_monospace(true, cx);
            area.set_fills_height(true, cx);
            area.move_to_start();
            area
        });
        // The text area normalizes CRLF to one newline on input.
        initial.body = body.read(cx).text().to_owned();
        if duplicate {
            name.update(cx, |field, cx| field.select_all(cx));
        }
        for field in [&name, &tags, &folder, &line_delay, &shortcut] {
            cx.observe(field, |view, _, cx| view.command_editor_updated(cx))
                .detach();
        }
        cx.observe(&body, |view, _, cx| view.command_editor_updated(cx))
            .detach();
        self.snippet_focus_pending = Some(name.read(cx).focus_handle().clone());
        self.snippet_panel.expanded_filter = None;
        self.snippet_panel.begin_edit(SnippetEditor {
            original: original.filter(|_| !duplicate),
            name,
            body,
            tags,
            folder,
            line_delay,
            shortcut,
            send_mode: initial.send_mode,
            mode_focus: cx.focus_handle(),
            initial,
            problem: None,
            discarding: false,
        });
        cx.notify();
    }

    fn command_editor_updated(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.snippet_panel.editor_mut()
            && editor.problem.is_some()
            && !editor.body.read(cx).invalid()
            && ![
                &editor.name,
                &editor.tags,
                &editor.folder,
                &editor.line_delay,
                &editor.shortcut,
            ]
            .iter()
            .any(|field| field.read(cx).is_invalid())
        {
            editor.problem = None;
        }
        cx.notify();
    }

    fn change_command_mode(&mut self, mode: SnippetSendMode, cx: &mut Context<Self>) {
        if let Some(editor) = self.snippet_panel.editor_mut() {
            editor.send_mode = mode;
            if mode == SnippetSendMode::AllAtOnce {
                editor
                    .line_delay
                    .update(cx, |field, cx| field.set_invalid(false, cx));
            }
            self.snippet_focus_pending = Some(editor.mode_focus.clone());
        }
        cx.notify();
    }

    pub(in crate::app::view::shell) fn command_editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.snippet_panel.editor() else {
            return;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = &event.keystroke.modifiers;
        if editor.discarding {
            if let Some(choice) = StopKey::of(event) {
                cx.stop_propagation();
                if event.is_held {
                    return;
                }
                match choice {
                    StopKey::Choose if self.snippet_panel.destructive => self.abandon_command(cx),
                    StopKey::Choose => self.resume_command(cx),
                    StopKey::Tab { .. } => {
                        self.snippet_panel.destructive = !self.snippet_panel.destructive
                    }
                    StopKey::Previous | StopKey::First => self.snippet_panel.destructive = false,
                    StopKey::Next | StopKey::Last => self.snippet_panel.destructive = true,
                }
                cx.notify();
            }
            return;
        }
        if crate::app::text_field::composing_key(window, key)
            || editor.body.read(cx).is_composing()
            || [
                &editor.name,
                &editor.tags,
                &editor.folder,
                &editor.line_delay,
                &editor.shortcut,
            ]
            .iter()
            .any(|f| f.read(cx).is_composing())
        {
            return;
        }
        if modifiers.secondary()
            && modifiers.number_of_modifiers() == 1
            && matches!(key, "s" | "enter")
        {
            cx.stop_propagation();
            if !event.is_held {
                self.save_snippet_editor(false, cx);
            }
            return;
        }
        if key == "tab" && modifiers.number_of_modifiers() == u8::from(modifiers.shift) {
            let order = editor.focus_order(cx);
            let at = order.iter().position(|h| h.is_focused(window)).unwrap_or(0);
            let next = if modifiers.shift {
                at + order.len() - 1
            } else {
                at + 1
            };
            window.focus(&order[next % order.len()]);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if modifiers.modified() {
            return;
        }
        if editor.mode_focus.is_focused(window) {
            if let Some(choose) = StopKey::of(event) {
                let index = usize::from(editor.send_mode == SnippetSendMode::LineByLine);
                let next = if matches!(choose, StopKey::Choose) {
                    1 - index
                } else {
                    choose.moved(index, 2)
                };
                self.change_command_mode(SnippetSendMode::ALL[next], cx);
                cx.stop_propagation();
            }
            return;
        }
        if key == "enter" && !editor.body.read(cx).focus_handle().is_focused(window) {
            cx.stop_propagation();
            if event.is_held {
                return;
            }
            if editor.name.read(cx).focus_handle().is_focused(window)
                && editor.body.read(cx).text().trim().is_empty()
            {
                window.focus(editor.body.read(cx).focus_handle());
            } else {
                self.save_snippet_editor(false, cx);
            }
        }
    }

    pub(in crate::app::view) fn close_snippet_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.snippet_panel.editor_mut() else {
            return;
        };
        if editor.discarding {
            self.resume_command(cx);
        } else if editor.changed(cx) {
            editor.discarding = true;
            self.snippet_panel.destructive = false;
            self.snippet_focus_pending = Some(self.snippet_focus.clone());
            cx.notify();
        } else {
            self.abandon_command(cx);
        }
    }

    fn resume_command(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.snippet_panel.editor_mut() {
            editor.discarding = false;
            self.snippet_focus_pending = Some(editor.body.read(cx).focus_handle().clone());
            cx.notify();
        }
    }

    fn abandon_command(&mut self, cx: &mut Context<Self>) {
        self.snippet_panel.end_edit();
        self.snippet_panel.scroll_to_selected();
        self.snippet_list_focus(cx);
        cx.notify();
    }

    fn save_snippet_editor(&mut self, as_copy: bool, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let ux = copy::ux_for(locale);
        let labels = copy::snippet_vars_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let Some(editor) = self.snippet_panel.editor_mut() else {
            return;
        };
        if editor.discarding || !self.snippets.can_write() {
            return;
        }
        if editor.source_changed(&self.snippets) && !as_copy {
            self.toast(Tone::Warning, labels.changed, None, cx);
            return;
        }
        let id = editor
            .original
            .as_ref()
            .map(Snippet::id)
            .filter(|_| !as_copy);
        let mut name = editor.name.read(cx).text().to_owned();
        if as_copy && name == editor.initial.name {
            name = copy_name(&name, labels.copy_suffix);
        }
        let body = editor.body.read(cx).text().to_owned();
        let tags = snippets::parse_tags(editor.tags.read(cx).text());
        let mode = editor.send_mode;
        let shortcut_raw = editor.shortcut.read(cx).text().trim().to_owned();
        let shortcut_validation = if shortcut_raw.is_empty() {
            Ok(None)
        } else {
            match crate::app::keymap::normalize_snippet_shortcut(&shortcut_raw) {
                None => Err((Field::Shortcut, labels.shortcut_invalid.to_owned())),
                Some(canonical) => {
                    if let Some(action) = self.keymap.snippet_shortcut_conflict(&canonical) {
                        Err((
                            Field::Shortcut,
                            copy::fill(
                                labels.shortcut_builtin_conflict,
                                &[("name", action.name(locale))],
                            ),
                        ))
                    } else if let Some(other) = self.snippets.shortcut_owner(&canonical, id) {
                        Err((
                            Field::Shortcut,
                            copy::fill(labels.shortcut_snippet_conflict, &[("name", other.name())]),
                        ))
                    } else {
                        Ok(Some(canonical))
                    }
                }
            }
        };

        let validation = snippets::draft_problem(&name, &body).map(|problem| {
            let target = if matches!(
                problem,
                SnippetProblem::EmptyName | SnippetProblem::NameTooLong { .. }
            ) {
                Field::Name
            } else {
                Field::Body
            };
            (target, copy::snippet_problem_text(&problem, locale))
        });
        let validated = (|| {
            if let Some(error) = validation {
                return Err(error);
            }
            let tags = shellune_core::normalize_snippet_tags(tags)
                .map_err(|e| (Field::Tags, copy::snippet_problem_text(&e, locale)))?;
            let folder = snippets::parse_folder(editor.folder.read(cx).text()).map_err(|e| {
                (
                    Field::Folder,
                    copy::fill(labels.folder_invalid, &[("reason", &e.to_string())]),
                )
            })?;
            let delay = editor.line_delay.read(cx).text().trim();
            let delay = if mode == SnippetSendMode::LineByLine && !delay.is_empty() {
                Some(
                    delay
                        .parse::<u32>()
                        .ok()
                        .filter(|&n| n <= shellune_core::MAX_SNIPPET_LINE_DELAY_MS)
                        .ok_or_else(|| (Field::Delay, ops.snippet_line_delay_invalid.to_owned()))?,
                )
            } else {
                None
            };
            let shortcut = shortcut_validation?;
            Ok((tags, folder, delay, shortcut))
        })();
        let invalid = validated.as_ref().err().map(|(field, _)| *field);
        for (target, field) in [
            (Field::Name, &editor.name),
            (Field::Tags, &editor.tags),
            (Field::Folder, &editor.folder),
            (Field::Delay, &editor.line_delay),
            (Field::Shortcut, &editor.shortcut),
        ] {
            let rejected = invalid == Some(target);
            field.update(cx, |field, cx| field.set_invalid(rejected, cx));
            if rejected {
                self.snippet_focus_pending = Some(field.read(cx).focus_handle().clone());
            }
        }
        editor.body.update(cx, |area, cx| {
            area.set_invalid(invalid == Some(Field::Body), cx)
        });
        if invalid == Some(Field::Body) {
            self.snippet_focus_pending = Some(editor.body.read(cx).focus_handle().clone());
        }
        let (tags, folder, delay, shortcut) = match validated {
            Ok(values) => values,
            Err((_, reason)) => {
                editor.problem = Some(reason);
                cx.notify();
                return;
            }
        };
        let saved = match id {
            Some(id) => self
                .snippets
                .replace_with_options(
                    id,
                    &name,
                    &body,
                    &tags,
                    folder,
                    mode,
                    delay,
                    shortcut.as_deref(),
                )
                .map(|()| id),
            None => self.snippets.create_with_options(
                &name,
                &body,
                &tags,
                folder,
                mode,
                delay,
                shortcut.as_deref(),
            ),
        };
        match saved {
            Ok(id) => {
                self.snippet_panel.end_edit();
                self.snippet_panel.reset_preview();
                self.reveal_command(id, cx);
                self.snippet_list_focus(cx);
                self.note_data_changed(cx);
                self.toast(Tone::Positive, ux.snippet_saved, None, cx);
            }
            Err(error) => editor.problem = Some(error.text(locale)),
        }
        cx.notify();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Body,
    Tags,
    Folder,
    Delay,
    Shortcut,
}

impl ShelluneView {
    pub(in crate::app::view::shell) fn discard_command_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let labels = copy::snippet_vars_for(locale);
        let ux = copy::ux_for(locale);
        let editor = self.snippet_panel.editor().expect("a command draft");
        let metrics = self.metrics();
        let name = editor.name.read(cx).text().trim().to_owned();
        let destructive = self.snippet_panel.destructive;
        let (header, subtitle) = self.modal_header_asking(
            labels.discard_title.to_owned(),
            None,
            (Icon::AlertTriangle, Tone::Warning),
            "snippet.discard.close",
            cx,
            Self::resume_command,
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .track_focus(&self.snippet_focus)
            .capture_key_down(cx.listener(Self::command_editor_key))
            .child(components::form_section(
                if name.is_empty() {
                    ux.snippet_new.to_owned()
                } else {
                    name
                },
                metrics,
            ))
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .child(
                self.dialog_button(
                    "snippet.discard.keep".into(),
                    labels.continue_editing,
                    Variant::Soft,
                    cx,
                    Self::resume_command,
                )
                .when(!destructive, |button| {
                    button
                        .border_1()
                        .border_color(theme::swatch(palette::FOCUS_RING))
                }),
            )
            .child(
                self.dialog_button(
                    "snippet.discard.confirm".into(),
                    labels.discard,
                    Variant::Destructive,
                    cx,
                    Self::abandon_command,
                )
                .when(destructive, |button| {
                    button
                        .border_1()
                        .border_color(theme::swatch(palette::DANGER))
                }),
            );
        self.modal(
            window,
            "snippet.discard",
            464.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
        )
    }

    pub(in crate::app::view::shell) fn snippet_editor_form(
        &self,
        editor: &SnippetEditor,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let metrics = self.metrics();
        let ux = copy::ux_for(locale);
        let labels = copy::snippet_vars_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let body = editor.body.read(cx).text().to_owned();
        let density = metrics.space(spacing::NARROW);
        let counter = |len: usize, limit: usize| {
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(if len > limit {
                    palette::DANGER
                } else {
                    palette::TEXT_MUTED
                }))
                .child(SharedString::from(format!("{len} / {limit}")))
        };
        let name = div()
            .flex()
            .flex_col()
            .gap(density)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(components::form_label(ux.snippet_field_name, metrics))
                    .child(counter(
                        editor.name.read(cx).text().trim().chars().count(),
                        shellune_core::MAX_SNIPPET_NAME_CHARS,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .h(metrics.control_height())
                    .debug_selector(|| "snippet.editor.name".to_owned())
                    .child(editor.name.clone()),
            );
        let insert = self.icon_text_button(
            "snippet.editor.add-variable".into(),
            Icon::Plus,
            labels.insert_variable,
            Variant::Ghost,
            cx,
            |this, cx| {
                if let Some(editor) = this.snippet_panel.editor() {
                    editor.body.update(cx, |body, cx| {
                        body.apply_markdown_format(MarkdownFormat::TemplateVar, cx)
                    });
                    this.snippet_focus_pending = Some(editor.body.read(cx).focus_handle().clone());
                    cx.notify();
                }
            },
        );
        let command = div()
            .flex()
            .flex_col()
            .gap(density)
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::form_label(ux.snippet_field_body, metrics))
                    .child(counter(
                        body.chars().count(),
                        shellune_core::MAX_SNIPPET_BODY_CHARS,
                    ))
                    .child(div().flex_1())
                    .child(insert),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .h(metrics.scale(BODY_HEIGHT))
                    .flex_none()
                    .debug_selector(|| "snippet.editor.body".into())
                    .child(editor.body.clone()),
            )
            .child(self.command_template_help(&body));
        let labels_row = components::form_row(metrics)
            .child(components::form_field(
                labels.field_tags,
                div()
                    .h(metrics.control_height())
                    .debug_selector(|| "snippet.editor.tags".to_owned())
                    .child(editor.tags.clone()),
                1.,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ))
            .child(components::form_field(
                labels.field_folder,
                div()
                    .h(metrics.control_height())
                    .debug_selector(|| "snippet.editor.folder".to_owned())
                    .child(editor.folder.clone()),
                1.,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ));
        let modes = SnippetSendMode::ALL;
        let segments = self.segments(
            "snippet.editor.send_mode",
            modes
                .iter()
                .map(|mode| {
                    let label = match mode {
                        SnippetSendMode::AllAtOnce => ops.snippet_mode_all_at_once,
                        SnippetSendMode::LineByLine => ops.snippet_mode_line_by_line,
                    };
                    (label.to_owned(), *mode == editor.send_mode)
                })
                .collect(),
            cx,
            move |view, index, cx| view.change_command_mode(modes[index], cx),
        );
        let mode = div().flex().child(
            segments
                .id("snippet.editor.modes")
                .track_focus(&editor.mode_focus)
                .focus(files_focus_ring),
        );
        let options = components::form_row(metrics)
            .child(components::form_field(
                ops.snippet_send_mode_label,
                mode,
                1.,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ))
            .when(editor.send_mode == SnippetSendMode::LineByLine, |row| {
                row.child(components::form_field(
                    ops.snippet_line_delay_label,
                    div()
                        .h(metrics.control_height())
                        .id("snippet.delay")
                        .tooltip(components::tooltip(labels.delay_help))
                        .debug_selector(|| "snippet.editor.line_delay".into())
                        .child(editor.line_delay.clone()),
                    1.,
                    components::FORM_FIELD_MIN_WIDTH,
                    metrics,
                ))
            })
            .child(components::form_field(
                labels.field_shortcut,
                div()
                    .h(metrics.control_height())
                    .id("snippet.shortcut")
                    .tooltip(components::tooltip(labels.shortcut_hint))
                    .debug_selector(|| "snippet.editor.shortcut".into())
                    .child(editor.shortcut.clone()),
                1.,
                components::FORM_FIELD_MIN_WIDTH,
                metrics,
            ));
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "snippet.editor".to_owned())
            .child(name)
            .child(command)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(density)
                    .child(labels_row)
                    .child(components::form_hint(labels.labels_hint, metrics)),
            )
            .child(options)
            .when(editor.source_changed(&self.snippets), |form| {
                form.child(self.notice_line(labels.changed.to_owned(), Tone::Warning))
            })
    }

    fn command_template_help(&self, body: &str) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let labels = copy::snippet_vars_for(locale);
        if let Some(issue) = snippets::template_problem(body) {
            return components::form_hint(
                copy::template_problem_text(&issue, body, locale),
                metrics,
            )
            .text_color(theme::swatch(palette::WARNING))
            .debug_selector(|| "snippet.editor.template".into());
        }
        let variables = snippets::template_variables(body);
        if variables.is_empty() {
            return components::form_hint(labels.syntax_hint, metrics)
                .debug_selector(|| "snippet.editor.syntax".into());
        }
        let names = variables
            .iter()
            .map(|var| var.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let hint = copy::fill(labels.variables_found, &[("names", &names)]);
        components::form_hint(format!("{hint} {}", labels.escape_hint), metrics)
            .w_full()
            .min_w_0()
            .truncate()
            .debug_selector(|| "snippet.editor.variables".into())
    }

    pub(in crate::app::view::shell) fn command_editor_footer(
        &self,
        editor: &SnippetEditor,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = copy::ux_for(locale);
        let labels = copy::snippet_vars_for(locale);
        let platform = Platform::current();
        let copy = editor.source_changed(&self.snippets);
        let save_key = crate::app::keymap::keystroke_label(
            &format!("{}-enter", platform.keystroke_modifier()),
            platform,
        );
        let limit =
            snippets::draft_problem(editor.name.read(cx).text(), editor.body.read(cx).text())
                .filter(|e| {
                    matches!(
                        e,
                        SnippetProblem::NameTooLong { .. } | SnippetProblem::BodyTooLong { .. }
                    )
                })
                .map(|e| copy::snippet_problem_text(&e, locale));
        let problem = editor.problem.as_ref().or(limit.as_ref()).map(|reason| {
            components::form_hint(reason.clone(), metrics)
                .text_color(theme::swatch(palette::DANGER))
                .debug_selector(|| "snippet.editor.limit".into())
        });
        let writable = self.snippets.can_write();
        let save = if writable {
            let label = if copy {
                labels.save_copy
            } else {
                ux.snippet_save
            };
            self.dialog_button(
                "snippet.editor.save".into(),
                label,
                Variant::Primary,
                cx,
                move |this, cx| this.save_snippet_editor(copy, cx),
            )
            .tooltip(components::tooltip(format!("{label} ({save_key})")))
        } else {
            components::dialog_button_with_state(
                ux.snippet_save,
                Variant::Primary,
                components::ControlState::Disabled,
                metrics,
            )
            .id("snippet.editor.save")
            .debug_selector(|| "snippet.editor.save".to_owned())
        };
        components::modal_footer(metrics)
            .child(div().flex_1().min_w_0().children(problem))
            .child(self.dialog_button(
                "snippet.editor.cancel".into(),
                ux.fwd_cancel,
                Variant::Soft,
                cx,
                Self::close_snippet_editor,
            ))
            .child(save)
    }

    /// Runs a snippet's shortcut while a terminal is visible and no overlay owns
    /// the keyboard (T4/R3). Returns whether the key was spent on a command.
    pub(in crate::app::view) fn snippet_shortcut_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.is_held
            || !self.shows_terminal(self.workspace.destination())
            || self.has_blocking_modal(cx)
            || self.palette_open()
            || self.bottom_drawer_holds_focus(window, cx)
        {
            return false;
        }
        let Some(pane) = self.active_pane() else {
            return false;
        };
        if pane.read(cx).composer_open() {
            return false;
        }
        let Some(canonical) = crate::app::keymap::canonical(&event.keystroke.unparse()) else {
            return false;
        };
        if self.keymap.snippet_shortcut_conflict(&canonical).is_some() {
            return false;
        }
        let Some(id) = self
            .snippets
            .snippet_with_shortcut(&canonical)
            .map(Snippet::id)
        else {
            return false;
        };
        self.use_snippet(id, true, cx);
        true
    }

    pub(in crate::app::view) fn import_snippets_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.snippets.can_write() {
            return;
        }
        let answer =
            crate::app::file_prompt::choose_paths(cx, crate::app::file_prompt::PathRequest::FILE);
        cx.spawn(async move |this, cx| {
            let Ok(Some(paths)) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let _ = view.import_snippets_from_path(&path, cx);
            });
        })
        .detach();
    }

    pub(in crate::app::view) fn export_snippets_dialog(
        &mut self,
        format: SnippetExportFormat,
        cx: &mut Context<Self>,
    ) {
        let directory =
            shellune_storage::home_directory().unwrap_or_else(|| std::path::PathBuf::from("."));
        let name = match format {
            SnippetExportFormat::Json => "snippets.json",
            SnippetExportFormat::Text => "snippets.txt",
        };
        let answer = cx.prompt_for_new_path(&directory, Some(name));
        cx.spawn(async move |this, cx| {
            let chosen = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            if let Some(path) = chosen {
                let _ = this.update(cx, |view, cx| {
                    let _ = view.export_snippets_to_path(&path, format, cx);
                });
            }
        })
        .detach();
    }

    /// Reads a snippet export file and reports imported/skipped counts (T4/R3).
    pub(crate) fn import_snippets_from_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<shellune_storage::SnippetImportReport, String> {
        let locale = self.workspace.locale();
        let labels = copy::snippet_vars_for(locale);
        let keymap = self.keymap.clone();
        let report = match self
            .snippets
            .import_snippets_from_path(path, move |shortcut| {
                keymap.snippet_shortcut_conflict(shortcut).map(|action| {
                    copy::fill(
                        labels.shortcut_builtin_conflict,
                        &[("name", action.name(locale))],
                    )
                })
            }) {
            Ok(report) => report,
            Err(error) => {
                let text = error.text(locale);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                return Err(text);
            }
        };
        if report.imported > 0 {
            self.snippet_panel.keep();
            self.snippet_panel.reset_preview();
            self.snippet_panel.reset_selection();
            self.snippet_list_focus(cx);
            self.note_data_changed(cx);
        }
        let imported = report.imported.to_string();
        let skipped = report.skipped.to_string();
        let failed = report.errors.len().to_string();
        let summary = if report.errors.is_empty() {
            copy::fill(
                labels.import_done,
                &[
                    ("imported", imported.as_str()),
                    ("skipped", skipped.as_str()),
                ],
            )
        } else {
            copy::fill(
                labels.import_done_errors,
                &[
                    ("imported", imported.as_str()),
                    ("skipped", skipped.as_str()),
                    ("failed", failed.as_str()),
                ],
            )
        };
        let tone = if report.imported > 0 || report.errors.is_empty() {
            Tone::Positive
        } else {
            Tone::Warning
        };
        self.toast(tone, summary, report.errors.first().cloned(), cx);
        cx.notify();
        Ok(report)
    }

    /// Writes the current library to `path` and reports the result (T4/R3).
    pub(crate) fn export_snippets_to_path(
        &mut self,
        path: &Path,
        format: SnippetExportFormat,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let locale = self.workspace.locale();
        let labels = copy::snippet_vars_for(locale);
        match self.snippets.export_snippets_to_path(path, format) {
            Ok(()) => {
                let count = self.snippets.snippets().len().to_string();
                self.toast(
                    Tone::Positive,
                    copy::fill(labels.export_done, &[("count", count.as_str())]),
                    None,
                    cx,
                );
                cx.notify();
                Ok(())
            }
            Err(reason) => {
                let text = copy::fill(labels.export_failed, &[("reason", reason.as_str())]);
                self.toast(Tone::Danger, text.clone(), None, cx);
                cx.notify();
                Err(text)
            }
        }
    }

    /// The tooltip a snippet row carries, for the hover-preview test (T4/R3).
    #[cfg(test)]
    pub(crate) fn snippet_row_tooltip_for_test(&self, id: SnippetId) -> Option<String> {
        self.snippets
            .get(id)
            .map(|snippet| snippets::command_tooltip(snippet, None))
    }
}
