//! Review the exact text, target and delivery mode before anything is sent.

use super::shell::ModalContent;
use super::*;

/// The paste dialog's editable copy of one waiting paste.
pub(super) struct PasteEditor {
    /// The session whose pane holds the paste.
    session: SessionId,
    offer: u64,
    recipients: Option<Vec<EventTag>>,
    /// Normalized editor value, for restoring edits without re-reading the clipboard.
    original: String,
    pub(super) area: Entity<TextArea>,
    /// Redraws the dialog as the text changes: its line count and its warning follow it.
    _watch: gpui::Subscription,
}

impl PasteEditor {
    fn unavailable(&self, pane: &TerminalPane, text: &str, locale: Locale) -> Option<&'static str> {
        let live = pane.state().accepts_input();
        let words = copy::workbench_ux::workbench_ux_for(locale);
        if self.recipients.as_ref().map_or(!live, Vec::is_empty) {
            return Some(words.paste_not_live);
        }
        if !live && pane.pending_paste_line_delay().is_some() && text.contains('\n') {
            // The timer for a segmented send belongs to the originating pane.
            return Some(words.paste_source_offline);
        }
        None
    }
}

impl ShelluneView {
    fn paste_recipients(
        &self,
        id: SessionId,
        pane: &TerminalPane,
        cx: &gpui::App,
    ) -> Option<Vec<EventTag>> {
        if pane.pending_paste_broadcasts() {
            self.broadcast_paste_targets(id, cx)
        } else {
            None
        }
    }

    /// An answer is valid only for the offer and recipients on screen.
    ///
    /// Returns whether a paste was waiting. Nothing is written when the answer is no.
    pub(super) fn confirm_paste_prompt(&mut self, cx: &mut Context<Self>) -> bool {
        if self.block_draft.is_some() {
            self.apply_block_draft(false, false, cx);
            return true;
        }
        let Some((id, pane)) = self.paste_prompt(cx) else {
            return false;
        };
        let Some(editor) = self.paste_editor.as_ref() else {
            return false;
        };
        if editor.session != id
            || pane.read(cx).pending_paste_id() != Some(editor.offer)
            || editor.recipients != self.paste_recipients(id, pane.read(cx), cx)
        {
            // An asynchronous disconnect or a new offer needs a fresh review.
            self.sync_paste_editor(cx);
            cx.notify();
            return false;
        }
        let text = editor.area.read(cx).text();
        if editor
            .unavailable(pane.read(cx), text, self.workspace.locale())
            .is_some()
            || text.is_empty()
            || (pane.read(cx).pending_paste_runs() && text.trim().is_empty())
        {
            return false;
        }
        let edited = text.to_owned();
        let recipients = self
            .paste_editor
            .take()
            .and_then(|editor| editor.recipients);
        let report_submission = self
            .snippet_note
            .is_some_and(|note| note.session == id && note.report_submission)
            && pane.read(cx).pending_paste_runs();
        let wrote = pane.update(cx, |pane, cx| {
            pane.confirm_edited_paste(&edited, recipients, cx)
        });
        if wrote {
            self.notes_on_runbook_paste_confirmed(id, &pane, cx);
        } else {
            self.notes_on_runbook_paste_cancelled(id);
        }
        self.settle_after_paste_answer(id, cx);
        if !wrote {
            let words = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            self.toast(Tone::Danger, words.paste_failed, None, cx);
        } else if report_submission && pane.read(cx).line_sender_progress().is_none() {
            self.toast(Tone::Positive, copy::ux().snippet_sent, None, cx);
        }
        true
    }

    /// Whether the paste dialog's text is being edited: then keys type into it.
    pub(super) fn paste_editing(&self, window: &Window, cx: &gpui::App) -> bool {
        if let Some(draft) = &self.block_draft {
            return draft.area.read(cx).focus_handle().is_focused(window);
        }
        self.paste_editor
            .as_ref()
            .is_some_and(|editor| editor.area.read(cx).focus_handle().is_focused(window))
    }

    /// Keeps the paste dialog's editor on the paste that is waiting now.
    pub(super) fn sync_paste_editor(&mut self, cx: &mut Context<Self>) {
        let Some((session, pane)) = self.paste_prompt(cx) else {
            self.paste_editor = None;
            return;
        };
        let pane = pane.read(cx);
        let Some(offer) = pane.pending_paste_id() else {
            self.paste_editor = None;
            return;
        };
        let recipients = self.paste_recipients(session, pane, cx);
        if let Some(editor) = &mut self.paste_editor
            && editor.session == session
            && editor.offer == offer
        {
            editor.recipients = recipients;
            return;
        }
        let text = pane.pending_paste_text().unwrap_or_default().to_owned();
        let area = cx.new(|cx| {
            let mut area = TextArea::new(text, px(PASTE_EDITOR_MAX_HEIGHT), cx);
            area.set_monospace(true, cx);
            area.set_tab_stop(true);
            area.move_to_start();
            area
        });
        let original = area.read(cx).text().to_owned();
        let watch = cx.observe(&area, |_view, _area, cx| cx.notify());
        self.paste_editor = Some(PasteEditor {
            session,
            offer,
            recipients,
            original,
            area,
            _watch: watch,
        });
    }

    /// The text in the paste dialog's editor, for a test.
    #[cfg(test)]
    pub fn paste_area_for_test(&self) -> Entity<TextArea> {
        self.paste_editor
            .as_ref()
            .expect("a reviewed paste")
            .area
            .clone()
    }

    #[cfg(test)]
    pub fn paste_editor_text_for_test(&self, cx: &gpui::App) -> Option<String> {
        self.paste_editor
            .as_ref()
            .map(|editor| editor.area.read(cx).text().to_owned())
    }

    /// Replaces the text in the paste dialog's editor, for a test.
    #[cfg(test)]
    pub fn set_paste_editor_text_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.paste_editor.as_ref() {
            editor
                .area
                .update(cx, |area, cx| area.set_text_for_test(text, cx));
        }
    }

    /// Drops the waiting paste without writing anything.
    pub(super) fn cancel_paste_prompt(&mut self, cx: &mut Context<Self>) -> bool {
        if self.block_draft.is_some() {
            self.close_block_draft(cx);
            return true;
        }
        let Some((id, pane)) = self.paste_prompt(cx) else {
            return false;
        };
        pane.update(cx, |pane, cx| pane.cancel_paste(cx));
        self.paste_editor = None;
        self.notes_on_runbook_paste_cancelled(id);
        self.settle_after_paste_answer(id, cx);
        true
    }

    /// Reads one keystroke while the paste dialog is open.
    ///
    /// Escape and Enter are the two answers; every other combination is spent here so
    /// neither the terminal behind the dialog nor a shortcut of the window acts on a
    /// key that was pressed at a dialog (R17).
    pub(super) fn answer_paste_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        editing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.paste_prompt_open(cx) {
            return false;
        }
        let modifiers = &keystroke.modifiers;
        if self.block_draft.is_none() {
            if keystroke.key == "tab" && !modifiers.platform && !modifiers.control && !modifiers.alt
            {
                window.cycle_focus_within(&self.paste_focus, modifiers.shift);
                self.paste_key_spent = true;
                cx.notify();
                return true;
            }
            // Let a focused dialog button receive its own keyboard click.
            if !editing
                && !self.paste_focus.is_focused(window)
                && self.paste_focus.contains_focused(window, cx)
                && matches!(keystroke.key.as_str(), "enter" | "space")
                && !modifiers.modified()
            {
                return false;
            }
        }
        if editing {
            let mac = Platform::current() == Platform::MacOs;
            let command = if mac {
                modifiers.platform
            } else {
                modifiers.control
            };
            match keystroke.key.as_str() {
                "escape" if !modifiers.modified() => {
                    self.cancel_paste_prompt(cx);
                }
                "enter" if command && modifiers.number_of_modifiers() == 1 => {
                    self.confirm_paste_prompt(cx);
                }
                // The editor's own keys go to it (including Cmd/Ctrl+Z and
                // Cmd+Shift+Z / Ctrl+Y for Undo/Redo, R8); any other combination with
                // the command key is spent here, so no shortcut of the window runs
                // behind the dialog while it is being typed into.
                key if command
                    && !(matches!(
                        key,
                        "a" | "c"
                            | "x"
                            | "v"
                            | "left"
                            | "right"
                            | "up"
                            | "down"
                            | "home"
                            | "end"
                            | "backspace"
                            | "delete"
                    ) || (matches!(key, "z" | "y") && !modifiers.alt)) => {}
                _ => return false,
            }
            self.paste_key_spent = true;
            return true;
        }
        match keystroke.key.as_str() {
            "escape" if !modifiers.modified() => {
                self.cancel_paste_prompt(cx);
            }
            "enter"
                if !modifiers.modified()
                    || (modifiers.secondary() && modifiers.number_of_modifiers() == 1) =>
            {
                self.confirm_paste_prompt(cx);
            }
            "up" | "down" | "pageup" | "pagedown" | "home" | "end"
                if !keystroke.modifiers.modified() =>
            {
                if let Some(editor) = &self.paste_editor {
                    scroll_by_key(editor.area.read(cx).scroll_handle(), keystroke.key.as_str());
                }
                cx.notify();
            }
            _ => {}
        }
        self.paste_key_spent = true;
        true
    }

    /// Takes what an answer to the paste dialog implies.
    ///
    /// The corner note about a waiting saved command leaves with the prompt it spoke
    /// about, and the keyboard goes back to the terminal that asked — not to a page
    /// and not to the dialog, which no longer exists (R17).
    fn settle_after_paste_answer(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.settle_snippet_note_if_answered(cx);
        // A manager that was on screen before the question is still on screen after it:
        // the keyboard goes back to it, or to the field being edited, and never to the
        // terminal behind it, which would take input the person cannot see (R17).
        if self.tool == Some(shell::Tool::Snippets) {
            let handle = self.snippet_panel.editor().map_or_else(
                || self.preferred_snippet_list_focus(cx),
                |editor| editor.name.read(cx).focus_handle().clone(),
            );
            self.snippet_focus_pending = Some(handle);
        } else {
            self.pane_focus_pending = Some(id);
        }
        cx.notify();
    }
}

#[derive(Clone, Copy)]
enum PasteEdit {
    Restore,
    Trim,
    Clean,
}

/// Keep the editor faithful to the clipboard. Removing hidden input or
/// trailing returns is always an explicit, undoable edit.
fn hidden_input(c: char) -> bool {
    (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{2028}' | '\u{2029}')
}

struct PasteSummary {
    lines: usize,
    trailing: bool,
    controls: usize,
    first_control: Option<char>,
}

impl PasteSummary {
    fn new(normalized: &str) -> Self {
        let mut controls = normalized.chars().filter(|&c| hidden_input(c));
        let first_control = controls.next();
        Self {
            lines: normalized.lines().count(),
            trailing: normalized.ends_with(['\n', '\r']),
            controls: usize::from(first_control.is_some()) + controls.count(),
            first_control,
        }
    }
}

impl ShelluneView {
    fn paste_edit_button(
        &self,
        id: &'static str,
        label: &'static str,
        edit: PasteEdit,
        offer: u64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        components::tab_button(
            components::compact_button(label, Variant::Ghost, self.metrics())
                .id(id)
                .tab_index(1)
                .debug_selector(move || id.to_owned())
                .on_click(cx.listener(move |view, _, window, cx| {
                    let Some(editor) = &view.paste_editor else {
                        return;
                    };
                    if editor.offer != offer {
                        return;
                    }
                    editor.area.update(cx, |area, cx| {
                        let value = match edit {
                            PasteEdit::Restore => editor.original.clone(),
                            PasteEdit::Trim => {
                                area.text().trim_end_matches(['\r', '\n']).to_owned()
                            }
                            PasteEdit::Clean => {
                                area.text().chars().filter(|&c| !hidden_input(c)).collect()
                            }
                        };
                        area.replace_all(&value, cx);
                        area.move_to_start();
                    });
                    window.focus(&view.paste_focus);
                    cx.notify();
                })),
        )
    }

    fn paste_tip(
        &self,
        summary: &PasteSummary,
        pane: &TerminalPane,
        broadcast: bool,
        enabled: bool,
    ) -> Div {
        let metrics = self.metrics();
        let words = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let runs = pane.pending_paste_runs();
        let (message, tone) = if !enabled {
            (words.paste_unsent.to_owned(), Tone::Warning)
        } else if runs {
            if let Some(delay) = pane
                .pending_paste_line_delay()
                .filter(|_| summary.lines > 1)
            {
                (
                    copy::fill(words.paste_run_delay, &[("delay", &delay.to_string())]),
                    Tone::Warning,
                )
            } else {
                (words.paste_will_run.to_owned(), Tone::Warning)
            }
        } else if (summary.lines > 1 || summary.trailing)
            && pane.uses_bracketed_paste()
            && !broadcast
        {
            (words.paste_bracketed.to_owned(), Tone::Info)
        } else if summary.trailing {
            (copy::ux().paste_trailing_break.to_owned(), Tone::Warning)
        } else if summary.lines > 1 {
            (words.paste_several.to_owned(), Tone::Warning)
        } else {
            (words.paste_no_enter.to_owned(), Tone::Neutral)
        };
        div()
            .flex()
            .w_full()
            .items_center()
            .min_h(metrics.compact_control_height())
            .gap(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(if tone == Tone::Neutral {
                theme::swatch(palette::TEXT_SECONDARY)
            } else {
                tone.text()
            })
            .when(summary.trailing, |row| {
                row.debug_selector(|| "terminal.paste.trailing".to_owned())
            })
            .child(icons::icon(
                if tone == Tone::Warning {
                    Icon::AlertTriangle
                } else {
                    Icon::Info
                },
                metrics.small_icon_size(),
                if tone == Tone::Neutral {
                    theme::swatch(palette::TEXT_MUTED)
                } else {
                    tone.text()
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .child(SharedString::from(message)),
            )
    }
}

impl ShelluneView {
    pub(super) fn paste_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let (id, pane) = self.paste_prompt(cx)?;
        let editor = self.paste_editor.as_ref()?;
        let offer = editor.offer;
        let terminal = pane.read(cx);
        if editor.session != id || terminal.pending_paste_id() != Some(offer) {
            return None;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let words = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let runs = terminal.pending_paste_runs();
        let receivers = self.broadcast_paste_receivers(id, &pane, cx);
        let broadcast = receivers.is_some();
        let target = terminal.pending_paste_target()?;
        let session = self.tab_trusted_title(id);
        let destination = if session == target {
            session
        } else {
            format!("{session} · {target}")
        };
        let area = editor.area.read(cx);
        let editing = area.focus_handle().is_focused(window);
        let text = area.text();
        let changed = text != editor.original;
        let summary = PasteSummary::new(text);
        let has_input = !text.is_empty() && (!runs || !text.trim().is_empty());
        let unavailable = editor.unavailable(terminal, text, self.workspace.locale());
        let enabled = has_input && unavailable.is_none();
        let tip = self.paste_tip(&summary, terminal, broadcast, has_input);
        let byte_size = bytes_text(text.len() as u64);
        let (header, _) = self.modal_header_with_trailing(
            Some(Icon::Terminal),
            if runs {
                words.paste_execute
            } else {
                strings.terminal_paste_title
            }
            .to_owned(),
            None,
            receivers.map(|label| {
                components::chip(label, Tone::Warning, metrics)
                    .debug_selector(|| "terminal.paste.broadcast".to_owned())
                    .into_any_element()
            }),
            "terminal.paste.close",
            cx,
            move |view, cx| {
                if view
                    .paste_editor
                    .as_ref()
                    .is_some_and(|editor| editor.offer == offer)
                {
                    view.cancel_paste_prompt(cx);
                }
            },
        );
        let target_line = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(if broadcast {
                        words.paste_source
                    } else {
                        strings.terminal_paste_target
                    }),
            )
            .child(
                div()
                    .id("terminal.paste.target")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "terminal.paste.target".to_owned())
                    .tooltip(components::tooltip(destination.clone()))
                    .child(SharedString::from(destination)),
            );
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .child(target_line);
        if let Some(recipients) = &editor.recipients
            && !recipients.is_empty()
        {
            let names = self.broadcast_paste_labels(recipients).join("\n");
            body = body.child(
                div()
                    .id("terminal.paste.recipients")
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .line_clamp(3)
                    .text_ellipsis()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "terminal.paste.recipients".to_owned())
                    .tooltip(components::tooltip(names.clone()))
                    .child(SharedString::from(names)),
            );
        }
        let lines = if summary.lines == 1 {
            words.paste_one_line.to_owned()
        } else {
            format!("{} {}", summary.lines, strings.terminal_paste_lines)
        };
        let toolbar = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .min_h(metrics.compact_control_height())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "terminal.paste.lines".to_owned())
                    .child(SharedString::from(format!("{lines}  ·  {byte_size}"))),
            )
            .when(changed, |row| {
                row.child(self.paste_edit_button(
                    "terminal.paste.restore",
                    words.paste_restore,
                    PasteEdit::Restore,
                    offer,
                    cx,
                ))
            })
            .when(summary.trailing, |row| {
                row.child(self.paste_edit_button(
                    "terminal.paste.trim",
                    ux.paste_trim_break,
                    PasteEdit::Trim,
                    offer,
                    cx,
                ))
            });
        body = body.child(toolbar).child(
            div()
                .id("terminal.paste.preview")
                .w_full()
                .min_w_0()
                .debug_selector(|| "terminal.paste.preview".to_owned())
                .child(editor.area.clone()),
        );
        if let Some(first) = summary.first_control {
            let warning = copy::fill(
                words.paste_hidden,
                &[
                    ("count", &summary.controls.to_string()),
                    ("code", &format!("U+{:04X}", first as u32)),
                ],
            );
            body = body.child(
                components::banner(Tone::Warning, metrics)
                    .flex_row()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "terminal.paste.hidden".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .child(SharedString::from(warning)),
                    )
                    .child(self.paste_edit_button(
                        "terminal.paste.clean",
                        words.paste_clean,
                        PasteEdit::Clean,
                        offer,
                        cx,
                    )),
            );
        }
        if let Some(reason) = unavailable {
            body = body.child(
                div()
                    .text_color(Tone::Danger.text())
                    .text_size(metrics.caption_size())
                    .child(reason),
            );
        } else {
            body = body.child(tip.when(runs && !summary.trailing, |row| {
                row.debug_selector(|| "terminal.paste.runs".to_owned())
            }));
        }
        let confirm_key = if Platform::current() == Platform::MacOs {
            "⌘↵"
        } else {
            "Ctrl+Enter"
        };
        let hint = if editing {
            copy::fill(ux.paste_editing_hint, &[("confirm", confirm_key)])
        } else if !self.paste_focus.is_focused(window)
            && self.paste_focus.contains_focused(window, cx)
        {
            words.paste_button_hint.to_owned()
        } else {
            ux.paste_edit_hint.to_owned()
        };
        let label = match (runs, broadcast) {
            (true, true) => words.paste_run_group,
            (true, false) => strings.terminal_paste_run_confirm,
            (false, true) => words.paste_to_group,
            (false, false) => strings.terminal_paste_confirm,
        };
        let confirm = if enabled {
            let recipients = editor.recipients.clone();
            components::tab_button(
                components::button(label, Variant::Primary, metrics)
                    .id("terminal.paste.confirm")
                    .tab_index(2)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.paste_editor.as_ref().is_some_and(|editor| {
                            editor.offer == offer && editor.recipients == recipients
                        }) {
                            view.confirm_paste_prompt(cx);
                        }
                    })),
            )
        } else {
            components::button_with_state(label, Variant::Primary, ControlState::Disabled, metrics)
                .id("terminal.paste.confirm")
        };
        let footer = components::modal_footer(metrics)
            .debug_selector(|| "terminal.paste.footer".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "terminal.paste.safe".to_owned())
                    .child(SharedString::from(hint)),
            )
            .child(components::tab_button(
                components::button(strings.terminal_paste_cancel, Variant::Secondary, metrics)
                    .id("terminal.paste.cancel")
                    .tab_index(2)
                    .debug_selector(|| "terminal.paste.cancel".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view
                            .paste_editor
                            .as_ref()
                            .is_some_and(|editor| editor.offer == offer)
                        {
                            view.cancel_paste_prompt(cx);
                        }
                    })),
            ))
            .child(confirm.debug_selector(|| "terminal.paste.confirm".to_owned()));
        Some(
            self.modal_with(
                window,
                "terminal.paste",
                696.0,
                ModalContent {
                    header,
                    subtitle: None,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                components::ModalBehaviour {
                    entrance: Some(theme::Enter::Fade),
                    ..Default::default()
                },
            )
            .tab_group()
            .track_focus(&self.paste_focus),
        )
    }
}
