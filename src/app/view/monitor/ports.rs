//! Search, inspect and reuse listening addresses from a single monitor sample.

use super::runtime::runtime_row;
use super::*;
use crate::app::monitor::PortScope;

const PORT_STATE_WIDTH: f32 = 90.0;

#[derive(Clone, Copy)]
struct PortSurface {
    session_id: SessionId,
    kind: MonitorSourceKind,
    connected: bool,
    wide: bool,
    metrics: Metrics,
}

impl ShelluneView {
    pub(super) fn monitor_ports_view(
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

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.ports".to_owned());

        let wide = self.monitor_two_columns(metrics);
        let mut filters = div()
            .flex()
            .min_w_0()
            .flex_none()
            .gap(metrics.space(spacing::TIGHT))
            .when(wide, |row| row.items_center())
            .when(!wide, |row| row.flex_col());
        if let Some(field) = self.monitor_ports_filter_field.as_ref() {
            filters = filters.child(
                div()
                    .min_w_0()
                    .when(wide, |field| field.flex_1())
                    .debug_selector(|| "monitor.ports.filter".to_owned())
                    .child(field.clone()),
            );
        }
        if let Some(st) = state
            && st.ports.data().is_some()
        {
            let mut scopes = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE));
            for (scope, name, key) in [
                (PortScope::All, ux.process_filter_all, "all"),
                (PortScope::Tcp, "TCP", "tcp"),
                (PortScope::Udp, "UDP", "udp"),
            ] {
                let label = format!("{name} {}", st.port_list.count(scope));
                scopes = scopes.child(
                    self.monitor_stop(monitor_choice(
                        format!("monitor.ports.scope.{key}"),
                        label,
                        st.port_list.scope() == scope,
                        metrics,
                    ))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(st) = view.monitor.get_mut(session_id) {
                            st.set_port_filter(st.port_list.query().to_owned(), scope);
                            cx.notify();
                        }
                    })),
                );
            }
            filters = filters.child(scopes);
        }
        root = root.child(filters);

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(4, metrics));
        };

        match &st.ports {
            MonitorModuleStatus::NotProbed => {
                if connected && st.last_error.is_none() {
                    return root.child(monitor_waiting(st, 4, ux, metrics));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                return root.child(self.monitor_module_degraded_card(
                    "monitor.ports.unavailable",
                    wb.monitor_ports_unavailable,
                    reason,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                return root.child(self.monitor_module_degraded_card(
                    "monitor.ports.error",
                    wb.monitor_ports_unavailable,
                    detail,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Available(_) => {}
        }

        if st.port_list.is_empty() {
            if st.port_list.query().trim().is_empty() && st.port_list.scope() == PortScope::All {
                return root.child(monitor_empty_row(ux.port_idle, metrics));
            }
            return root.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::SNUG))
                    .child(monitor_empty_row(wb.monitor_ports_empty, metrics))
                    .child(
                        self.monitor_stop(
                            components::compact_button(
                                ux.process_reset,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("monitor.ports.reset")
                            .debug_selector(|| "monitor.ports.reset".to_owned()),
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if let Some(st) = view.monitor.get_mut(session_id) {
                                    st.set_port_filter(String::new(), PortScope::All);
                                }
                                if let Some(field) = view.monitor_ports_filter_field.as_ref() {
                                    field.update(cx, |field, cx| field.set_text(String::new(), cx));
                                    window.focus(field.read(cx).focus_handle());
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        let surface = PortSurface {
            session_id,
            kind,
            connected: connected && !st.sample_predates_connection(MonitorTab::Ports),
            wide,
            metrics,
        };
        let weak = cx.entity().downgrade();
        let scroll = st.port_list.scroll(fullscreen).clone();
        let rows = gpui::uniform_list(
            "monitor.ports.list",
            st.port_list.len(),
            move |range, _, app| {
                weak.update(app, |view, cx| {
                    range
                        .filter_map(|idx| {
                            let entry = view.monitor.get(session_id)?.port_at(idx)?;
                            Some(view.port_row(surface, idx, entry, cx))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            },
        )
        .track_scroll(scroll.clone())
        .size_full();

        root.when(wide, |root| root.child(port_headings(ux, metrics)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .debug_selector(|| "monitor.ports.list".to_owned())
                    .child(rows)
                    .child(crate::app::scrollbar::for_list(
                        "monitor.ports.scrollbar",
                        &scroll,
                    )),
            )
    }

    fn port_row(
        &self,
        surface: PortSurface,
        idx: usize,
        entry: &NetworkPortEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let PortSurface {
            session_id,
            kind,
            connected,
            wide,
            metrics,
        } = surface;
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let proc_label = match (entry.pid, entry.process_name.as_deref()) {
            (Some(pid), Some(name)) => format!("{name} ({pid})"),
            (Some(pid), None) => format!("PID {pid}"),
            (None, Some(name)) => name.to_owned(),
            (None, None) => ux.metric_unavailable.to_owned(),
        };
        let bind = format_socket_endpoint(&entry.local_address, entry.local_port);
        let copy_key = format!(
            "monitor.endpoint.{session_id:?}.{}.{bind}",
            entry.protocol.label()
        );
        let row_id = SharedString::from(format!("{copy_key}.{:?}.{idx}", entry.pid));
        let copied = self.is_copied_feedback(&copy_key);
        let copy_label = if copied { ux.copied } else { ux.copy_endpoint };
        let endpoint = self
            .monitor_stop(
                div()
                    .id(("monitor.port.copy", idx))
                    .debug_selector(move || format!("monitor.port.copy.{idx}"))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h(metrics.hit_target())
                    .gap(metrics.space(spacing::TIGHT))
                    .items_center()
                    .rounded(metrics.radius_small())
                    .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                    .cursor_pointer()
                    .tooltip(components::tooltip(format!("{copy_label} · {bind}")))
                    .child(
                        monitor_title_line(bind.clone(), metrics)
                            .font_family(crate::app::terminal::monospace_family())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(icons::icon(
                        if copied { Icon::Check } else { Icon::Copy },
                        metrics.small_icon_size(),
                        theme::swatch(if copied {
                            palette::POSITIVE
                        } else {
                            palette::TEXT_MUTED
                        }),
                    )),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(bind.clone()));
                view.mark_copied_feedback(copy_key.clone(), cx);
            }));
        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        if connected && kind == MonitorSourceKind::Ssh && entry.protocol.is_tcp() {
            let target_host = entry.forward_target_host().to_owned();
            let target_port = entry.local_port;
            let hint = entry.process_name.clone();
            actions = actions.child(
                self.monitor_stop(
                    components::compact_button(wb.monitor_forward_port, Variant::Ghost, metrics)
                        .id(SharedString::from(format!("monitor.port.forward.{idx}"))),
                )
                .debug_selector(move || format!("monitor.port.forward.{idx}"))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.open_forward_prefilled(
                        session_id,
                        &target_host,
                        target_port,
                        hint.as_deref(),
                        cx,
                    );
                })),
            );
        }
        if self.ai_enabled {
            let entry_for_ai = entry.clone();
            actions = actions.child(
                self.monitor_stop(
                    components::icon_only_button(Icon::Sparkle, metrics)
                        .id(SharedString::from(format!("monitor.port.ask_ai.{idx}"))),
                )
                .debug_selector(move || format!("monitor.port.ask_ai.{idx}"))
                .tooltip(components::tooltip(wb.monitor_ask_ai_port))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_port(session_id, kind, &entry_for_ai, cx);
                })),
            );
        }

        let state = if entry.state.trim().is_empty() {
            ux.metric_unavailable.to_owned()
        } else {
            entry.state.clone()
        };
        let details = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .when(wide, |row| row.flex_1())
            .child(
                div()
                    .flex_none()
                    .w(metrics.scale(PORT_PROTO_WIDTH))
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(entry.protocol.label().to_ascii_uppercase()),
            )
            .child(endpoint)
            .child(
                monitor_detail_line(state.clone(), metrics)
                    .id(("monitor.port.state", idx))
                    .tooltip(components::tooltip(state))
                    .flex_none()
                    .max_w(metrics.scale(PORT_STATE_WIDTH))
                    .when(wide, |state| state.w(metrics.scale(PORT_STATE_WIDTH))),
            );
        let owner = div()
            .flex()
            .h(metrics.hit_target())
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .when(wide, |row| row.flex_1())
            .child(
                monitor_detail_line(proc_label.clone(), metrics)
                    .id(("monitor.port.process", idx))
                    .tooltip(components::tooltip(proc_label))
                    .flex_1()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY)),
            )
            .child(actions);

        runtime_row(wide, metrics)
            .w_full()
            .id(row_id)
            .debug_selector(move || format!("monitor.port.{idx}"))
            .child(details)
            .child(owner)
    }
}

fn port_headings(ux: &MonitorUxStrings, metrics: Metrics) -> Div {
    runtime_row(true, metrics)
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .whitespace_nowrap()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .child(
                    div()
                        .flex_none()
                        .w(metrics.scale(PORT_PROTO_WIDTH))
                        .child(ux.port_protocol),
                )
                .child(div().min_w_0().flex_1().child(ux.port_address))
                .child(
                    div()
                        .flex_none()
                        .w(metrics.scale(PORT_STATE_WIDTH))
                        .child(ux.process_state),
                ),
        )
        .child(div().flex_1().min_w_0().child(ux.port_owner))
}
