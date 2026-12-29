//! Device-local activity log, filtering and confirmation of destructive clears.

use super::*;

const CONFIRM_TEXT_BASIS: f32 = 248.;
const NO_MATCHES_BASIS: f32 = 220.;
const CALLER_BASIS: f32 = 115.;

impl ShelluneView {
    pub(super) fn mcp_audit_stops(&self, stops: &mut Vec<McpStop>, cx: &gpui::App) {
        stops.push(McpStop::Audit);
        if !self.mcp.audit_open {
            return;
        }
        let shared = self.mcp.shared.borrow();
        if shared.audit_events.is_empty() {
            return;
        }
        stops.extend([
            McpStop::AuditFilter,
            McpStop::AuditOutcome,
            McpStop::AuditHighRisk,
        ]);
        let filter = self.mcp_audit_filter(cx);
        let any = shared
            .audit_events
            .iter()
            .any(|event| filter.matches(event));
        if any {
            stops.extend([McpStop::AuditExportJson, McpStop::AuditExportCsv]);
        }
        if self.mcp.audit_clear_pending.is_some() {
            stops.push(McpStop::AuditClearCancel);
        }
        stops.push(if self.mcp.audit_clear_matches() {
            McpStop::AuditClearConfirm
        } else {
            McpStop::AuditClear
        });
        stops.push(if any {
            McpStop::AuditList
        } else {
            McpStop::AuditReset
        });
    }

    fn mcp_reset_audit_filters(&mut self, cx: &mut Context<Self>) {
        self.mcp
            .audit_filter_field
            .update(cx, |field, cx| field.set_text("", cx));
        self.mcp.audit_outcome_filter = None;
        self.mcp.audit_high_risk_only = false;
        self.mcp.audit_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn mcp_request_audit_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.token_rotate_confirm = false;
        self.mcp.audit_clear_pending = Some(
            self.mcp
                .shared
                .borrow()
                .audit_events
                .iter()
                .map(|event| event.id)
                .collect(),
        );
        self.mcp_focus_setting(McpStop::AuditClearCancel, window, cx);
    }

    pub(super) fn mcp_cancel_audit_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.audit_clear_pending = None;
        self.mcp_focus_setting(McpStop::AuditClear, window, cx);
    }

    /// Recheck the exact ring on activation. Updates can arrive between paint
    /// and the click, including replacements at the ring's capacity.
    fn mcp_confirm_audit_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mcp.audit_open || !self.mcp.audit_clear_matches() {
            self.mcp_focus_setting(McpStop::AuditClearCancel, window, cx);
            return;
        }
        if self.mcp.clear_audit_events() {
            self.mcp.audit_clear_pending = None;
            self.mcp_reset_audit_filters(cx);
            self.mcp_focus_setting(McpStop::Audit, window, cx);
        } else {
            self.mcp_focus_setting(McpStop::AuditClearCancel, window, cx);
        }
        self.broadcast_hub(HubBroadcast::McpUpdated, cx);
    }

    fn mcp_audit_confirm_row(&self, total: usize, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let current = self.mcp.audit_clear_matches();
        let text = if !current {
            ux.audit_changed.to_owned()
        } else if total == 1 {
            ux.audit_confirm_one.to_owned()
        } else {
            copy::fill(ux.audit_confirm, &[("count", &total.to_string())])
        };
        let action = if current {
            self.mcp_control(
                McpStop::AuditClearConfirm,
                components::compact_button(ux.audit_clear_all, Variant::Danger, metrics)
                    .id("settings.mcp.audit.clear.confirm")
                    .debug_selector(|| "settings.mcp.audit.clear.confirm".to_owned()),
                |view, _, window, cx| view.mcp_confirm_audit_clear(window, cx),
                cx,
            )
        } else {
            self.mcp_audit_clear_button(cx)
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .flex_none()
            .debug_selector(|| "settings.mcp.audit.clear.question".to_owned())
            .child(
                div()
                    .flex_grow()
                    .flex_basis(metrics.scale(CONFIRM_TEXT_BASIS))
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(!current, |el| {
                        el.debug_selector(|| "settings.mcp.audit.clear.changed".to_owned())
                    })
                    .child(text),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        self.mcp_control(
                            McpStop::AuditClearCancel,
                            components::compact_button(strings.cancel, Variant::Ghost, metrics)
                                .id("settings.mcp.audit.clear.cancel")
                                .debug_selector(|| "settings.mcp.audit.clear.cancel".to_owned()),
                            |view, _, window, cx| view.mcp_cancel_audit_clear(window, cx),
                            cx,
                        ),
                    )
                    .child(action),
            )
    }

    fn mcp_audit_clear_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.mcp_control(
            McpStop::AuditClear,
            components::compact_button(
                copy::mcp_for(self.workspace.locale()).audit_clear,
                Variant::Ghost,
                self.metrics(),
            )
            .id("settings.mcp.audit.clear")
            .debug_selector(|| "settings.mcp.audit.clear".to_owned()),
            |view, _, window, cx| view.mcp_request_audit_clear(window, cx),
            cx,
        )
    }

    pub(super) fn mcp_audit_section(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let open = self.mcp.audit_open;
        let total_count = self.mcp.shared.borrow().audit_events.len();
        let audit_warning_notice = self
            .mcp
            .audit_read_problem()
            .map(|reason| copy::fill(strings.audit_read_problem, &[("reason", &reason)]))
            .or_else(|| {
                self.mcp
                    .audit_write_warning()
                    .map(|reason| copy::fill(strings.audit_write_warning, &[("reason", &reason)]))
            })
            .map(|msg| self.mcp_notice(Tone::Warning, msg, "settings.mcp.audit.warning"));

        let toggle = self.mcp_control(
            McpStop::Audit,
            Self::mcp_disclosure(
                open,
                strings.audit_label,
                if open { "" } else { ux.audit_short },
                metrics,
            )
            .id("settings.mcp.audit.toggle")
            .debug_selector(|| "settings.mcp.audit.toggle".to_owned())
            .tooltip(components::tooltip(strings.audit_hint)),
            move |view, _, _, cx| {
                view.mcp.audit_open = !open;
                view.mcp.audit_clear_pending = None;
                cx.notify();
            },
            cx,
        );
        let part = Self::mcp_folding_part("settings.mcp.audit", metrics)
            .child(Self::mcp_disclosure_slot(metrics).child(toggle))
            .children(audit_warning_notice);
        if !open {
            return part;
        }
        let part = part.child(
            div()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(strings.audit_hint),
        );
        if total_count == 0 {
            return part.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "settings.mcp.audit.empty".to_owned())
                    .child(SharedString::from(strings.audit_empty)),
            );
        }

        let shared = self.mcp.shared.borrow();
        let total_events = &shared.audit_events;
        let filter = self.mcp_audit_filter(cx);
        let filtered_events: Vec<_> = total_events
            .iter()
            .filter(|ev| filter.matches(ev))
            .collect();

        // Only a search or a filter is answered with a count (R5).
        let narrowed = self.mcp.audit_outcome_filter.is_some()
            || self.mcp.audit_high_risk_only
            || !self
                .mcp
                .audit_filter_field
                .read(cx)
                .text()
                .trim()
                .is_empty();
        let shown = narrowed.then_some((filtered_events.len(), total_count));
        part.child(self.mcp_audit_filters(total_events, cx))
            .child(self.mcp_audit_actions(shown, !filtered_events.is_empty(), cx))
            .when(self.mcp.audit_clear_pending.is_some(), |el| {
                el.child(self.mcp_audit_confirm_row(total_count, cx))
            })
            .child(if filtered_events.is_empty() {
                self.mcp_audit_no_matches(cx)
            } else {
                self.mcp_audit_list(&filtered_events, cx)
            })
    }

    fn mcp_audit_actions(
        &self,
        shown: Option<(usize, usize)>,
        exportable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let mut actions = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "settings.mcp.audit.actions".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .when_some(shown, |line, (shown, total)| {
                        line.debug_selector(|| "settings.mcp.audit.count".to_owned())
                            .child(copy::fill(
                                ux.audit_count,
                                &[("shown", &shown.to_string()), ("total", &total.to_string())],
                            ))
                    }),
            );
        if exportable {
            actions = actions
                .child(
                    self.mcp_control(
                        McpStop::AuditExportJson,
                        components::compact_button(
                            strings.audit_export_json,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("settings.mcp.audit.export_json")
                        .debug_selector(|| "settings.mcp.audit.export_json".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_export_audit_events(false, cx),
                        cx,
                    ),
                )
                .child(
                    self.mcp_control(
                        McpStop::AuditExportCsv,
                        components::compact_button(
                            strings.audit_export_csv,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("settings.mcp.audit.export_csv")
                        .debug_selector(|| "settings.mcp.audit.export_csv".to_owned()),
                        |view, _by_key, _window, cx| view.mcp_export_audit_events(true, cx),
                        cx,
                    ),
                );
        }

        if self.mcp.audit_clear_pending.is_none() {
            actions = actions.child(self.mcp_audit_clear_button(cx));
        }
        actions
    }

    fn mcp_audit_filters(
        &self,
        total_events: &std::collections::VecDeque<McpAuditEvent>,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        let outcomes = [
            None,
            Some(McpAuditOutcome::ReadAllowed),
            Some(McpAuditOutcome::Approved),
            Some(McpAuditOutcome::PolicyApproved),
            Some(McpAuditOutcome::Submitted),
            Some(McpAuditOutcome::PolicySubmitted),
            Some(McpAuditOutcome::CommandSucceeded),
            Some(McpAuditOutcome::PolicyCommandSucceeded),
            Some(McpAuditOutcome::CommandTimedOut),
            Some(McpAuditOutcome::CommandWaitCancelled),
            Some(McpAuditOutcome::CommandUnknown),
            Some(McpAuditOutcome::Denied),
            Some(McpAuditOutcome::Cancelled),
            Some(McpAuditOutcome::TimedOut),
            Some(McpAuditOutcome::Failed),
        ]
        .into_iter()
        .filter(|outcome| {
            outcome.is_none()
                || *outcome == self.mcp.audit_outcome_filter
                || total_events
                    .iter()
                    .any(|event| Some(event.outcome) == *outcome)
        })
        .collect::<Vec<_>>();
        let mut pills = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        for (index, outcome) in outcomes.iter().copied().enumerate() {
            let selected = self.mcp.audit_outcome_filter == outcome;
            let (label, slug) = match outcome {
                Some(value) => (
                    mcp_audit_outcome_style(strings, words, value).0,
                    crate::app::mcp::outcome_wire_str(value),
                ),
                None => (strings.audit_filter_all, "all"),
            };
            let pill = components::segment(label, selected, metrics)
                .id(SharedString::from(format!(
                    "settings.mcp.audit.filter.{slug}"
                )))
                .debug_selector(move || format!("settings.mcp.audit.filter.{slug}"));
            let pill = if selected {
                let next = outcomes[(index + 1) % outcomes.len()];
                let previous = outcomes[(index + outcomes.len() - 1) % outcomes.len()];
                self.mcp_control(
                    McpStop::AuditOutcome,
                    pill,
                    move |view, by_key, window, cx| {
                        if by_key {
                            view.mcp_choose_audit_outcome(next, window, cx);
                        }
                    },
                    cx,
                )
                .on_key_down(cx.listener(
                    move |view, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let target = match event.keystroke.key.as_str() {
                            "left" | "up" => previous,
                            "right" | "down" => next,
                            _ => return,
                        };
                        cx.stop_propagation();
                        view.mcp_choose_audit_outcome(target, window, cx);
                    },
                ))
            } else {
                pill.on_click(cx.listener(move |view, _, window, cx| {
                    view.mcp_choose_audit_outcome(outcome, window, cx);
                }))
            };
            pills = pills.child(pill);
        }
        pills = pills.child(
            self.mcp_control(
                McpStop::AuditHighRisk,
                components::segment(
                    strings.audit_high_risk_only,
                    self.mcp.audit_high_risk_only,
                    metrics,
                )
                .id("settings.mcp.audit.filter.high_risk")
                .debug_selector(|| "settings.mcp.audit.filter.high_risk".to_owned()),
                |view, _, _, cx| {
                    view.mcp.audit_high_risk_only = !view.mcp.audit_high_risk_only;
                    view.mcp.audit_scroll.set_offset(Default::default());
                    cx.notify();
                },
                cx,
            ),
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "settings.mcp.audit.filters".to_owned())
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_w(metrics.scale(MCP_AUDIT_FILTER_MIN_WIDTH))
                    .debug_selector(|| "settings.mcp.audit.filter.query".to_owned())
                    .children(self.mcp_reveal_probe(McpStop::AuditFilter))
                    .child(self.mcp.audit_filter_field.clone()),
            )
            .child(pills)
    }

    fn mcp_audit_no_matches(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        let redesign = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "settings.mcp.audit.no_matches".to_owned())
            .child(
                div()
                    .flex_grow()
                    .flex_basis(metrics.scale(NO_MATCHES_BASIS))
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(strings.audit_no_matches)),
            )
            .child(
                self.mcp_control(
                    McpStop::AuditReset,
                    components::compact_button(
                        redesign.audit_reset_filters,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("settings.mcp.audit.reset_filters")
                    .debug_selector(|| "settings.mcp.audit.reset_filters".to_owned()),
                    |view, _, window, cx| {
                        view.mcp_reset_audit_filters(cx);
                        view.mcp_focus_setting(McpStop::AuditFilter, window, cx);
                    },
                    cx,
                ),
            )
    }

    fn mcp_audit_list(&self, events: &[&McpAuditEvent], cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let now = crate::app::remote::now_unix();
        let list = div()
            .id("settings.mcp.audit.list")
            .debug_selector(|| "settings.mcp.audit.list".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            // The edge is the keyboard's: it is drawn only while the list has the focus.
            .border_1()
            .border_color(theme::clear())
            .pr(crate::app::scrollbar::track_width(metrics))
            .children(
                events
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(idx, event)| self.mcp_audit_row(event, idx, now)),
            );
        self.mcp_readable_list(McpStop::AuditList, list, cx)
    }

    fn mcp_audit_row(&self, event: &McpAuditEvent, idx: usize, now: u64) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let words = copy::tool_policy_ux::tool_policy_for(locale);
        let metrics = self.metrics();
        let (outcome_label, outcome_tone) = mcp_audit_outcome_style(strings, words, event.outcome);
        let duration_label = copy::fill(
            strings.audit_duration_ms,
            &[("ms", &event.duration_ms.to_string())],
        );
        let when_label = copy::relative_time(event.timestamp_unix, now, locale);
        let detail = match (
            event.target_summary.as_deref(),
            event.error_summary.as_deref(),
        ) {
            (Some(target), Some(err)) => Some(format!("{target} · {err}")),
            (Some(target), None) => Some(target.to_owned()),
            (None, Some(err)) => Some(err.to_owned()),
            (None, None) => None,
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .py(metrics.space(spacing::HALF))
            .debug_selector(move || format!("settings.mcp.audit.row.{idx}"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(event.tool_name.clone())),
                    )
                    .child(components::status_words(
                        outcome_label,
                        outcome_tone,
                        metrics,
                    ))
                    .when(event.high_risk, |row| {
                        row.child(components::chip(
                            strings.approval_high_risk,
                            Tone::Danger,
                            metrics,
                        ))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_grow()
                            .flex_basis(metrics.scale(CALLER_BASIS))
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(
                                if event.tool_name == "execute_terminal_command" {
                                    format!("{} · {}", command_reference(event.id), event.caller)
                                } else {
                                    event.caller.clone()
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(format!(
                                "{duration_label} · {when_label}"
                            ))),
                    ),
            )
            .when_some(detail, |row, summary| {
                row.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(if event.error_summary.is_some() {
                            Tone::Danger.text()
                        } else {
                            theme::swatch(palette::TEXT_SECONDARY)
                        })
                        .child(SharedString::from(summary)),
                )
            })
    }

    fn mcp_choose_audit_outcome(
        &mut self,
        outcome: Option<McpAuditOutcome>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mcp.audit_outcome_filter = outcome;
        self.mcp.audit_scroll.set_offset(Default::default());
        self.mcp_focus_setting(McpStop::AuditOutcome, window, cx);
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    /// A filtered activity page showing that Clear affects the entire log.
    /// The fixture is memory-only. No command, file operation or client runs.
    pub fn capture_mcp_audit(&mut self, cx: &mut Context<Self>) {
        self.capture_mcp_settings(false, cx);
        self.mcp.advanced_open = false;
        self.mcp.audit_open = true;
        self.mcp
            .audit_filter_field
            .update(cx, |field, cx| field.set_text("Docs", cx));

        let now = crate::app::remote::now_unix();
        let calls = [
            ("Docs", "list_hosts", McpAuditOutcome::ReadAllowed, false),
            (
                "Client",
                "list_sessions",
                McpAuditOutcome::ReadAllowed,
                false,
            ),
            ("Docs", "create_note", McpAuditOutcome::Approved, false),
            ("Docs", "sftp_delete_path", McpAuditOutcome::Denied, true),
        ];
        {
            let mut shared = self.mcp.shared.borrow_mut();
            for (i, (caller, tool, outcome, high_risk)) in calls.into_iter().enumerate() {
                shared.push_audit_event(McpAuditEvent {
                    id: Uuid::from_u128(i as u128 + 1),
                    timestamp_unix: now.saturating_sub((4 - i as u64) * 60),
                    caller: caller.to_owned(),
                    tool_name: tool.to_owned(),
                    target_summary: high_risk.then(|| "staging · /srv/archive".to_owned()),
                    outcome,
                    duration_ms: 5 + i as u64 * 12,
                    error_summary: None,
                    high_risk,
                });
            }
            self.mcp.audit_clear_pending =
                Some(shared.audit_events.iter().map(|event| event.id).collect());
        }
        self.mcp
            .reveal_settings_stop
            .set(Some(McpStop::AuditClearCancel));
        cx.notify();
    }

    #[must_use = "the capture needs a laid-out audit confirmation"]
    pub fn capture_mcp_audit_ready(&self) -> Result<(), String> {
        let viewport = self.settings_scroll.bounds();
        let list = self.mcp.audit_scroll.bounds();
        if self.mcp_running()
            || self.mcp.shared.borrow().handle.is_some()
            || self.settings_page_id() != ("mcp-server", "mcp-server")
            || !self.mcp.audit_open
            || !self.mcp.audit_clear_matches()
            || list.size.height <= px(0.)
            || list.top() <= viewport.top()
            || list.top() > viewport.bottom() + self.metrics().space(spacing::BASE)
        {
            return Err("the filtered MCP audit confirmation is not visible".to_owned());
        }
        Ok(())
    }
}
