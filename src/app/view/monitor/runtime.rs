//! Service status and confirmed service actions.

use super::*;

const SERVICE_ACTIONS_WIDTH: f32 = 295.0;
const SERVICE_STATE_WIDTH: f32 = 100.0;
impl ShelluneView {
    // -----------------------------------------------------------------------
    // System Services Tab (R9, R10)
    // -----------------------------------------------------------------------

    pub(super) fn monitor_services_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let state = self.monitor.get(session_id);
        let local = kind == MonitorSourceKind::Local;

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "monitor.services".to_owned());

        let service_priv = state.map(|s| s.service_privilege).unwrap_or_default();
        let narrow = self.monitor_surface_width(metrics) < metrics.scale(MONITOR_NARROW_WIDTH);
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            let mut top_row = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_1()
                        .min_w(metrics.scale(MONITOR_FILTER_MIN_WIDTH))
                        .debug_selector(|| "monitor.services.filter".to_owned())
                        .child(field.clone()),
                );
            if !local {
                let user_label = if narrow {
                    ux.privilege_user_short
                } else {
                    ux.privilege_user
                };
                let sudo_label = if narrow {
                    PRIVILEGE_SUDO_SHORT
                } else {
                    ux.privilege_sudo
                };
                let mut choices = div()
                    .id("monitor.services.priv.group")
                    .debug_selector(|| "monitor.services.priv.group".to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .tooltip(components::tooltip(ux.privilege_hint));
                for (privilege, label, tag) in [
                    (ServicePrivilege::CurrentUser, user_label, "user"),
                    (ServicePrivilege::Sudo, sudo_label, "sudo"),
                ] {
                    let chip = monitor_choice(
                        format!("monitor.services.priv.{tag}"),
                        label,
                        service_priv == privilege,
                        metrics,
                    )
                    .when(narrow, |chip| chip.px(metrics.space(spacing::HAIRLINE)));
                    let busy = state.is_some_and(|st| st.service_action_busy);
                    choices = choices.child(
                        chip.when(busy, |chip| chip.opacity(0.45).cursor_default())
                            .when(!busy, |chip| {
                                self.monitor_stop(chip).on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        let st =
                                            view.monitor.ensure(session_id, &view.monitor_prefs);
                                        if st.service_privilege != privilege
                                            && !st.service_action_busy
                                        {
                                            st.service_privilege = privilege;
                                            st.pending_confirm = None;
                                            st.service_notice = None;
                                            cx.notify();
                                        }
                                    },
                                ))
                            }),
                    );
                }
                top_row = top_row.child(choices);
            }
            root = root.child(top_row);
        }

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(4, metrics));
        };

        let wide = self.monitor_two_columns(metrics);
        let active_filter = st.service_state_filter;
        let (total, active_count, failed_count) = st.service_state_counts();
        let mut filter_chips = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.services.filters".to_owned());
        for filter in ServiceFilterState::ALL {
            let (name, count) = match filter {
                ServiceFilterState::All => (wb.monitor_services_filter_all, total),
                ServiceFilterState::Active => (wb.monitor_services_filter_active, active_count),
                ServiceFilterState::Failed => (wb.monitor_services_filter_failed, failed_count),
            };
            let label = if st.services.data().is_some() {
                format!("{name} {count}")
            } else {
                name.to_owned()
            };
            let active = filter == active_filter;
            let sel = format!("monitor.services.filter.{}", filter.id());
            let chip = self
                .monitor_stop(
                    monitor_choice(sel, label, active, metrics)
                        .when(narrow, |chip| chip.px(metrics.space(spacing::HAIRLINE))),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.service_state_filter = filter;
                    st.services_scroll.handle(fullscreen).scroll_to_item(0);
                    cx.notify();
                }));
            filter_chips = filter_chips.child(chip);
        }

        let overview = match &st.services {
            MonitorModuleStatus::NotProbed => {
                root = root.child(filter_chips);
                if connected && st.last_error.is_none() {
                    return root.child(monitor_waiting(st, 4, ux, metrics));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                root = root.child(filter_chips);
                return root.child(self.monitor_module_degraded_card(
                    "monitor.services.unavailable",
                    wb.monitor_services_unavailable,
                    reason,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                root = root.child(filter_chips);
                return root.child(self.monitor_module_degraded_card(
                    "monitor.services.error",
                    wb.monitor_services_unavailable,
                    detail,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Available(overview) => overview,
        };

        let manager = overview.manager;
        root = root.child(
            div()
                .flex()
                .flex_none()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(filter_chips)
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "monitor.services.summary".to_owned())
                        .child(manager.label()),
                ),
        );

        if let Some((tone, msg)) = st.service_notice.as_ref() {
            root = root.child(
                monitor_notice_strip(*tone, msg, metrics)
                    .debug_selector(|| "monitor.services.notice".to_owned()),
            );
        }

        let connected = connected && !st.sample_predates_connection(MonitorTab::Services);
        let can_act = connected && !st.service_action_busy;
        let services = st.filtered_services();
        if services.len() > MAX_PROCESS_ROWS {
            root = root.child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "monitor.services.cap".to_owned())
                    .child(copy::fill(
                        ux.process_cap,
                        &[
                            ("shown", &MAX_PROCESS_ROWS.to_string()),
                            ("total", &services.len().to_string()),
                        ],
                    )),
            );
        }
        let mut list = div()
            .id("monitor.services.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.services_scroll.handle(fullscreen))
            .debug_selector(|| "monitor.services.list".to_owned());

        if services.is_empty() {
            list = list.child(monitor_empty_row(wb.monitor_services_empty, metrics));
        } else {
            for (idx, svc) in services.into_iter().take(MAX_PROCESS_ROWS).enumerate() {
                let mut actions = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .when(wide, |row| {
                        row.w(metrics.scale(SERVICE_ACTIONS_WIDTH)).flex_none()
                    })
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(move || format!("monitor.service.actions.{idx}"));

                let lifecycle: &[ServiceAction] = match svc.state {
                    ServiceState::Active | ServiceState::Activating => &[
                        ServiceAction::Restart,
                        ServiceAction::Reload,
                        ServiceAction::Stop,
                    ],
                    _ => &[ServiceAction::Start, ServiceAction::Restart],
                };
                for &action in lifecycle {
                    if !action.supported_by(manager) {
                        continue;
                    }
                    let unit = svc.name.clone();
                    let label = service_action_label(action, ux);
                    let sel = format!("monitor.service.{}.{idx}", action.id());
                    actions = actions.child(
                        components::compact_button(label, Variant::Ghost, metrics)
                            .px(metrics.space(spacing::TIGHT))
                            .id(SharedString::from(sel.clone()))
                            .debug_selector(move || sel.clone())
                            .when(!can_act, |b| b.opacity(0.45).cursor_default())
                            .when(can_act, |b| {
                                self.monitor_stop(b)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.monitor_request_service_action(
                                            session_id,
                                            manager,
                                            action,
                                            unit.clone(),
                                            cx,
                                        );
                                    }))
                            }),
                    );
                }

                if manager == ServiceManagerKind::Systemd {
                    let unit = svc.name.clone();
                    actions = actions.child(
                        components::compact_button(ux.action_logs, Variant::Ghost, metrics)
                            .px(metrics.space(spacing::TIGHT))
                            .id(SharedString::from(format!("monitor.service.logs.{idx}")))
                            .tooltip(components::tooltip(wb.monitor_services_view_logs))
                            .debug_selector(move || format!("monitor.service.logs.{idx}"))
                            .when(!connected, |b| b.opacity(0.45).cursor_default())
                            .when(connected, |b| {
                                self.monitor_stop(b)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.monitor_open_service_logs(session_id, kind, &unit, cx);
                                    }))
                            }),
                    );
                }
                if self.ai_enabled {
                    let svc_for_ai = svc.clone();
                    actions = actions.child(
                        self.monitor_stop(
                            components::icon_only_button(Icon::Sparkle, metrics)
                                .id(SharedString::from(format!("monitor.service.ask_ai.{idx}"))),
                        )
                        .debug_selector(move || format!("monitor.service.ask_ai.{idx}"))
                        .tooltip(components::tooltip(wb.monitor_ask_ai_service))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_ask_ai_about_service(
                                session_id,
                                kind,
                                manager,
                                &svc_for_ai,
                                cx,
                            );
                        })),
                    );
                }
                let (label, tone) = match svc.state {
                    ServiceState::Active => (wb.monitor_services_filter_active, Tone::Positive),
                    ServiceState::Failed => (wb.monitor_services_filter_failed, Tone::Danger),
                    ServiceState::Inactive => (ux.state_inactive, Tone::Neutral),
                    ServiceState::Activating => (ux.state_starting, Tone::Warning),
                    ServiceState::Deactivating => (ux.state_stopping, Tone::Warning),
                    ServiceState::Other => (ux.state_other, Tone::Neutral),
                };
                let mut detail = svc.name.clone();
                if !svc.description.trim().is_empty() {
                    detail.push_str(" · ");
                    detail.push_str(&svc.description);
                }
                detail.push_str(" · ");
                detail.push_str(svc.state.label());
                if !svc.sub_state.is_empty() && svc.sub_state != svc.state.label() {
                    detail.push_str(" / ");
                    detail.push_str(&svc.sub_state);
                }
                if let Some(pid) = svc.pid {
                    detail.push_str(&format!(" · PID {pid}"));
                }
                let identity = div()
                    .id(("monitor.service.identity", idx))
                    .debug_selector(move || format!("monitor.service.identity.{idx}"))
                    .flex()
                    .min_w_0()
                    .when(wide, |row| row.flex_1())
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .tooltip(components::tooltip(detail))
                    .child(monitor_title_line(svc.name.clone(), metrics).flex_1())
                    .when(wide, |row| {
                        row.child(monitor_detail_line(svc.description.clone(), metrics).flex_1())
                    })
                    .child(
                        monitor_state_label(label, tone, metrics)
                            .when(wide, |state| state.w(metrics.scale(SERVICE_STATE_WIDTH))),
                    );
                list = list.child(
                    runtime_row(wide, metrics)
                        .debug_selector(move || format!("monitor.service.{idx}"))
                        .child(identity)
                        .child(actions),
                );
            }
        }

        root.child(list)
    }

    /// Isolated inline degraded explanation card for one unavailable R9 sub-module (R9).
    pub(super) fn monitor_module_degraded_card(
        &self,
        selector: &'static str,
        title: &'static str,
        reason: &str,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let mut card = monitor_card(metrics)
            .debug_selector(move || selector.to_owned())
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(title),
            );
        if !reason.trim().is_empty() {
            card = card.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(reason.to_owned()),
            );
        }
        if connected {
            card = card.child(
                div().flex().child(
                    self.monitor_stop(
                        components::compact_button(ux.retry, Variant::Secondary, metrics)
                            .id(SharedString::from(format!("{selector}.retry"))),
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx))),
                ),
            );
        }
        card
    }
}

/// Each row uses the same order in both layouts. The narrow layout stacks
/// ownership and controls below the address, or controls below the service.
pub(super) fn runtime_row(wide: bool, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .min_w_0()
        .py(metrics.space(spacing::TIGHT))
        .px(metrics.space(spacing::HAIRLINE))
        .border_b_1()
        .border_color(theme::swatch(palette::BORDER))
        .when(wide, |row| {
            row.items_center().gap(metrics.space(spacing::SNUG))
        })
        .when(!wide, |row| {
            row.flex_col().gap(metrics.space(spacing::HAIRLINE))
        })
}
