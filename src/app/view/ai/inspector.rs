//! Composer inspectors share one anchored, bounded viewport. Neither opening
//! one nor dismissing it changes the draft, history or transcript position.

use super::*;
use gpui::{Corner, PathBuilder, ScrollHandle, anchored, canvas, deferred, point};

const PANEL_WIDTH: f32 = 366.0;
const MAX_CONTENT_HEIGHT: f32 = 328.0;

fn budget_color(budget: AiContextBudget) -> theme::Token {
    if budget.is_danger() {
        palette::DANGER
    } else if budget.is_warning() {
        palette::WARNING
    } else {
        palette::ACCENT
    }
}

/// A determinate ring keeps the control recognizable even where only its icon
/// fits. The text in the inspector always gives the numeric value.
fn context_ring(budget: AiContextBudget, metrics: Metrics) -> impl IntoElement {
    let track = theme::swatch(palette::BORDER_STRONG);
    let color = theme::swatch(budget_color(budget));
    let fraction = (budget.used_tokens as f32 / budget.window_tokens.max(1) as f32).min(1.0);
    let stroke = metrics.scale(spacing::HALF);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = (bounds.size.width - stroke) * 0.5;
            for (portion, ink) in [(1.0, track), (fraction, color)] {
                if portion == 0.0 {
                    continue;
                }
                let mut path = PathBuilder::stroke(stroke);
                let segments = (portion * 40.0).ceil() as usize;
                path.move_to(point(center.x, center.y - radius));
                for i in 1..=segments {
                    let angle = std::f32::consts::TAU * portion * i as f32 / segments as f32;
                    path.line_to(point(
                        center.x + radius * angle.sin(),
                        center.y - radius * angle.cos(),
                    ));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, ink);
                }
            }
        },
    )
    .size(metrics.small_icon_size())
    .flex_none()
}

fn context_pct(budget: AiContextBudget) -> String {
    if budget.percent == 0 && budget.used_tokens > 0 {
        "<1%".to_owned()
    } else {
        format!("{}%", budget.percent)
    }
}

impl ShelluneView {
    pub(super) fn ai_inspector_is(&self, kind: AiInspectorKind) -> bool {
        self.ai_panel
            .inspector
            .as_ref()
            .is_some_and(|panel| panel.kind == kind)
    }

    pub(super) fn ai_open_inspector(
        &mut self,
        kind: AiInspectorKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_ai_pickers();
        self.focus_ai_prompt_pending = false;
        let focus = cx.focus_handle().tab_stop(false);
        window.focus(&focus);
        self.ai_panel.inspector = Some(AiInspector {
            kind,
            scroll: ScrollHandle::new(),
            focus,
            close: cx.focus_handle().tab_stop(true),
        });
        cx.notify();
    }

    pub(super) fn ai_close_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_panel.inspector.take().is_some() {
            if let Some(prompt) = self.ai_panel.prompt.as_ref() {
                window.focus(prompt.read(cx).focus_handle());
            }
            cx.notify();
        }
    }

    /// How much of the context window the next message fills, as the menu says it.
    pub(super) fn ai_context_share(&self, conversation: &str, cx: &App) -> String {
        context_pct(self.ai_context_budget_for(conversation, cx))
    }

    pub(super) fn ai_usage_button(
        &self,
        conversation: &str,
        usage: Option<&(String, String)>,
        mode: AiSurfaceMode,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = copy::ai_ux::ai_ux_for(locale);
        let words = copy::workbench_ux::workbench_ux_for(locale);
        let budget = self.ai_context_budget_for(conversation, cx);
        let busy = self.ai_compact_busy.contains(conversation);
        // Below the warning the figure is in the conversation's menu (R6, ADR-7).
        if !busy && !budget.is_warning() {
            return None;
        }
        let estimate = copy::fill(
            words.ai_context_usage,
            &[
                ("used", &format_compact_tokens(budget.used_tokens, false)),
                ("limit", &format_compact_tokens(budget.window_tokens, false)),
                ("pct", context_pct(budget).trim_end_matches('%')),
            ],
        );
        let tooltip = format!("{estimate}\n{}", ux.usage_details);
        let active = self.ai_inspector_is(AiInspectorKind::Usage);
        let label = if busy {
            words.ai_summarize_compact_busy.to_owned()
        } else if mode.is_fullscreen() {
            format!(
                "{} · {}",
                format_compact_tokens(budget.used_tokens, true),
                context_pct(budget)
            )
        } else {
            context_pct(budget)
        };
        let has_usage = usage.is_some();
        Some(
            div()
                .id("ai.context.budget")
                .debug_selector(|| "ai.context.budget".to_owned())
                .tab_stop(true)
                .focusable()
                .focus(|s| s.bg(theme::swatch(palette::ACCENT_TINT)))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(metrics.compact_control_height())
                .gap(metrics.scale(spacing::HAIRLINE))
                .when(compact, |b| b.w(metrics.compact_control_height()))
                .when(!compact, |b| b.px(metrics.space(spacing::NARROW)))
                .rounded(metrics.radius_small())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(if budget.is_warning() {
                    budget_color(budget)
                } else {
                    palette::TEXT_SECONDARY
                }))
                .when(active, |b| b.bg(theme::swatch(palette::ACCENT_TINT)))
                .cursor_pointer()
                .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                .tooltip(components::tooltip(tooltip))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.ai_open_inspector(AiInspectorKind::Usage, window, cx)
                }))
                .child(context_ring(budget, metrics))
                .when(!compact, |b| {
                    b.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .when(has_usage, |el| {
                                el.debug_selector(|| "ai.thread.usage".to_owned())
                            })
                            .child(label),
                    )
                }),
        )
    }

    /// One frame for usage and external servers, anchored above the composer.
    /// GPUI's window snap keeps it reachable even with a tall prompt or approval.
    pub(super) fn ai_composer_inspector(
        &self,
        conversation: &str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let inspector = self.ai_panel.inspector.as_ref()?;
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let (title, content) = match inspector.kind {
            AiInspectorKind::Usage => (
                copy::ai_ux::ai_ux_for(locale).usage_title,
                self.ai_usage_panel(conversation, cx),
            ),
            AiInspectorKind::ExternalMcp => (
                copy::workbench_ux::workbench_ux_for(locale).ai_ext_mcp_popover_title,
                self.ai_ext_mcp_panel(conversation, cx),
            ),
        };
        let margin = metrics.space(spacing::SNUG);
        let width = metrics
            .scale(PANEL_WIDTH)
            .min(self.viewport_width - margin * 2.0);
        let height = (self.viewport_height * 0.52).min(metrics.scale(MAX_CONTENT_HEIGHT));
        let scroll = inspector.scroll.clone();
        let dismiss = deferred(
            anchored().position(gpui::Point::default()).child(
                div()
                    .id("ai.inspector.backdrop")
                    .w(self.viewport_width)
                    .h(self.viewport_height)
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                        window.prevent_default();
                        this.ai_close_inspector(window, cx);
                    })),
            ),
        )
        .with_priority(2);
        let card = components::popover_surface()
            .id("ai.inspector")
            .debug_selector(|| "ai.inspector".to_owned())
            .tab_group()
            .track_focus(&inspector.focus)
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .w(width)
            .occlude()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.ai_close_inspector(window, cx);
                    return;
                }
                if let Some(inspector) = this.ai_panel.inspector.as_ref() {
                    let scroll = &inspector.scroll;
                    let modifiers = &event.keystroke.modifiers;
                    if modifiers.control || modifiers.alt || modifiers.platform {
                        return;
                    }
                    if event.keystroke.key == "tab" {
                        cx.stop_propagation();
                        if let Some(row) =
                            window.cycle_focus_within(&inspector.focus, modifiers.shift)
                            && !inspector.close.is_focused(window)
                        {
                            reveal_settings_row(scroll, row);
                        }
                        cx.notify();
                        return;
                    }
                    let y = scroll.offset().y;
                    let page = scroll.bounds().size.height;
                    let end = -scroll.max_offset().height;
                    let next = match event.keystroke.key.as_str() {
                        "home" => px(0.0),
                        "end" => end,
                        "up" => y + this.metrics().control_height(),
                        "down" => y - this.metrics().control_height(),
                        "pageup" => y + page,
                        "pagedown" => y - page,
                        _ => return,
                    };
                    scroll.set_offset(point(px(0.0), next.clamp(end, px(0.0))));
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .flex_none()
                    .pl(margin)
                    .pr(metrics.space(spacing::TIGHT))
                    .pt(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(title),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .id("ai.inspector.close")
                            .debug_selector(|| "ai.inspector.close".to_owned())
                            .track_focus(&inspector.close)
                            .focus(|s| s.bg(theme::swatch(palette::ACCENT_TINT)))
                            .tooltip(components::tooltip(copy::ux().tool_close))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.ai_close_inspector(window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .id("ai.inspector.scroll")
                            .debug_selector(|| "ai.inspector.scroll".to_owned())
                            .w_full()
                            .min_w_0()
                            .max_h(height)
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .px(margin)
                            .pt(metrics.space(spacing::TIGHT))
                            .pb(margin)
                            .child(content),
                    )
                    .child(crate::app::scrollbar::bar("ai.inspector.scrollbar", scroll)),
            );
        let body = deferred(
            anchored()
                .anchor(Corner::BottomRight)
                .snap_to_window_with_margin(margin)
                .child(components::menu_enter(card, "ai.inspector.enter")),
        )
        .with_priority(3);
        Some(
            div()
                .absolute()
                .bottom_full()
                .right_0()
                .mb(metrics.space(spacing::TIGHT))
                .child(dismiss)
                .child(body),
        )
    }

    fn ai_usage_panel(&self, conversation: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let words = copy::workbench_ux::workbench_ux_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let live = self.ai_panel.is_streaming_conversation(conversation);
        let budget = self.ai_context_budget_for(conversation, cx);
        let pct = context_pct(budget);
        let heading = if live {
            ux.usage_window_live
        } else {
            ux.usage_window
        };
        let messages = self
            .ai_history
            .get(conversation)
            .map(|conv| conv.messages.as_slice())
            .unwrap_or_default();
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "ai.context.details".to_owned())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(heading)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(budget_color(budget)))
                            .child(pct),
                    ),
            )
            .child(components::progress_bar(
                "ai.context.progress",
                components::Progress::Determinate(
                    budget.used_tokens as f32 / budget.window_tokens.max(1) as f32,
                ),
                metrics,
            ))
            .child(copy::fill(
                ux.usage_tokens,
                &[
                    ("used", &budget.used_tokens.to_string()),
                    ("limit", &budget.window_tokens.to_string()),
                ],
            ))
            .when(budget.is_warning(), |d| {
                d.child(
                    div()
                        .w_full()
                        .whitespace_normal()
                        .text_color(theme::swatch(budget_color(budget)))
                        .child(copy::fill(
                            words.ai_context_usage_warn,
                            &[("pct", &budget.percent.to_string())],
                        )),
                )
            });
        if let Some((_, detail)) = self.ai_usage_indicator(conversation) {
            let partial = messages.iter().any(|m| m.usage.is_some())
                && messages
                    .iter()
                    .any(|m| m.role == AiMessageRole::Assistant && m.usage.is_none());
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .pt(metrics.space(spacing::TIGHT))
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(ux.usage_session),
                    )
                    .child(div().w_full().whitespace_normal().child(detail))
                    .when(partial, |row| {
                        row.child(div().w_full().whitespace_normal().child(ux.usage_partial))
                    }),
            );
        }
        if !live
            && !self.ai_compact_busy.contains(conversation)
            && let Some(count) = ai_compact_split_index(messages)
        {
            let id = conversation.to_owned();
            body = body
                .child(
                    div()
                        .w_full()
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .pt(metrics.space(spacing::TIGHT))
                        .whitespace_normal()
                        .child(copy::fill_count(ux.usage_compact_effect, count)),
                )
                .child(
                    components::compact_button(
                        words.ai_summarize_compact_btn,
                        Variant::Secondary,
                        metrics,
                    )
                    .id("ai.context.compact")
                    .debug_selector(|| "ai.context.compact".to_owned())
                    .tab_stop(true)
                    .focusable()
                    .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ai_close_inspector(window, cx);
                        if this.ai_conversation_id() == id {
                            this.ai_summarize_and_compact(id.clone(), cx);
                        }
                    })),
                );
        }
        body
    }
}
