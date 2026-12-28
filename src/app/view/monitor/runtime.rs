//! Service status and confirmed service actions.

use super::menu::MonitorRow;
use super::*;
use gpui::MouseButton;

/// What the rows of one service sample share.
#[derive(Clone, Copy)]
struct ServiceSurface {
    session_id: SessionId,
    kind: MonitorSourceKind,
    manager: ServiceManagerKind,
    connected: bool,
    can_act: bool,
    wide: bool,
    metrics: Metrics,
}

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

        let mut root = table::page("monitor.services", metrics);

        let service_priv = state.map(|s| s.service_privilege).unwrap_or_default();
        let narrow = self.monitor_surface_width(metrics) < metrics.scale(MONITOR_NARROW_WIDTH);
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            let mut top_row = table::margin(metrics)
                .flex()
                .flex_wrap()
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
                let mut choices = monitor_choices(metrics)
                    .id("monitor.services.priv.group")
                    .debug_selector(|| "monitor.services.priv.group".to_owned())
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
            root = root.child(table::margin(metrics).child(problem));
        }

        let Some(st) = state else {
            return root.child(table::margin(metrics).child(monitor_placeholders(4, metrics)));
        };

        let wide = self.monitor_two_columns(metrics);
        let active_filter = st.service_state_filter;
        let (_, _, failed_count) = st.service_state_counts();
        let mut filter_chips =
            monitor_choices(metrics).debug_selector(|| "monitor.services.filters".to_owned());
        for filter in ServiceFilterState::ALL {
            // Only a failure is worth a number before it is asked for.
            let label = match filter {
                ServiceFilterState::All => wb.monitor_services_filter_all.to_owned(),
                ServiceFilterState::Active => wb.monitor_services_filter_active.to_owned(),
                ServiceFilterState::Failed if failed_count > 0 => {
                    format!("{} {failed_count}", wb.monitor_services_filter_failed)
                }
                ServiceFilterState::Failed => wb.monitor_services_filter_failed.to_owned(),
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
                root = root.child(table::margin(metrics).flex().child(filter_chips));
                if connected && st.last_error.is_none() {
                    return root
                        .child(table::margin(metrics).child(monitor_waiting(st, 4, ux, metrics)));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                root = root.child(table::margin(metrics).flex().child(filter_chips));
                return root.child(table::margin(metrics).child(
                    self.monitor_module_degraded_card(
                        "monitor.services.unavailable",
                        wb.monitor_services_unavailable,
                        reason,
                        connected,
                        metrics,
                        cx,
                    ),
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                root = root.child(table::margin(metrics).flex().child(filter_chips));
                return root.child(table::margin(metrics).child(
                    self.monitor_module_degraded_card(
                        "monitor.services.error",
                        wb.monitor_services_unavailable,
                        detail,
                        connected,
                        metrics,
                        cx,
                    ),
                ));
            }
            MonitorModuleStatus::Available(overview) => overview,
        };

        let manager = overview.manager;
        root = root.child(
            table::margin(metrics)
                .flex()
                .flex_wrap()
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
                table::margin(metrics)
                    .debug_selector(|| "monitor.services.notice".to_owned())
                    .child(monitor_notice_strip(*tone, msg, metrics)),
            );
        }

        let connected = connected && !st.sample_predates_connection(MonitorTab::Services);
        let can_act = connected && !st.service_action_busy;
        let services = st.filtered_services();
        if services.len() > MAX_PROCESS_ROWS {
            root = root.child(
                table::margin(metrics)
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
                list = list.child(self.monitor_service_row(
                    ServiceSurface {
                        session_id,
                        kind,
                        manager,
                        connected,
                        can_act,
                        wide,
                        metrics,
                    },
                    idx,
                    svc,
                    st.selected_service.as_deref() == Some(svc.name.as_str()),
                    cx,
                ));
            }
        }

        let heading = table::heading(metrics)
            .debug_selector(|| "monitor.services.header".to_owned())
            .child(table::cell(None, metrics).child(ux.sort_name))
            .when(wide, |row| {
                row.child(table::cell(None, metrics).child(ux.service_description))
            })
            .child(table::cell(Some(table::COL_WORD_WIDTH), metrics).child(ux.process_state));
        root.child(table::frame(metrics).child(heading).child(list))
    }

    /// One service. Restarting (or starting) it and its log are at hand while the row is
    /// pointed at; choosing it shows what it is and everything it offers.
    fn monitor_service_row(
        &self,
        surface: ServiceSurface,
        idx: usize,
        svc: &SystemServiceEntry,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let ServiceSurface {
            session_id,
            kind,
            manager,
            connected,
            can_act,
            wide,
            metrics,
        } = surface;
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let lifecycle = |action: ServiceAction, cx: &mut Context<Self>| {
            let unit = svc.name.clone();
            let sel = format!("monitor.service.{}.{idx}", action.id());
            components::compact_button(service_action_label(action, ux), Variant::Ghost, metrics)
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
                })
                .into_any_element()
        };
        let logs = |cx: &mut Context<Self>| {
            (manager == ServiceManagerKind::Systemd).then(|| {
                let unit = svc.name.clone();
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
                    })
                    .into_any_element()
            })
        };
        let running = service_running(svc.state);
        let (label, tone) = match svc.state {
            ServiceState::Active => (wb.monitor_services_filter_active, Tone::Positive),
            ServiceState::Failed => (wb.monitor_services_filter_failed, Tone::Danger),
            ServiceState::Inactive => (ux.state_inactive, Tone::Neutral),
            ServiceState::Activating => (ux.state_starting, Tone::Warning),
            ServiceState::Deactivating => (ux.state_stopping, Tone::Warning),
            ServiceState::Other => (ux.state_other, Tone::Neutral),
        };
        let unit = svc.name.clone();
        let row = table::row(selected, metrics)
            .id(("monitor.service", idx))
            .debug_selector(move || format!("monitor.service.{idx}"))
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                st.selected_service = (!selected).then(|| unit.clone());
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.monitor_row_menu_listener(
                    session_id,
                    MonitorRow::Service(svc.name.clone()),
                    cx,
                ),
            )
            .child(
                table::name(svc.name.clone(), metrics)
                    .id(("monitor.service.name", idx))
                    .tooltip(components::tooltip(svc.name.clone())),
            )
            .when(wide, |row| {
                row.child(table::cell(None, metrics).child(svc.description.clone()))
            })
            .child(table::state(label, tone, metrics))
            .when(!selected, |row| {
                let first = if running {
                    ServiceAction::Restart
                } else {
                    ServiceAction::Start
                };
                let first = first.supported_by(manager).then(|| lifecycle(first, cx));
                row.child(table::quick(
                    format!("monitor.service.quick.{idx}"),
                    self.monitor_floor(),
                    first.into_iter().chain(logs(cx)),
                    metrics,
                ))
            });
        if !selected {
            return table::slot(row, None);
        }

        let mut commands = table::commands(metrics)
            .debug_selector(move || format!("monitor.service.actions.{idx}"));
        for &action in service_actions(svc.state) {
            if action.supported_by(manager) {
                commands = commands.child(lifecycle(action, cx));
            }
        }
        commands = commands.children(logs(cx));
        if self.ai_enabled {
            let svc_for_ai = svc.clone();
            commands = commands.child(
                self.monitor_ask_ai_button(
                    format!("monitor.service.ask_ai.{idx}"),
                    wb.monitor_ask_ai_service,
                    metrics,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_service(session_id, kind, manager, &svc_for_ai, cx);
                })),
            );
        }
        let mut state = svc.state.label().to_owned();
        if !svc.sub_state.is_empty() && svc.sub_state != state {
            state.push_str(" / ");
            state.push_str(&svc.sub_state);
        }
        let facts = [
            (!svc.description.trim().is_empty())
                .then(|| (ux.service_description, svc.description.clone())),
            Some((ux.process_state, state)),
            svc.pid.map(|pid| (ux.process_pid, pid.to_string())),
        ];
        let details = table::details(metrics)
            .debug_selector(|| "monitor.service.details".to_owned())
            .child(table::facts(
                "monitor.service.fact",
                facts.into_iter().flatten(),
                metrics,
            ))
            .child(commands);
        table::slot(row, Some(details))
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
        let mut card = components::banner(Tone::Neutral, metrics)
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

fn service_running(state: ServiceState) -> bool {
    matches!(state, ServiceState::Active | ServiceState::Activating)
}

/// What can be done to a service, for its details and its menu.
pub(super) fn service_actions(state: ServiceState) -> &'static [ServiceAction] {
    if service_running(state) {
        &[
            ServiceAction::Restart,
            ServiceAction::Reload,
            ServiceAction::Stop,
        ]
    } else {
        &[ServiceAction::Start, ServiceAction::Restart]
    }
}
