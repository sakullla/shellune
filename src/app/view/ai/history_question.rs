//! Inline decisions about saved messages. They anchor to the same conversation
//! as the transcript, including when a different chat is streaming off-screen.

use super::*;

impl ShelluneView {
    pub(super) fn history_change_busy(&self, id: &str) -> bool {
        self.ai_panel.is_streaming_conversation(id) || self.ai_compact_busy.contains(id)
    }

    pub(super) fn can_clear_history(&self, id: &str) -> bool {
        !self.ai_compact_busy.contains(id)
            && self.ai_panel.streams.get(id).is_none_or(|stream| {
                stream.current_approval.is_none() && stream.current_multi_file_approval.is_none()
            })
    }

    /// Never use a pending decision against a newly started or completed reply.
    pub(super) fn history_question_current(&self, id: &str, question: &AiHistoryQuestion) -> bool {
        let can_apply = match question.action {
            AiHistoryAction::Clear => self.can_clear_history(id),
            _ => !self.history_change_busy(id),
        };
        can_apply
            && self
                .ai_panel
                .streams
                .get(id)
                .map(|stream| stream.request_id)
                == question.request_id
            && self
                .ai_history
                .get(id)
                .is_some_and(|thread| question.matches(thread))
    }

    pub(super) fn regenerate_label(&self, id: &str, index: usize) -> &'static str {
        let locale = self.workspace.locale();
        if self
            .ai_history
            .get(id)
            .is_some_and(|thread| index + 1 < thread.messages.len())
        {
            copy::ai_ux::ai_ux_for(locale).history_regenerate_hint
        } else {
            copy::ai_for(locale).regenerate
        }
    }

    pub(super) fn request_regeneration(&mut self, index: usize, cx: &mut Context<Self>) {
        let id = self.ai_conversation_id();
        let Some(thread) = self.ai_history.get(&id) else {
            return;
        };
        if !thread
            .messages
            .get(index)
            .is_some_and(|msg| msg.role == AiMessageRole::Assistant && !msg.cancelled)
            || self.history_change_busy(&id)
        {
            return;
        }
        if index + 1 < thread.messages.len() {
            self.ask_history_question(AiHistoryAction::Regenerate(index), cx);
        } else {
            self.ai_regenerate_message(index, cx);
        }
    }

    pub(super) fn ask_history_question(&mut self, action: AiHistoryAction, cx: &mut Context<Self>) {
        let id = self.ai_conversation_id();
        let Some(thread) = self.ai_history.get(&id) else {
            return;
        };
        let count = thread.messages.len();
        if action == AiHistoryAction::Clear {
            if count == 0 || !self.can_clear_history(&id) {
                return;
            }
        } else if self.history_change_busy(&id) {
            return;
        }
        let question = AiHistoryQuestion {
            action,
            request_id: self
                .ai_panel
                .streams
                .get(&id)
                .map(|stream| stream.request_id),
            conversation: id,
            count,
            last_id: count.checked_sub(1).and_then(|i| thread.message_id_at(i)),
            cancel: cx.focus_handle(),
            accept: cx.focus_handle(),
        };
        self.ai_panel.renaming_thread = None;
        self.focus_ai_prompt_pending = false;
        self.ai_inline_focus_pending = Some(question.cancel.clone());
        self.ai_panel.history_question = Some(question);
        cx.notify();
    }

    pub(super) fn answer_history_question(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some(question) = self.ai_panel.history_question.take() else {
            return;
        };
        self.ai_inline_focus_pending = None;
        self.focus_ai_prompt_pending = true;
        cx.notify();
        if !accept || !self.history_question_current(&self.ai_conversation_id(), &question) {
            return;
        }
        match question.action {
            AiHistoryAction::Delete => self.ai_delete_thread(&question.conversation, cx),
            AiHistoryAction::Clear => self.ai_clear_current_conversation(cx),
            AiHistoryAction::Regenerate(index) => self.ai_regenerate_message(index, cx),
        }
    }

    fn history_question_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(question) = self.ai_panel.history_question.as_ref() else {
            return;
        };
        let key = &event.keystroke;
        let mods = &key.modifiers;
        if mods.alt || mods.platform || mods.control {
            return;
        }
        let accept = question.accept.is_focused(window);
        match key.key.as_str() {
            "tab" => window.focus(if accept {
                &question.cancel
            } else {
                &question.accept
            }),
            "left" => window.focus(&question.cancel),
            "right" => window.focus(&question.accept),
            "enter" | "space" if !mods.shift => self.answer_history_question(accept, cx),
            "escape" => self.answer_history_question(false, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn history_question_bar(
        &self,
        question: &AiHistoryQuestion,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let metrics = self.metrics();
        let (selector, prefix, prompt, label) = match question.action {
            AiHistoryAction::Delete => (
                "ai.thread.delete_confirm_bar",
                "ai.thread.delete",
                strings.delete_thread_prompt.to_owned(),
                strings.delete_thread_confirm,
            ),
            AiHistoryAction::Clear if question.request_id.is_some() => (
                "ai.clear_confirm_bar",
                "ai.clear",
                ux.history_stop_clear_prompt.to_owned(),
                ux.history_stop_clear,
            ),
            AiHistoryAction::Clear => (
                "ai.clear_confirm_bar",
                "ai.clear",
                strings.clear_prompt.to_owned(),
                strings.clear_confirm,
            ),
            AiHistoryAction::Regenerate(index) => {
                let later = question.count.saturating_sub(index + 1);
                let prompt = if later == 1 {
                    ux.history_replace_one.to_owned()
                } else {
                    copy::fill_count(ux.history_replace, later)
                };
                (
                    "ai.regenerate.confirm_bar",
                    "ai.regenerate",
                    prompt,
                    ux.history_regenerate,
                )
            }
        };
        let button = |label: &'static str, accepting, cx: &mut Context<Self>| {
            let (suffix, variant, focus) = if accepting {
                ("confirm", Variant::Danger, &question.accept)
            } else {
                ("cancel", Variant::Secondary, &question.cancel)
            };
            let id = format!("{prefix}.{suffix}");
            components::compact_button(label, variant, metrics)
                .flex_none()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .track_focus(focus)
                .focus(super::super::files_focus_ring)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.answer_history_question(accepting, cx)),
                )
        };
        components::callout_frame(Tone::Danger, selector, metrics)
            .flex_wrap()
            .on_key_down(cx.listener(Self::history_question_key))
            .child(
                div()
                    .flex_grow()
                    .min_w_0()
                    .text_size(metrics.label_size())
                    .whitespace_normal()
                    .child(SharedString::from(prompt)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .ml_auto()
                    .child(button(strings.cancel, false, cx))
                    .child(button(label, true, cx)),
            )
    }
}
