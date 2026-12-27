//! First turn shortcuts. Suggestions prepare an editable question. Nothing is sent until
//! the user submits; attaching without a question is in the composer's attach menu.

use super::*;

/// The empty page offers at most this many ways to start (R6).
const SUGGESTIONS_MAX: usize = 3;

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

    /// The empty conversation: one line, then the suggestions (R6).
    pub(super) fn ai_empty_state(&self, mode: AiSurfaceMode, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        let rows: Vec<_> = self
            .ai_suggested_starts(cx)
            .into_iter()
            .map(|suggestion| {
                let Suggestion {
                    selector,
                    icon,
                    ink,
                    label,
                    tooltip,
                    start,
                } = suggestion;
                self.panel_stop(
                    components::compact_row_frame(ControlState::Resting, false, metrics)
                        .py(metrics.space(spacing::HAIRLINE))
                        .cursor_pointer()
                        .id(selector),
                )
                .debug_selector(move || selector.to_owned())
                .when_some(tooltip, |row, tip| row.tooltip(components::tooltip(tip)))
                .on_click(cx.listener(move |this, _, window, cx| start(this, window, cx)))
                .child(icons::icon(icon, metrics.small_icon_size(), theme::swatch(ink)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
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
            .max_w(metrics.scale(AI_EMPTY_MAX_WIDTH))
            .gap(metrics.space(spacing::HAIRLINE))
            .when(mode.is_fullscreen(), |page| {
                page.py(metrics.space(spacing::LOOSE))
            })
            .debug_selector(|| "ai.empty_chat".to_owned())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(metrics.space(spacing::SNUG))
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(ux.empty_hint),
            )
            .children(rows)
    }
}
