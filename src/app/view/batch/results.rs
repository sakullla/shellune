//! Shared live and stored results. Virtual host rows show a compact summary.
//! The selected host's timeline keeps every command, exit status and timestamp.

use super::*;
use crate::app::batch::HostOutput;
use shellune_core::{BatchRun, BatchRunId, HostRun, StepRun};

#[derive(Clone, Copy)]
pub(super) enum OutputPane {
    Live { update_check: bool },
    History,
}

impl OutputPane {
    fn is_current(self, view: &ShelluneView, run: BatchRunId, host: HostId) -> bool {
        match self {
            Self::Live { .. } => view
                .batch
                .run()
                .is_some_and(|page| page.run().id() == run && page.selected() == Some(host)),
            Self::History => {
                view.batch.stored_open() == Some(run) && view.batch.stored_host() == Some(host)
            }
        }
    }

    fn stderr_only(self, view: &ShelluneView, run: BatchRunId, host: HostId) -> bool {
        let selection = match self {
            Self::Live { .. } => view.batch.ui.run_stderr,
            Self::History => view.batch.ui.history_stderr,
        };
        selection == Some((run, host))
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Live { .. } => "batch.run.output",
            Self::History => "batch.history.output",
        }
    }
}

/// The runner records a generic failure for a non-zero exit. The translated
/// status and timeline already show the code, so keep the space for stderr.
pub(super) fn failure_detail(host: &HostRun) -> Option<&str> {
    let reason = host.detail()?;
    if host.state() == HostState::Failed
        && let Some(code) = reason
            .strip_prefix("the command exited with status ")
            .and_then(|suffix| suffix.parse::<u32>().ok())
        && host
            .steps()
            .iter()
            .any(|step| step.state() == StepState::Failed && step.exit() == Some(code))
    {
        return None;
    }
    Some(reason)
}

pub(super) fn host_status(state: HostState, metrics: Metrics, ux: &UxStrings) -> Div {
    let tone = host_state_tone(state);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF))
        .whitespace_nowrap()
        .text_size(metrics.caption_size())
        .text_color(tone.text())
        .child(components::status_dot(tone, metrics))
        .child(host_state_text(state, ux))
}

pub(super) fn host_identity(target: &BatchTarget, metrics: Metrics) -> Div {
    let label = target.label().to_owned();
    let destination = target.destination();
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .child(
            div()
                .max_w(gpui::relative(0.53))
                .min_w_0()
                .truncate()
                .text_size(metrics.label_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(destination),
        )
}

impl ShelluneView {
    pub(super) fn reveal_batch_run_host(&self, row: Option<usize>) {
        match row {
            None | Some(0) => self
                .batch_run_hosts_scroll
                .scroll_to_item(0, ScrollStrategy::Top),
            Some(index) => self
                .batch_run_hosts_scroll
                .scroll_to_item(index, ScrollStrategy::Center),
        }
    }

    pub(super) fn filter_batch_run(
        &mut self,
        filter: Option<BatchHostFilter>,
        clear_search: bool,
        cx: &mut Context<Self>,
    ) {
        if clear_search {
            self.batch_run_search
                .update(cx, |field, cx| field.set_text("", cx));
        }
        let index = self
            .batch
            .filter_run_hosts(filter, self.batch_run_search.read(cx).text());
        self.reveal_batch_run_host(index);
        cx.notify();
    }

    pub(super) fn batch_step_progress(&self, run: &BatchRun, host: &HostRun) -> String {
        let ux = copy::ux();
        let steps = host.steps();
        let mut text = Vec::new();
        if host.target().starts_at() > 0 {
            text.push(copy::fill(
                ux.batch_from_step,
                &[("step", &(host.target().starts_at() + 1).to_string())],
            ));
        }
        let current = steps
            .iter()
            .find(|step| {
                matches!(
                    step.state(),
                    StepState::Failed
                        | StepState::Interrupted
                        | StepState::Cancelled
                        | StepState::Running
                )
            })
            .or_else(|| steps.iter().find(|step| !step.state().is_successful()));
        if let Some(step) = current {
            let index = step.index() as usize;
            text.push(copy::fill(
                self.batch_label("Step {step} of {total}", "第 {step} / {total} 步"),
                &[
                    ("step", &(index + 1).to_string()),
                    ("total", &steps.len().to_string()),
                ],
            ));
            if let Some(op) = run
                .task()
                .steps()
                .get(index)
                .and_then(shellune_core::BatchStep::operation)
            {
                text.push(self.operation_short_name(op).to_owned());
            }
        } else {
            text.push(copy::fill_count(ux.batch_count_steps, steps.len()));
        }
        if let Some(code) = current.or_else(|| steps.last()).and_then(StepRun::exit) {
            text.push(copy::fill(ux.batch_exit, &[("code", &code.to_string())]));
        }
        text.join(" · ")
    }

    pub(super) fn batch_result_line(
        &self,
        prefix: &'static str,
        index: usize,
        progress: String,
        detail: Option<String>,
        metrics: Metrics,
    ) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .w_full()
            .text_size(metrics.caption_size())
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || format!("{prefix}.steps.{index}"))
                    .child(progress),
            )
            .children(detail.filter(|s| !s.trim().is_empty()).map(|detail| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.summary.{index}"))
                    .child(redact_batch_text(&detail))
            }))
    }

    pub(super) fn batch_timeline_entry(
        &self,
        prefix: &'static str,
        step: &StepRun,
        command: String,
        offsets: String,
    ) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let index = step.index();
        let label = copy::fill(ux.batch_run_step, &[("index", &(index + 1).to_string())]);
        let mut status = step_state_text(step.state(), ux).to_owned();
        if let Some(code) = step.exit() {
            status.push_str(" · ");
            status.push_str(&copy::fill(ux.batch_exit, &[("code", &code.to_string())]));
        }
        div()
            .flex()
            .flex_none()
            .items_start()
            .min_w_0()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .text_size(metrics.caption_size())
            .debug_selector(move || format!("{prefix}.timeline.{index}"))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .font_family(crate::app::terminal::monospace_family())
                    .debug_selector(move || format!("{prefix}.timeline.{index}.command"))
                    .child(redact_batch_text(&command)),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(step_state_tone(step.state()).text())
                    .debug_selector(move || format!("{prefix}.timeline.{index}.state"))
                    .child(status),
            )
            .when(!offsets.is_empty(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(offsets),
                )
            })
    }
}

impl ShelluneView {
    pub(super) fn batch_output_sections(
        &self,
        pane: OutputPane,
        run: BatchRunId,
        host: HostId,
        log: Option<&HostOutput>,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let ux = copy::ux();
        let metrics = self.metrics();
        let prefix = pane.prefix();
        let stderr_only = pane.stderr_only(self, run, host);
        let (expanded, scroll, normal_height, large_height) = match pane {
            OutputPane::Live { .. } => (
                self.batch_output_expanded,
                self.batch.ui.run_output.for_item((run, host, stderr_only)),
                RUN_OUTPUT_HEIGHT,
                RUN_OUTPUT_EXPANDED_HEIGHT,
            ),
            OutputPane::History => (
                self.batch.ui.history_expanded,
                self.batch
                    .ui
                    .history_output
                    .for_item((run, host, stderr_only)),
                OUTPUT_HEIGHT,
                HISTORY_OUTPUT_EXPANDED_HEIGHT,
            ),
        };
        let height = metrics.scale(if expanded {
            large_height
        } else {
            normal_height
        });
        let mut output = div()
            .id(prefix)
            .debug_selector(move || prefix.to_owned())
            .track_scroll(&scroll)
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_y_scroll()
            .gap(metrics.space(spacing::HAIRLINE))
            .p(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY));
        if let Some(dropped) = log.map(HostOutput::dropped).filter(|n| *n > 0) {
            output = output.child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.dropped"))
                    .child(copy::fill_count(ux.batch_run_output_dropped, dropped)),
            );
        }
        let mut copy = Vec::new();
        let mut stderr_count = 0;
        let mut has_stdout = false;
        for line in log.into_iter().flat_map(HostOutput::lines) {
            // The host summary already shows the maintenance probe result.
            if matches!(pane, OutputPane::Live { update_check: true })
                && !line.is_error()
                && line.text.starts_with("SHELLUNE_UPDATES ")
            {
                continue;
            }
            if line.is_error() {
                stderr_count += 1;
            } else {
                has_stdout = true;
                if stderr_only {
                    continue;
                }
            }
            let text = redact_batch_text(&line.text);
            let index = copy.len();
            output = output.child(
                div()
                    .debug_selector(move || format!("{prefix}.line.{index}"))
                    .flex_none()
                    .min_w_0()
                    .whitespace_normal()
                    .when(line.is_error(), |el| {
                        el.text_color(theme::swatch(palette::DANGER))
                    })
                    .child(if text.is_empty() {
                        " ".to_owned()
                    } else {
                        text.clone()
                    }),
            );
            copy.push(text);
        }
        if matches!(pane, OutputPane::History) && log.is_none() {
            let text = self.batch.problem().map_or_else(
                || ux.batch_history_output_unread.to_owned(),
                |problem| {
                    copy::fill(
                        ux.batch_history_output_unread_reason,
                        &[("reason", &redact_batch_text(problem))],
                    )
                },
            );
            output = output
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "batch.history.output.unread".into())
                        .child(text),
                )
                .child(
                    components::compact_button(
                        self.batch_label("Read again", "重新读取"),
                        Variant::Secondary,
                        metrics,
                    )
                    .id("batch.history.output.retry")
                    .debug_selector(|| "batch.history.output.retry".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.batch.stored_open() == Some(run)
                            && this.batch.stored_host() == Some(host)
                        {
                            this.select_stored_host(host, cx);
                        }
                    })),
                );
        } else if copy.is_empty() {
            output = output.child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.empty"))
                    .child(if stderr_only {
                        self.batch_label(
                            "No stderr in the retained output.",
                            "保留的输出中没有 stderr。",
                        )
                    } else {
                        ux.batch_run_output_empty
                    }),
            );
        }
        let body = div()
            .relative()
            .flex_none()
            .min_w_0()
            .w_full()
            .h(height)
            .overflow_hidden()
            .child(output)
            .child(crate::app::scrollbar::bar(
                SharedString::from(format!("{prefix}.scroll")),
                scroll,
            ));
        let mut actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::HALF));
        if stderr_only || (stderr_count > 0 && has_stdout) {
            let tip = if stderr_only {
                self.batch_label("Show all output", "显示全部输出")
            } else {
                self.batch_label("Show and copy only stderr", "仅显示和复制标准错误输出")
            };
            let button = self
                .icon_text_button(
                    SharedString::from(format!("{prefix}.stderr")),
                    if stderr_only {
                        Icon::Check
                    } else {
                        Icon::Filter
                    },
                    format!("stderr · {stderr_count}"),
                    if stderr_only {
                        Variant::Primary
                    } else {
                        Variant::Ghost
                    },
                    cx,
                    move |this, cx| {
                        if !pane.is_current(this, run, host) {
                            return;
                        }
                        let selected = (!stderr_only).then_some((run, host));
                        match pane {
                            OutputPane::Live { .. } => {
                                this.batch.keep_run_selection();
                                this.batch.ui.run_stderr = selected;
                            }
                            OutputPane::History => this.batch.ui.history_stderr = selected,
                        }
                        cx.notify();
                    },
                )
                .tooltip(components::tooltip(tip));
            actions = actions.child(components::tab_button(button));
        }
        if !copy.is_empty() {
            actions = actions.child(self.icon_text_button(
                SharedString::from(format!("{prefix}.copy")),
                Icon::Copy,
                if stderr_only {
                    self.batch_label("Copy stderr", "复制 stderr")
                } else {
                    ux.batch_output_copy
                },
                Variant::Ghost,
                cx,
                move |this, cx| {
                    if !pane.is_current(this, run, host)
                        || pane.stderr_only(this, run, host) != stderr_only
                    {
                        return;
                    }
                    if matches!(pane, OutputPane::Live { .. }) {
                        this.batch.keep_run_selection();
                    }
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.join("\n")));
                    this.toast(Tone::Positive, copy::ux().batch_output_copied, None, cx);
                },
            ));
        }
        actions = actions.child(self.icon_text_button(
            SharedString::from(format!("{prefix}.expand")),
            if expanded {
                Icon::Minimize
            } else {
                Icon::Maximize
            },
            if expanded {
                ux.batch_output_collapse
            } else {
                ux.batch_output_expand
            },
            Variant::Ghost,
            cx,
            move |this, cx| {
                let state = match pane {
                    OutputPane::Live { .. } => {
                        this.batch.keep_run_selection();
                        &mut this.batch_output_expanded
                    }
                    OutputPane::History => &mut this.batch.ui.history_expanded,
                };
                *state = !*state;
                cx.notify();
            },
        ));
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(metrics.space(spacing::TIGHT))
            .child(components::section_label(ux.batch_run_output, metrics))
            .child(actions);
        (heading, body)
    }
}

/// Mouse-down and mouse-up can straddle a filter, a new request or a new run.
/// The identity contains no command, fingerprint or other connection details.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TrustRequest {
    run: BatchRunId,
    host: HostId,
    revision: u64,
}

impl TrustRequest {
    pub(super) fn new(page: &BatchRunPage, host: HostId) -> Self {
        Self {
            run: page.run().id(),
            host,
            revision: page.question_revision(host),
        }
    }

    pub(super) fn button_id(self, name: &'static str) -> SharedString {
        SharedString::from(format!(
            "{name}.{}.{}.{}",
            self.run, self.host, self.revision
        ))
    }
}

pub(super) enum TrustAction {
    Accept,
    Decline,
    VerifyChange,
}

impl ShelluneView {
    pub(super) fn answer_batch_trust(
        &mut self,
        request: TrustRequest,
        action: TrustAction,
        cx: &mut Context<Self>,
    ) {
        use crate::app::batch::BatchQuestion;
        if !self.batch.view().is_active_run() || self.batch.review.is_some() {
            return;
        }
        let Some(page) = self.batch.run() else { return };
        let host = request.host;
        if TrustRequest::new(page, host) != request {
            return;
        }
        let Some(question) = page.question(host) else {
            return;
        };
        let answered = match (action, question) {
            (TrustAction::Decline, _) => self.batch.answer_trust(host, false),
            (
                TrustAction::VerifyChange,
                BatchQuestion::HostKey {
                    previous: Some(_),
                    label,
                    fingerprint,
                    ..
                },
            ) if page.selected() == Some(host) => {
                self.batch.confirm_changed_key(host, label, fingerprint)
            }
            (
                TrustAction::Accept,
                BatchQuestion::HostKey { previous: None, .. } | BatchQuestion::ProxyCommand { .. },
            ) => self.batch.answer_trust(host, true),
            _ => return,
        };
        if answered {
            self.batch.retire_answered_question(host);
            self.watch_batch(cx);
        }
        cx.notify();
    }
}
