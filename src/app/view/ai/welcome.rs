//! First turn shortcuts. Suggestions prepare an editable question. The adjacent
//! plus only attaches context. Neither path sends data until the user submits.

use super::*;

enum TerminalSuggestion {
    Failure {
        block: CommandBlockId,
        cwd: Option<String>,
        status: i32,
        preview: String,
    },
    Output(String),
}

impl ShelluneView {
    pub(super) fn ai_empty_state(&self, mode: AiSurfaceMode, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let fullscreen = mode.is_fullscreen();
        let mut suggestions = div()
            .flex()
            .flex_none()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .mt(metrics.space(if fullscreen {
                spacing::SNUG
            } else {
                spacing::HALF
            }));

        if let Some((block, status, command, cwd)) = self.ai_latest_failed_block(cx) {
            let preview = shellune_core::redact::redact_sensitive_text(&command, &[]).text;
            suggestions = suggestions.child(self.terminal_suggestion(
                TerminalSuggestion::Failure {
                    block,
                    cwd,
                    status,
                    preview,
                },
                cx,
            ));
        }
        if self.ai_empty_terminal_pane().is_some() {
            let name = self
                .active
                .map(|id| self.tab_trusted_title(id))
                .unwrap_or_default();
            let detail = copy::fill(ux.empty_recent_output_detail, &[("name", &name)]);
            suggestions =
                suggestions.child(self.terminal_suggestion(TerminalSuggestion::Output(detail), cx));
        }

        let mut examples =
            div()
                .flex()
                .flex_none()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.space(if fullscreen {
                    spacing::TIGHT
                } else {
                    spacing::HAIRLINE
                }));
        for (idx, (icon, example)) in [
            (Icon::Key, strings.example_one),
            (Icon::Terminal, strings.example_two),
            (Icon::Info, strings.example_three),
        ]
        .into_iter()
        .enumerate()
        {
            let group = SharedString::from(format!("ai-example-card-{idx}"));
            let hover_border = theme::faded(theme::swatch(palette::ACCENT), 0.45);
            let accent = theme::swatch(palette::ACCENT);
            examples = examples.child(
                div()
                    .id(("ai.example", idx))
                    .debug_selector(move || format!("ai.example.{idx}"))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .w_full()
                    .min_w_0()
                    .px(metrics.space(if fullscreen {
                        spacing::SNUG
                    } else {
                        spacing::TIGHT
                    }))
                    .py(metrics.space(if fullscreen {
                        spacing::SNUG
                    } else {
                        spacing::NARROW
                    }))
                    .rounded(metrics.radius_large())
                    .cursor_pointer()
                    .when(fullscreen, |card| {
                        card.border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .bg(theme::swatch(palette::CARD))
                    })
                    .hover(move |style| {
                        style
                            .bg(theme::swatch(palette::SURFACE_HOVER))
                            .border_color(hover_border)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ai_use_example(example, window, cx);
                    }))
                    .child(
                        icons::icon(
                            icon,
                            metrics.icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )
                        .flex_none()
                        .group_hover(group.clone(), move |style| style.text_color(accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(if fullscreen {
                                metrics.label_size()
                            } else {
                                metrics.caption_size()
                            })
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .whitespace_normal()
                            .child(example),
                    )
                    .child(
                        icons::icon(
                            Icon::ArrowRight,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )
                        .flex_none()
                        .group_hover(group, move |style| style.text_color(accent)),
                    ),
            );
        }

        let intro = if fullscreen {
            components::empty_state(
                Icon::Sparkle,
                strings.empty_title,
                Some(strings.empty_chat.into()),
                None,
                metrics,
            )
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::LOOSE))
        } else {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .max_w(metrics.scale(AI_EMPTY_PROMPTS_MAX_WIDTH))
                .py(metrics.space(spacing::TIGHT))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::NARROW))
                        .text_size(metrics.emphasis_size())
                        .font_weight(metrics.title_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(icons::icon(
                            Icon::Sparkle,
                            metrics.icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                        .child(strings.empty_title),
                )
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(strings.empty_chat),
                )
        };
        intro
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "ai.empty_chat".to_owned())
            .child(
                suggestions
                    .max_w(metrics.scale(AI_EMPTY_PROMPTS_FULL_WIDTH))
                    .child(examples),
            )
    }

    fn terminal_suggestion(&self, suggestion: TerminalSuggestion, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let metrics = self.metrics();
        let ux = copy::ai_ux::ai_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let (key, attach_key, attach_hint, title, detail, command) = match suggestion {
            TerminalSuggestion::Failure {
                block,
                cwd,
                status,
                preview,
            } => (
                "ai.empty.diagnose_failed",
                "ai.quick_attach.last_error",
                wb.ai_quick_attach_last_error_tip,
                copy::fill(
                    strings.diagnose_failed_title,
                    &[("code", &status.to_string())],
                ),
                preview,
                Some((block, cwd)),
            ),
            TerminalSuggestion::Output(detail) => (
                "ai.empty.recent_output",
                "ai.quick_attach.terminal",
                wb.ai_quick_attach_terminal_tip,
                ux.empty_recent_output.to_owned(),
                detail,
                None,
            ),
        };
        let (icon, ink) = if command.is_some() {
            (Icon::AlertCircle, palette::WARNING)
        } else {
            (Icon::Terminal, palette::ACCENT)
        };
        let source = command.clone();
        let title_key = format!("{key}.title");
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .pr(metrics.space(spacing::NARROW))
            .gap(metrics.space(spacing::HALF))
            .rounded(metrics.radius_large())
            .bg(theme::swatch(palette::CARD))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .hover(|style| style.border_color(theme::swatch(palette::BORDER_STRONG)))
            .child(
                div()
                    .id(key)
                    .debug_selector(move || key.to_owned())
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .gap(metrics.space(spacing::TIGHT))
                    .p(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_large())
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .cursor_pointer()
                    .tooltip(components::tooltip(ux.empty_attach_hint))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some((id, cwd)) = &source {
                            if this.ai_attach_failed_block(*id, cwd.clone(), cx) {
                                this.ai_prefill_prompt(strings.diagnose_failed_prompt, window, cx);
                            }
                        } else {
                            this.ai_prepare_recent_output(window, cx);
                        }
                    }))
                    .child(
                        icons::icon(icon, metrics.icon_size(), theme::swatch(ink))
                            .flex_none()
                            .mt(metrics.space(spacing::HAIRLINE)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.label_size())
                                    .font_weight(metrics.medium_weight())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .debug_selector(move || title_key.clone())
                                    .child(SharedString::from(title)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .when(command.is_some(), |label| {
                                        label.font_family(crate::app::terminal::monospace_family())
                                    })
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(components::line_text(detail)),
                            ),
                    ),
            )
            .child(
                components::icon_only_button(Icon::Plus, metrics)
                    .id(attach_key)
                    .debug_selector(move || attach_key.to_owned())
                    .tooltip(components::tooltip(attach_hint))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some((id, cwd)) = &command {
                            this.ai_attach_failed_block(*id, cwd.clone(), cx);
                        } else {
                            this.ai_attach_recent_terminal_output(cx);
                        }
                        this.focus_ai_prompt_pending = true;
                        cx.notify();
                    })),
            )
    }
}
