//! Edit the inputs and review the exact substitution side by side.

use super::*;
use crate::app::scrollbar;
use crate::app::snippets::{body_for_terminal, preview_values};
use crate::app::terminal::monospace_family;
use gpui::{FontWeight, HighlightStyle, Pixels, StyledText};

const FORM_WIDTH: f32 = 924.;
const LINE_HEIGHT: f32 = 21.;
const MIN_ROWS: usize = 3;
const MAX_ROWS: usize = 6;

struct Preview {
    text: String,
    spans: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    line: Option<usize>,
}

impl SnippetFill {
    fn preview(&self, focused: Option<usize>, cx: &gpui::App) -> Preview {
        let given = self.filled(cx);
        let current = focused
            .and_then(|i| self.variables.get(i))
            .map(|v| v.name.as_str());
        let mut spans = Vec::new();
        let mut caret = None;
        let raw = preview_values(&self.body, &given, |name, range| {
            let focus = current == Some(name);
            if focus && caret.is_none() {
                caret = Some(range.start);
            }
            let token = match (given.contains_key(name), focus) {
                (false, _) => palette::WARNING,
                (true, true) => palette::ACCENT_ON_TINT,
                _ => palette::ACCENT,
            };
            spans.push((
                range,
                HighlightStyle {
                    color: Some(theme::swatch(token).into()),
                    background_color: focus.then(|| theme::swatch(palette::ACCENT_TINT).into()),
                    font_weight: Some(FontWeight::MEDIUM),
                    ..Default::default()
                },
            ));
        });
        let text = match self.target {
            FillTarget::Terminal { .. } => body_for_terminal(&raw).to_owned(),
            FillTarget::BatchDraft | FillTarget::BatchStep(_) => {
                // Batch steps normalize newlines. Project the variable offsets
                // through that same normalization, including leading blank lines.
                let trimmed = raw.trim_start_matches(['\r', '\n']);
                let skip = raw.len() - trimmed.len();
                let breaks = trimmed
                    .match_indices("\r\n")
                    .map(|(at, _)| at)
                    .collect::<Vec<_>>();
                let project = |offset: usize| {
                    let start = offset.saturating_sub(skip);
                    start - breaks.partition_point(|&at| at < start)
                };
                for (span, _) in &mut spans {
                    *span = project(span.start)..project(span.end);
                }
                caret = caret.map(project);
                crate::app::view::batch::command_for_step(&raw)
            }
        };
        let line = caret.map(|at| {
            text[..at.min(text.len())]
                .bytes()
                .filter(|&b| b == b'\n')
                .count()
        });
        Preview { text, spans, line }
    }
}

impl Preview {
    fn lines(&self, metrics: theme::Metrics) -> impl Iterator<Item = Div> + '_ {
        let mut start = 0;
        self.text.split('\n').enumerate().map(move |(i, part)| {
            let line = part.trim_end_matches('\r');
            let left = start;
            let right = left + line.len();
            start += part.len() + 1;
            let from = self.spans.partition_point(|(range, _)| range.end <= left);
            let highlights = self.spans[from..]
                .iter()
                .take_while(|(range, _)| range.start < right)
                .filter_map(|(range, style)| {
                    let local = range.start.saturating_sub(left)..range.end.min(right) - left;
                    (!local.is_empty()).then_some((local, *style))
                });
            let code =
                StyledText::new(SharedString::from(line.to_owned())).with_highlights(highlights);
            div()
                .flex_none()
                .min_w_0()
                .w_full()
                .min_h(metrics.scale(LINE_HEIGHT))
                .debug_selector(move || format!("snippet.fill.line.{i}"))
                .child(code)
        })
    }
}

impl ShelluneView {
    fn fill_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fill) = self.snippet_fill.as_ref() else {
            return;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = &event.keystroke.modifiers;
        if !matches!(key, "tab" | "enter" | "space")
            || crate::app::text_field::composing_key(window, key)
        {
            return;
        }
        let active = fill
            .fields
            .iter()
            .position(|field| field.read(cx).focus_handle().is_focused(window));
        if active.is_some_and(|i| fill.fields[i].read(cx).is_composing()) {
            return;
        }
        let secondary = modifiers.number_of_modifiers() == 1 && modifiers.secondary();
        let count = fill.fields.len();
        let on_batch = fill.batch_focus.is_focused(window);
        let next = match key {
            "tab" if modifiers.number_of_modifiers() == u8::from(modifiers.shift) => {
                let total = count + usize::from(fill.offers_batch());
                let index = active.unwrap_or(count);
                if modifiers.shift {
                    (index + total - 1) % total
                } else {
                    (index + 1) % total
                }
            }
            "enter" | "space" if on_batch && (!modifiers.modified() || secondary) => {
                cx.stop_propagation();
                if !event.is_held {
                    self.snippet_fill_to_batch(cx);
                }
                return;
            }
            "enter" if !modifiers.modified() || secondary => {
                cx.stop_propagation();
                if event.is_held {
                    return;
                }
                if let Some(i) = active
                    && !secondary
                    && i + 1 < count
                {
                    i + 1
                } else {
                    self.confirm_snippet_fill(cx);
                    return;
                }
            }
            _ => return,
        };
        if let Some(field) = fill.fields.get(next) {
            window.focus(field.read(cx).focus_handle());
            fill.inputs_scroll.scroll_to_item(next);
        } else if fill.offers_batch() {
            window.focus(&fill.batch_focus);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn variable_inputs(&self, fill: &SnippetFill, height: Pixels, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let words = copy::snippet_vars_for(locale);
        let metrics = self.metrics();
        let inputs = fill
            .variables
            .iter()
            .zip(&fill.fields)
            .enumerate()
            .map(|(index, (var, field))| {
                let name = var.name.clone();
                let missing = value_missing(var, field.read(cx).text());
                let color = if fill.missing == Some(index) && missing {
                    palette::DANGER
                } else {
                    palette::TEXT_SECONDARY
                };
                let mut header = div()
                    .flex()
                    .flex_none()
                    .h(metrics.scale(LINE_HEIGHT))
                    .line_height(metrics.scale(LINE_HEIGHT))
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .id(("fill.name", index))
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .tooltip(components::tooltip(SharedString::from(name.clone())))
                            .font_family(monospace_family())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(color))
                            .child(SharedString::from(name)),
                    );
                if let Some(default) = &var.default {
                    let label = if default.is_empty() {
                        words.fill_optional.to_owned()
                    } else {
                        copy::fill(words.fill_default, &[("value", default)])
                    };
                    let default = default.clone();
                    let field = field.clone();
                    header = header.child(
                        div()
                            .id(("fill.default", index))
                            .debug_selector(move || format!("snippet.fill.default.{index}"))
                            .min_w_0()
                            .max_w(gpui::relative(0.52))
                            .truncate()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .text_size(metrics.caption_size())
                            .tooltip(components::tooltip(SharedString::from(label.clone())))
                            .when(
                                field.read(cx).text() != default && !default.is_empty(),
                                |hint| {
                                    hint.text_color(theme::swatch(palette::ACCENT))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |_, _, window, cx| {
                                            field.update(cx, |field, cx| {
                                                field.replace_all(&default, cx)
                                            });
                                            window.focus(field.read(cx).focus_handle());
                                            cx.notify();
                                        }))
                                },
                            )
                            .child(SharedString::from(label)),
                    );
                } else {
                    header = header.child(
                        components::form_hint(words.fill_required, metrics)
                            .when(missing, |label| label.text_color(theme::swatch(color))),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(header)
                    .child(
                        div()
                            .w_full()
                            .h(metrics.control_height())
                            .debug_selector(move || format!("snippet.fill.field.{index}"))
                            .child(field.clone()),
                    )
            })
            .collect::<Vec<_>>();
        let missing = fill
            .variables
            .iter()
            .zip(&fill.fields)
            .filter(|(v, f)| value_missing(v, f.read(cx).text()))
            .count();
        let state = match missing {
            0 => words.fill_ready.to_owned(),
            1 => words.fill_left_one.to_owned(),
            _ => copy::fill(words.fill_left, &[("count", &missing.to_string())]),
        };
        let scroll = &fill.inputs_scroll;
        div()
            .flex()
            .flex_col()
            .w(gpui::relative(0.39))
            .min_w_0()
            .h(height)
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .flex_none()
                    .h(metrics.compact_control_height())
                    .justify_between()
                    .pr(metrics.space(spacing::SNUG))
                    .child(components::form_section(words.fill_caption, metrics))
                    .child(
                        components::form_hint(state, metrics)
                            .when(missing == 0, |hint| hint.text_color(Tone::Positive.text())),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .child(
                        div()
                            .id("snippet.fill.inputs")
                            .debug_selector(|| "snippet.fill.fields".into())
                            .size_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(metrics.space(spacing::SNUG))
                            .pr(metrics.space(spacing::SNUG))
                            .pl(metrics.space(spacing::HAIRLINE))
                            .py(metrics.space(spacing::HAIRLINE))
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .children(inputs),
                    )
                    .child(scrollbar::bar("snippet.fill.scroll", scroll.clone())),
            )
    }

    fn command_preview(
        &self,
        fill: &SnippetFill,
        preview: &Preview,
        complete: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let metrics = self.metrics();
        let words = copy::snippet_vars_for(locale);
        let ux = copy::ux_for(locale);
        let scroll = &fill.preview_scroll;
        let header = div()
            .flex()
            .w_full()
            .items_center()
            .flex_none()
            .h(metrics.compact_control_height())
            .justify_between()
            .child(components::form_section(words.fill_preview, metrics))
            .when(complete, |header| {
                header.child(self.text_button(
                    "snippet.fill.copy".into(),
                    ux.snippet_copy,
                    Variant::Ghost,
                    cx,
                    |this, cx| {
                        if let Some(fill) = this.snippet_fill.as_ref()
                            && fill.first_missing(cx).is_none()
                        {
                            let text = fill.preview(None, cx).text;
                            if !text.trim().is_empty() {
                                this.copy_text(text, cx);
                            }
                        }
                    },
                ))
            });
        let content = div()
            .id("snippet.fill.preview")
            .debug_selector(|| "snippet.fill.preview".into())
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .pr(metrics.space(spacing::TIGHT))
            .overflow_y_scroll()
            .track_scroll(scroll)
            .font_family(monospace_family())
            .text_size(metrics.label_size())
            .line_height(metrics.scale(LINE_HEIGHT))
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .children(preview.lines(metrics));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(metrics.radius_medium())
                    .p(metrics.space(spacing::SNUG))
                    .bg(theme::swatch(palette::SURFACE_SUNKEN))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(content)
                            .child(scrollbar::bar(
                                "snippet.fill.preview.scroll",
                                scroll.clone(),
                            )),
                    ),
            )
    }

    pub(in crate::app::view) fn snippet_fill_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let fill = self.snippet_fill.as_ref()?;
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::snippet_vars_for(locale);
        let active = fill
            .fields
            .iter()
            .position(|field| field.read(cx).focus_handle().is_focused(window));
        let preview = fill.preview(active, cx);
        if fill.visible_field.replace(active) != active {
            if let Some(i) = active {
                fill.inputs_scroll.scroll_to_item(i);
            }
            if let Some(line) = preview.line {
                fill.preview_scroll.scroll_to_item(line);
            }
        }
        let issue = self.command_fill_issue(fill, cx);
        let missing = fill.first_missing(cx);
        let empty = missing.is_none() && preview.text.trim().is_empty();
        let complete = missing.is_none() && !empty;
        let title = copy::fill(
            if matches!(fill.target, FillTarget::Terminal { execute: true }) {
                strings.fill_title_run
            } else {
                strings.fill_title_insert
            },
            &[("name", &fill.name)],
        );
        let (indicator, hint) = match fill.target {
            FillTarget::Terminal { .. } => {
                let broadcast = fill
                    .terminal
                    .as_ref()
                    .is_some_and(|t| t.broadcast.is_some());
                (
                    if broadcast {
                        Icon::Broadcast
                    } else {
                        Icon::Terminal
                    },
                    self.command_destination(fill.terminal.as_ref(), cx),
                )
            }
            FillTarget::BatchDraft => (Icon::Layers, strings.fill_batch_hint.to_owned()),
            FillTarget::BatchStep(i) => (
                Icon::Layers,
                format!(
                    "{}  ·  {}",
                    copy::fill(strings.step_destination, &[("count", &(i + 1).to_string())]),
                    strings.fill_hint_step
                ),
            ),
        };
        let (header, subtitle) = self.modal_header(
            title,
            None,
            "snippet.fill.close",
            cx,
            Self::close_snippet_fill,
        );
        let target = div()
            .flex()
            .items_center()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(
                if indicator == Icon::Broadcast || issue.is_some() {
                    palette::WARNING
                } else {
                    palette::TEXT_SECONDARY
                },
            ))
            .child(
                div()
                    .id("snippet.fill.target")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .debug_selector(|| "snippet.fill.destination".into())
                    .tooltip(components::tooltip(SharedString::from(hint.clone())))
                    .child(SharedString::from(hint)),
            )
            .when(
                matches!(fill.target, FillTarget::Terminal { .. }),
                |target| target.child(components::form_hint(strings.fill_hint, metrics)),
            );
        let pitch = metrics.control_height()
            + metrics.space(spacing::SNUG + spacing::HAIRLINE)
            + metrics.scale(LINE_HEIGHT);
        let height = pitch * (fill.fields.len().clamp(MIN_ROWS, MAX_ROWS) as f32)
            + metrics.compact_control_height()
            + metrics.space(spacing::TIGHT);
        let inputs = self.variable_inputs(fill, height, cx);
        let code = self.command_preview(fill, &preview, complete, cx);
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .capture_key_down(cx.listener(Self::fill_key))
            .child(target)
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .h(height)
                    .gap(metrics.space(spacing::SNUG))
                    .child(inputs)
                    .child(code),
            )
            .into_any_element();

        let review = shellune_terminal::paste_needs_confirmation(&preview.text);
        let action = match fill.target {
            FillTarget::Terminal { execute: true } => strings.review_run,
            FillTarget::Terminal { execute: false } if review => strings.review_insert,
            FillTarget::Terminal { execute: false } => strings.fill_insert,
            FillTarget::BatchDraft => strings.fill_batch,
            FillTarget::BatchStep(_) => strings.fill_to_step,
        };
        let state = |available| {
            if available {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            }
        };
        let available = complete && issue.is_none();
        let platform = crate::app::nav::Platform::current();
        let shortcut = crate::app::keymap::keystroke_label(
            &format!("{}-enter", platform.keystroke_modifier()),
            platform,
        );
        let confirm = components::compact_button_with_state(
            action,
            Variant::Primary,
            state(available),
            metrics,
        )
        .id("snippet.fill.confirm")
        .debug_selector(|| "snippet.fill.confirm".into())
        .when(!available, |button| {
            button.child(div().debug_selector(|| "snippet.fill.confirm.unavailable".into()))
        })
        .when_some(issue, |button, issue| {
            button.tooltip(components::tooltip(issue))
        })
        .when(issue.is_none(), |button| {
            button
                .tooltip(components::tooltip(format!("{action} ({shortcut})")))
                .on_click(cx.listener(|view, _, _, cx| view.confirm_snippet_fill(cx)))
        });
        let batch = fill.offers_batch().then(|| {
            components::compact_button_with_state(
                strings.fill_batch,
                Variant::Secondary,
                state(complete),
                metrics,
            )
            .id("snippet.fill.batch")
            .debug_selector(|| "snippet.fill.batch".into())
            .track_focus(&fill.batch_focus)
            .focus(super::super::files_focus_ring)
            .tooltip(components::tooltip(strings.fill_batch_hint))
            .on_key_down(cx.listener(Self::fill_key))
            .on_click(cx.listener(|view, _, _, cx| view.snippet_fill_to_batch(cx)))
        });
        let note = if let Some(var) = fill.missing.and_then(|i| fill.variables.get(i)) {
            Some(
                components::form_hint(
                    copy::fill(strings.fill_missing, &[("name", &var.name)]),
                    metrics,
                )
                .text_color(Tone::Danger.text())
                .debug_selector(|| "snippet.fill.missing".into()),
            )
        } else if empty {
            Some(
                components::form_hint(strings.fill_empty, metrics).text_color(Tone::Warning.text()),
            )
        } else {
            issue.map(|reason| {
                components::form_hint(reason, metrics).text_color(Tone::Warning.text())
            })
        };
        let footer = components::modal_footer(metrics)
            .child(div().flex_1().min_w_0().truncate().children(note))
            .child(self.text_button(
                "snippet.fill.cancel".into(),
                strings.fill_cancel,
                Variant::Ghost,
                cx,
                Self::close_snippet_fill,
            ))
            .children(batch)
            .child(confirm);
        Some(self.modal(
            window,
            "snippet.fill",
            FORM_WIDTH,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
        ))
    }
}
