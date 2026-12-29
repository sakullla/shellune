//! First turn shortcuts. Suggestions prepare an editable question. Nothing is sent until
//! the user submits; attaching without a question is in the composer's attach menu.

use super::*;

/// The empty page offers at most this many ways to start (R6).
pub(super) const SUGGESTIONS_MAX: usize = 3;

type Start = Box<dyn Fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>)>;

/// One way to start a conversation.
struct Suggestion {
    selector: &'static str,
    icon: Icon,
    ink: theme::Token,
    label: String,
    tooltip: Option<String>,
    start: Start,
}

impl ShelluneView {
    /// Whether the conversation on screen has nothing in it, so the suggestions stand there.
    pub(super) fn ai_empty_chat_shown(&self) -> bool {
        let conversation = self.ai_conversation_id();
        self.ai_history
            .get(&conversation)
            .is_none_or(|stored| stored.messages.is_empty())
            && self.ai_panel.partial_for(&conversation).is_none()
    }

    /// Tab and the arrows walk the suggestions; after the last comes the composer.
    fn ai_suggestion_step(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let back = match event.keystroke.key.as_str() {
            "tab" if !modifiers.control && !modifiers.alt && !modifiers.platform => modifiers.shift,
            "up" | "left" if modifiers.number_of_modifiers() == 0 => true,
            "down" | "right" if modifiers.number_of_modifiers() == 0 => false,
            _ => return,
        };
        let stops = &self.ai_panel.suggestion_focus;
        let Some(at) = stops.iter().position(|stop| stop.is_focused(window)) else {
            return;
        };
        if back && at == 0 {
            // What stands before the suggestions is the page's to say.
            return;
        }
        if let Some(next) = stops.get(if back { at - 1 } else { at + 1 }) {
            window.focus(next);
        } else if let Some(area) = self.ai_panel.prompt.as_ref() {
            window.focus(area.read(cx).focus_handle());
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// What the empty page suggests: about the terminal beside it first, then examples.
    fn ai_suggested_starts(&self, cx: &Context<Self>) -> Vec<Suggestion> {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let mut starts = Vec::new();
        if let Some((block, status, command, cwd)) = self.ai_latest_failed_block(cx) {
            let preview = shellune_core::redact::redact_sensitive_text(&command, &[]).text;
            starts.push(Suggestion {
                selector: "ai.empty.diagnose_failed",
                icon: Icon::AlertCircle,
                ink: palette::WARNING,
                label: copy::fill(
                    strings.diagnose_failed_title,
                    &[("code", &status.to_string())],
                ),
                tooltip: Some(format!("{preview}\n{}", ux.empty_attach_hint)),
                start: Box::new(move |this, window, cx| {
                    if this.ai_attach_failed_block(block, cwd.clone(), cx) {
                        this.ai_prefill_prompt(strings.diagnose_failed_prompt, window, cx);
                    }
                }),
            });
        }
        if self.ai_empty_terminal_pane().is_some() {
            let name = self
                .active
                .map(|id| self.tab_trusted_title(id))
                .unwrap_or_default();
            let detail = copy::fill(ux.empty_recent_output_detail, &[("name", &name)]);
            starts.push(Suggestion {
                selector: "ai.empty.recent_output",
                icon: Icon::Terminal,
                ink: palette::TEXT_MUTED,
                label: ux.empty_recent_output.to_owned(),
                tooltip: Some(format!("{detail}\n{}", ux.empty_attach_hint)),
                start: Box::new(|this, window, cx| this.ai_prepare_recent_output(window, cx)),
            });
        }
        let examples = [
            ("ai.example.0", Icon::Key, strings.example_one),
            ("ai.example.1", Icon::Terminal, strings.example_two),
            ("ai.example.2", Icon::Info, strings.example_three),
        ];
        starts.extend(
            examples
                .into_iter()
                .map(|(selector, icon, example)| Suggestion {
                    selector,
                    icon,
                    ink: palette::TEXT_MUTED,
                    label: example.to_owned(),
                    tooltip: None,
                    start: Box::new(move |this, window, cx| {
                        this.ai_use_example(example, window, cx);
                    }),
                }),
        );
        starts.truncate(SUGGESTIONS_MAX);
        starts
    }

    /// The empty conversation: a heading, what is sent, then the suggestions as cards (R7).
    /// They stand beside each other on the full page and under each other in a panel.
    pub(super) fn ai_empty_state(&self, mode: AiSurfaceMode, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        let columns = mode.is_fullscreen()
            && self.ai_reading_width() >= metrics.scale(AI_EMPTY_COLUMNS_MIN_WIDTH);
        let cards: Vec<_> = self
            .ai_suggested_starts(cx)
            .into_iter()
            .enumerate()
            .map(|(place, suggestion)| {
                let Suggestion {
                    selector,
                    icon,
                    ink,
                    label,
                    tooltip,
                    start,
                } = suggestion;
                self.panel_stop(
                    components::entry_card(ControlState::Resting, metrics)
                        .map(|card| {
                            if columns {
                                card.flex_1()
                                    .flex_col()
                                    .items_start()
                                    .p(metrics.space(spacing::BASE))
                            } else {
                                card.w_full()
                            }
                        })
                        .cursor_pointer()
                        .id(selector),
                )
                .when_some(self.ai_panel.suggestion_focus.get(place), |card, focus| {
                    card.track_focus(focus)
                })
                .debug_selector(move || selector.to_owned())
                .when_some(tooltip, |card, tip| card.tooltip(components::tooltip(tip)))
                .on_click(cx.listener(move |this, _, window, cx| start(this, window, cx)))
                .child(icons::icon(icon, metrics.icon_size(), theme::swatch(ink)).flex_none())
                .child(
                    div()
                        .min_w_0()
                        .map(|words| {
                            if columns {
                                words.w_full()
                            } else {
                                words.flex_1()
                            }
                        })
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(move || format!("{selector}.title"))
                        .child(SharedString::from(label)),
                )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(if columns {
                spacing::BASE
            } else {
                spacing::SNUG
            }))
            .when(mode.is_fullscreen(), |page| {
                page.py(metrics.space(spacing::TIGHT))
            })
            .debug_selector(|| "ai.empty_chat".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .whitespace_normal()
                    .when(columns, |words| words.text_center())
                    .child(
                        div()
                            .w_full()
                            .debug_selector(|| "ai.empty.heading".to_owned())
                            .text_size(if columns {
                                metrics.heading_size()
                            } else {
                                metrics.title_size()
                            })
                            .font_weight(metrics.title_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(ux.empty_title),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.empty_hint),
                    ),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(if columns {
                        spacing::SNUG
                    } else {
                        spacing::NARROW
                    }))
                    .on_key_down(cx.listener(Self::ai_suggestion_step))
                    .when(!columns, |cards| cards.flex_col())
                    .children(cards),
            )
    }
}
