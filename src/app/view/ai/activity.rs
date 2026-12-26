//! A single activity disclosure per assistant turn. The plan describes work
//! ahead, while stored records own the actual outcomes and redacted details.

use super::*;
use shellune_storage::AiPlanStep;
use std::collections::HashMap;

const MIN_TOOL_LABEL_WIDTH: f32 = 74.0;

pub(super) fn tool_label(name: &str, locale: copy::Locale) -> &str {
    let description = super::super::mcp::mcp_tool_description(locale, name);
    if description.is_empty() {
        name
    } else {
        description
    }
}

/// Whether the tool itself finished. An accepted submission doesn't tell us
/// whether the command exited successfully. Always show the record's detailed
/// status instead of inferring a command result from this lifecycle field.
pub(super) fn plan_status(status: &str) -> AiPlanStepStatus {
    match status {
        "ok" | "submitted" | "command_unknown" | "command_timed_out" | "command_wait_cancelled" => {
            AiPlanStepStatus::Completed
        }
        "denied" | AI_TOOL_STATUS_POLICY_DENIED => AiPlanStepStatus::Denied,
        "cancelled" | "skipped" => AiPlanStepStatus::Skipped,
        _ => AiPlanStepStatus::Failed,
    }
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    Record(usize, &'a AiStoredToolRecord),
    Step(&'a AiPlanStep),
}

impl<'a> Entry<'a> {
    fn name(&self) -> &'a str {
        match self {
            Self::Record(_, r) => &r.tool_name,
            Self::Step(step) => &step.tool_name,
        }
    }

    fn status(&self, locale: copy::Locale, live: bool) -> (&'static str, Tone) {
        let ai = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let plan = copy::workbench_ux::workbench_ux_for(locale);
        let policy = copy::tool_policy_ux::tool_policy_for(locale);
        match self {
            Self::Record(_, r) => match r.status.as_str() {
                "ok" => (ai.tool_status_ok, Tone::Positive),
                "submitted" => (ux.tool_submitted, Tone::Info),
                "command_unknown" => (policy.command_unknown, Tone::Warning),
                "command_timed_out" => (ux.tool_wait_timeout, Tone::Warning),
                "command_wait_cancelled" => (ux.tool_wait_stopped, Tone::Warning),
                "denied" => (ai.tool_status_denied, Tone::Warning),
                AI_TOOL_STATUS_POLICY_DENIED => (policy.tool_status_policy_denied, Tone::Danger),
                "cancelled" => (ai.tool_status_cancelled, Tone::Neutral),
                "skipped" => (plan.ai_plan_step_skipped, Tone::Neutral),
                "error" | "failed" => (ai.tool_status_error, Tone::Danger),
                _ => (ux.tool_unknown, Tone::Warning),
            },
            Self::Step(step) => match step.status {
                AiPlanStepStatus::Completed => (plan.ai_plan_step_completed, Tone::Positive),
                AiPlanStepStatus::Denied => (ai.tool_status_denied, Tone::Warning),
                AiPlanStepStatus::Failed => (plan.ai_plan_step_failed, Tone::Danger),
                AiPlanStepStatus::Skipped => (plan.ai_plan_step_skipped, Tone::Neutral),
                _ if !live => (ux.tool_ended, Tone::Neutral),
                AiPlanStepStatus::AwaitingApproval => (plan.ai_plan_step_awaiting, Tone::Warning),
                AiPlanStepStatus::Running => (plan.ai_plan_step_running, Tone::Accent),
                AiPlanStepStatus::Pending => (plan.ai_plan_step_pending, Tone::Neutral),
            },
        }
    }
}

/// Old records have no call ID. Reconcile *counts* by tool and outcome, never
/// borrow a title or arguments from a plan by position. A recorded outcome
/// displaces only one settled step. Keep repeated calls and every unexecuted
/// step. Older clients marked uncertain command results as failed steps.
fn activity_entries<'a>(
    records: &'a [AiStoredToolRecord],
    plan: Option<&'a AiExecutionPlan>,
) -> Vec<Entry<'a>> {
    let mut entries: Vec<_> = records
        .iter()
        .enumerate()
        .map(|(i, r)| Entry::Record(i, r))
        .collect();
    let Some(plan) = plan else { return entries };
    let mut counts = HashMap::<_, usize>::new();
    let mut uncertain = HashMap::<_, usize>::new();
    for record in records {
        let status = plan_status(&record.status);
        if status == AiPlanStepStatus::Completed && record.status != "ok" {
            *uncertain.entry(record.tool_name.as_str()).or_default() += 1;
        } else {
            *counts
                .entry((record.tool_name.as_str(), status))
                .or_default() += 1;
        }
    }
    for step in &plan.steps {
        let name = step.tool_name.as_str();
        let count = counts.entry((name, step.status)).or_default();
        if *count > 0 {
            *count -= 1;
        } else if matches!(
            step.status,
            AiPlanStepStatus::Completed | AiPlanStepStatus::Failed
        ) && let Some(remaining) = uncertain.get_mut(name)
            && *remaining > 0
        {
            *remaining -= 1;
        } else {
            entries.push(Entry::Step(step));
        }
    }
    entries
}

#[derive(Clone, Copy)]
enum Turn {
    Live(u64),
    Saved { index: usize, id: u64 },
}

impl Turn {
    fn live(self) -> bool {
        matches!(self, Self::Live(_))
    }

    fn prefix(self) -> String {
        match self {
            Self::Live(_) => "ai.stream".into(),
            Self::Saved { index, .. } => format!("ai.msg.{index}"),
        }
    }

    fn plan_id(self) -> String {
        if self.live() {
            "ai.plan".into()
        } else {
            format!("{}.plan", self.prefix())
        }
    }
}

fn visible_target(record: &AiStoredToolRecord) -> Option<&str> {
    record
        .target
        .as_deref()
        .map(str::trim)
        .filter(|target| !target.is_empty() && uuid::Uuid::try_parse(target).is_err())
}

fn disclosure_icon(expanded: bool) -> Icon {
    if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    }
}

fn status_word(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .max_w_full()
        .gap(metrics.scale(spacing::HAIRLINE))
        .text_size(metrics.caption_size())
        .text_color(if tone == Tone::Positive {
            theme::swatch(palette::TEXT_SECONDARY)
        } else {
            tone.text()
        })
        .child(components::status_dot(tone, metrics))
        .child(div().min_w_0().whitespace_nowrap().child(label.into()))
}

impl ShelluneView {
    pub(super) fn ai_live_activity(
        &self,
        stream: &AiStreamState,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let entries = activity_entries(&stream.tool_records, stream.plan.as_ref());
        let can_cancel = !stream.cancel_remaining_requested && entries.iter().any(|entry| {
            matches!(entry, Entry::Step(step) if matches!(step.status, AiPlanStepStatus::Pending | AiPlanStepStatus::AwaitingApproval))
        });
        // A small pending batch is useful when deciding whether to let it run.
        // Long lists stay out of the way until the user opens them.
        let expanded = stream
            .plan_expanded
            .unwrap_or(can_cancel && entries.len() <= 3);
        self.ai_activity(
            Turn::Live(stream.request_id),
            &stream.conversation_id,
            &entries,
            expanded,
            can_cancel,
            cx,
        )
    }

    pub(super) fn ai_saved_activity(
        &self,
        conversation: &str,
        index: usize,
        id: u64,
        message: &AiHistoryMessage,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if message.tool_records.is_empty() && message.plan.is_none() {
            return None;
        }
        let entries = activity_entries(&message.tool_records, message.plan.as_ref());
        let expanded = self
            .ai_panel
            .plan_cards_expanded
            .get(&(conversation.to_owned(), id))
            .copied()
            .unwrap_or(false);
        self.ai_activity(
            Turn::Saved { index, id },
            conversation,
            &entries,
            expanded,
            false,
            cx,
        )
    }

    fn ai_activity(
        &self,
        turn: Turn,
        conversation: &str,
        entries: &[Entry<'_>],
        expanded: bool,
        can_cancel: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if entries.is_empty() {
            return None;
        }
        if entries.len() == 1 && matches!(entries[0], Entry::Record(..)) {
            return Some(self.ai_activity_row(turn, conversation, entries[0], cx));
        }
        if entries.len() == 1 && turn.live() {
            // A lone pending call is already named in the live status or approval.
            return None;
        }
        let locale = self.workspace.locale();
        let metrics = self.metrics();
        let ux = copy::ai_ux::ai_ux_for(locale);
        let words = copy::workbench_ux::workbench_ux_for(locale);
        let id = turn.plan_id();
        let title = if entries.len() == 1 {
            ux.tool_one_step.to_owned()
        } else if entries.iter().any(|entry| matches!(entry, Entry::Step(_))) {
            copy::fill_count(ux.tool_steps, entries.len())
        } else {
            copy::fill_count(ux.tool_calls, entries.len())
        };
        let mut states: Vec<(&str, Tone, usize)> = Vec::new();
        for entry in entries {
            let (label, tone) = entry.status(locale, turn.live());
            if tone == Tone::Positive {
                continue;
            }
            if let Some((_, _, count)) = states.iter_mut().find(|(s, _, _)| *s == label) {
                *count += 1;
            } else {
                states.push((label, tone, 1));
            }
        }
        let toggle = format!("{id}.toggle");
        let card = format!("{id}.card");
        let conv = conversation.to_owned();
        let mut summary = div()
            .id(SharedString::from(toggle.clone()))
            .debug_selector(move || toggle.clone())
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::NARROW))
            .min_h(metrics.compact_control_height())
            .min_w_0()
            .max_w_full()
            .rounded(px(radius::SMALL))
            .px(metrics.scale(spacing::HAIRLINE))
            .cursor_pointer()
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(if expanded {
                ux.tool_hide_details
            } else {
                ux.tool_details
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                match turn {
                    Turn::Live(request) => {
                        if let Some(stream) = this
                            .ai_panel
                            .streams
                            .get_mut(&conv)
                            .filter(|s| s.request_id == request)
                        {
                            stream.plan_expanded = Some(!expanded);
                        }
                    }
                    Turn::Saved { id, .. } => {
                        this.ai_panel
                            .plan_cards_expanded
                            .insert((conv.clone(), id), !expanded);
                    }
                }
                cx.notify();
            }))
            .child(
                icons::icon(
                    disclosure_icon(expanded),
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )
                .flex_none(),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(title),
            );
        if states.is_empty() {
            summary = summary.child(
                icons::icon(
                    Icon::Check,
                    metrics.small_icon_size(),
                    Tone::Positive.text(),
                )
                .flex_none(),
            );
        }

        let mut header = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(summary);
        for (label, tone, count) in states {
            let text = if count == 1 {
                label.to_owned()
            } else {
                copy::fill(
                    ux.tool_status_total,
                    &[("count", &count.to_string()), ("state", label)],
                )
            };
            header = header.child(status_word(text, tone, metrics));
        }
        if can_cancel {
            let cancel = format!("{id}.cancel_remaining");
            let conv = conversation.to_owned();
            header = header.child(div().flex_1()).child(
                components::compact_button(
                    words.ai_plan_cancel_remaining,
                    Variant::Secondary,
                    metrics,
                )
                .flex_none()
                .id(SharedString::from(cancel.clone()))
                .debug_selector(move || cancel.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Turn::Live(request) = turn
                        && this
                            .ai_panel
                            .streams
                            .get(&conv)
                            .is_some_and(|s| s.request_id == request)
                    {
                        this.ai_cancel_remaining_plan(&conv, cx);
                    }
                })),
            );
        }
        let mut activity = div()
            .debug_selector(move || card.clone())
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .text_size(metrics.caption_size())
            .child(header);
        if expanded {
            let mut list = div()
                .flex()
                .flex_none()
                .flex_col()
                .w_full()
                .min_w_0()
                .border_l_1()
                .border_color(theme::swatch(palette::BORDER))
                .pl(metrics.scale(spacing::NARROW));
            for (index, entry) in entries.iter().enumerate() {
                let step_id = format!("{id}.step.{index}");
                list = list.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || step_id.clone())
                        .child(self.ai_activity_row(turn, conversation, *entry, cx)),
                );
            }
            activity = activity.child(list);
        } else {
            // Stopping a wait only stops observation. Explain the remaining
            // uncertainty even when the user has not expanded the group.
            if entries
                .iter()
                .any(|entry| matches!(entry, Entry::Record(_, record) if wait_stopped(record)))
            {
                activity = activity.child(wait_notice(&id, locale, metrics));
            }
            // Do not hide the reason when the policy blocks a call.
            for entry in entries {
                if let Entry::Record(i, record) = entry
                    && let Some(reason) =
                        policy_reason(record, &format!("{}.tool.{i}", turn.prefix()), metrics)
                {
                    activity = activity.child(reason);
                }
            }
        }
        Some(activity)
    }

    fn ai_activity_row(
        &self,
        turn: Turn,
        conversation: &str,
        entry: Entry<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let (state, tone) = entry.status(locale, turn.live());
        let name = entry.name();
        let label = tool_label(name, locale);
        let row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .w_full()
            .min_h(metrics.compact_control_height())
            .px(metrics.scale(spacing::HAIRLINE))
            .gap(metrics.scale(spacing::NARROW))
            .rounded(px(radius::SMALL))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY));
        let Entry::Record(index, record) = entry else {
            return row
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .whitespace_normal()
                        .child(SharedString::new(label)),
                )
                .child(status_word(state, tone, metrics));
        };

        let conv = conversation.to_owned();
        let open = match turn {
            Turn::Live(_) => self
                .ai_panel
                .streams
                .get(conversation)
                .is_some_and(|s| s.tool_cards_expanded.contains(&index)),
            Turn::Saved { id, .. } => self
                .ai_panel
                .tool_cards_expanded
                .get(&(conv.clone(), id, index))
                .copied()
                .unwrap_or(false),
        };
        let key = format!("{}.tool.{index}", turn.prefix());
        let toggle = format!("{key}.toggle");
        let selector = key.clone();
        let target = visible_target(record);
        let heading = target.map_or_else(|| label.to_owned(), |t| format!("{label} · {t}"));
        let tooltip = copy::fill(strings.tool_card_title, &[("tool", name)]);
        let detail = record
            .target
            .as_deref()
            .filter(|s| !s.is_empty())
            .map_or_else(|| name.to_owned(), |t| format!("{name} · {t}"));
        let mut card = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .debug_selector(move || selector.clone())
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                row.id(SharedString::from(toggle.clone()))
                    .debug_selector(move || toggle.clone())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .tooltip(components::tooltip(tooltip))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match turn {
                            Turn::Live(request) => {
                                if let Some(stream) = this
                                    .ai_panel
                                    .streams
                                    .get_mut(&conv)
                                    .filter(|s| s.request_id == request)
                                    && !stream.tool_cards_expanded.remove(&index)
                                {
                                    stream.tool_cards_expanded.insert(index);
                                }
                            }
                            Turn::Saved { id, .. } => {
                                this.ai_panel
                                    .tool_cards_expanded
                                    .insert((conv.clone(), id, index), !open);
                            }
                        }
                        cx.notify();
                    }))
                    .child(
                        icons::icon(
                            disclosure_icon(open),
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )
                        .flex_none(),
                    )
                    .child(
                        div()
                            .min_w(metrics.scale(MIN_TOOL_LABEL_WIDTH))
                            .flex_1()
                            .truncate()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(components::line_text(heading)),
                    )
                    .when(record.redacted, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .child(strings.tool_redacted_badge),
                        )
                    })
                    .child(status_word(state, tone, metrics))
                    .when_some(record.duration_ms, |row, ms| {
                        row.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(block_duration(Duration::from_millis(ms))),
                        )
                    }),
            );
        card = card.children(policy_reason(record, &key, metrics));
        if wait_stopped(record) {
            card = card.child(wait_notice(&key, locale, metrics));
        }
        if open {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .font_family(crate::app::terminal::monospace_family())
                    .child(detail),
            );
            if let Some(input) = record.input_summary.as_ref() {
                card = card.child(self.ai_tool_io_section(
                    &key,
                    "input",
                    strings.tool_input_label,
                    ux.tool_copy_input,
                    input,
                    cx,
                ));
            }
            if let Some(result) = record
                .result_summary
                .as_ref()
                .filter(|_| record.status != AI_TOOL_STATUS_POLICY_DENIED)
            {
                card = card.child(self.ai_tool_io_section(
                    &key,
                    "result",
                    strings.tool_result_label,
                    ux.tool_copy_result,
                    result,
                    cx,
                ));
            }
        }
        card
    }
}

fn wait_stopped(record: &AiStoredToolRecord) -> bool {
    matches!(
        record.status.as_str(),
        "command_timed_out" | "command_wait_cancelled"
    )
}

fn wait_notice(key: &str, locale: copy::Locale, metrics: Metrics) -> Div {
    let selector = format!("{key}.waiting_ended");
    div()
        .debug_selector(move || selector.clone())
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::WARNING))
        .child(copy::ai_ux::ai_ux_for(locale).command_may_run)
}

fn policy_reason(record: &AiStoredToolRecord, key: &str, metrics: Metrics) -> Option<Div> {
    if record.status != AI_TOOL_STATUS_POLICY_DENIED {
        return None;
    }
    let reason = record.result_summary.as_ref()?;
    let id = format!("{key}.policy_reason");
    Some(
        div()
            .w_full()
            .flex_none()
            .min_w_0()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .whitespace_normal()
            .debug_selector(move || id.clone())
            .child(SharedString::new(reason.as_str())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(tool: &str, status: &str) -> AiStoredToolRecord {
        AiStoredToolRecord {
            tool_name: tool.to_owned(),
            status: status.to_owned(),
            input_summary: None,
            result_summary: None,
            target: None,
            redacted: false,
            duration_ms: None,
        }
    }

    fn step(tool: &str, status: AiPlanStepStatus) -> AiPlanStep {
        AiPlanStep {
            call_id: None,
            tool_name: tool.to_owned(),
            status,
            title: "private argument".into(),
            summary: None,
        }
    }

    #[test]
    fn repeated_calls_replace_one_matching_result_each_and_keep_unexecuted_steps() {
        use AiPlanStepStatus::*;
        let plan = AiExecutionPlan {
            steps: vec![
                step("read", Completed),
                step("read", Completed),
                step("read", Failed),
                step("read", Running),
                step("open", AwaitingApproval),
                step("write", Denied),
                step("write", Skipped),
            ],
            ..Default::default()
        };
        let records = [
            result("read", "ok"),
            result("read", "ok"),
            result("read", "error"),
            result("write", AI_TOOL_STATUS_POLICY_DENIED),
        ];
        let entries = activity_entries(&records, Some(&plan));
        assert_eq!(entries.len(), plan.steps.len());
        for (n, entry) in entries.iter().take(records.len()).enumerate() {
            assert!(matches!(entry, Entry::Record(i, r) if *i == n && **r == records[n]));
        }
        for (entry, state) in entries[4..]
            .iter()
            .zip([Running, AwaitingApproval, Skipped])
        {
            assert!(matches!(entry, Entry::Step(step) if step.status == state));
        }
    }

    #[test]
    fn a_legacy_failed_step_does_not_contradict_a_command_with_an_unknown_exit() {
        use AiPlanStepStatus::*;
        for status in [
            "command_unknown",
            "command_timed_out",
            "command_wait_cancelled",
            "submitted",
        ] {
            for previous in [Completed, Failed] {
                let records = [
                    result("command", status),
                    result("command", "ok"),
                    result("command", "error"),
                ];
                let plan = AiExecutionPlan {
                    steps: vec![
                        step("command", Failed),
                        step("command", previous),
                        step("command", Completed),
                    ],
                    ..Default::default()
                };
                let entries = activity_entries(&records, Some(&plan));
                assert_eq!(entries.len(), 3);
                let (_, tone) = entries[0].status(copy::Locale::English, false);
                assert!(matches!(tone, Tone::Warning | Tone::Info));
                assert_eq!(
                    entries[1].status(copy::Locale::Chinese, false).1,
                    Tone::Positive
                );
                assert_eq!(
                    entries[2].status(copy::Locale::Chinese, false).1,
                    Tone::Danger
                );
            }
        }
    }

    #[test]
    fn a_missing_record_does_not_borrow_an_unrelated_outcome() {
        let records = [result("command", "command_unknown")];
        let plan = AiExecutionPlan {
            steps: vec![
                step("read", AiPlanStepStatus::Failed),
                step("command", AiPlanStepStatus::Pending),
            ],
            ..Default::default()
        };
        let entries = activity_entries(&records, Some(&plan));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].name(), "read");
        assert_eq!(
            entries[2].status(copy::Locale::English, false).1,
            Tone::Neutral
        );
    }
}
