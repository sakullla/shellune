//! Search, inspect and reuse listening addresses from a single monitor sample.

use super::menu::MonitorRow;
use super::*;
use crate::app::monitor::{PortScope, port_key};
use gpui::MouseButton;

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

        let mut root = table::page("monitor.ports", metrics);

        let wide = self.monitor_two_columns(metrics);
        let mut filters = table::margin(metrics)
            .flex()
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
            let mut scopes =
                monitor_choices(metrics).debug_selector(|| "monitor.ports.scope".to_owned());
            for (scope, name, key) in [
                (PortScope::All, ux.process_filter_all, "all"),
                (PortScope::Tcp, "TCP", "tcp"),
                (PortScope::Udp, "UDP", "udp"),
            ] {
                scopes = scopes.child(
                    self.monitor_stop(monitor_choice(
                        format!("monitor.ports.scope.{key}"),
                        name,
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
            filters = filters.child(div().flex().flex_none().child(scopes));
        }
        root = root.child(filters);

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(table::margin(metrics).child(problem));
        }

        let Some(st) = state else {
            return root.child(table::margin(metrics).child(monitor_placeholders(4, metrics)));
        };

        match &st.ports {
            MonitorModuleStatus::NotProbed => {
                if connected && st.last_error.is_none() {
                    return root
                        .child(table::margin(metrics).child(monitor_waiting(st, 4, ux, metrics)));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                return root.child(table::margin(metrics).child(
                    self.monitor_module_degraded_card(
                        "monitor.ports.unavailable",
                        wb.monitor_ports_unavailable,
                        reason,
                        connected,
                        metrics,
                        cx,
                    ),
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                return root.child(table::margin(metrics).child(
                    self.monitor_module_degraded_card(
                        "monitor.ports.error",
                        wb.monitor_ports_unavailable,
                        detail,
                        connected,
                        metrics,
                        cx,
                    ),
                ));
            }
            MonitorModuleStatus::Available(_) => {}
        }

        if st.port_list.is_empty() {
            if st.port_list.query().trim().is_empty() && st.port_list.scope() == PortScope::All {
                return root
                    .child(table::margin(metrics).child(monitor_empty_row(ux.port_idle, metrics)));
            }
            return root.child(
                table::margin(metrics)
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

        // The rows are all one height, so a long list stays cheap; the chosen one's
        // details therefore stand under the list rather than inside it.
        let chosen = st
            .selected_port_row()
            .and_then(|row| st.port_at(row))
            .map(|entry| self.port_details(surface, entry, cx));
        let heading = table::heading(metrics)
            .debug_selector(|| "monitor.ports.header".to_owned())
            .child(table::cell(Some(PORT_PROTO_WIDTH), metrics).child(ux.port_protocol))
            .child(table::cell(None, metrics).child(ux.port_address))
            .child(table::cell(None, metrics).child(ux.port_owner))
            .when(wide, |row| {
                row.child(table::cell(Some(PORT_STATE_WIDTH), metrics).child(ux.process_state))
            });
        root.child(
            table::frame(metrics)
                .child(heading)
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
                .children(chosen),
        )
    }

    pub(super) fn port_copy_key(
        session_id: SessionId,
        entry: &NetworkPortEntry,
    ) -> (String, String) {
        let bind = format_socket_endpoint(&entry.local_address, entry.local_port);
        let key = format!(
            "monitor.endpoint.{session_id:?}.{}.{bind}",
            entry.protocol.label()
        );
        (bind, key)
    }

    /// One listening socket. Copying it and forwarding it are at hand
    /// while the row is pointed at; choosing it says the rest under the list.
    fn port_row(
        &self,
        surface: PortSurface,
        idx: usize,
        entry: &NetworkPortEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let PortSurface {
            session_id,
            wide,
            metrics,
            ..
        } = surface;
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let key = port_key(entry);
        let selected = self
            .monitor
            .get(session_id)
            .is_some_and(|st| st.selected_port.as_ref() == Some(&key));
        let (bind, copy_key) = Self::port_copy_key(session_id, entry);
        let copied = self.is_copied_feedback(&copy_key);
        let owner = port_owner(entry, ux);
        let mut quick = vec![
            self.monitor_stop(
                components::icon_only_button(
                    if copied { Icon::Check } else { Icon::Copy },
                    metrics,
                )
                .id(("monitor.port.copy", idx)),
            )
            .debug_selector(move || format!("monitor.port.copy.{idx}"))
            .tooltip(components::tooltip(if copied {
                ux.copied
            } else {
                ux.copy_endpoint
            }))
            .on_click(self.port_copy_listener(bind.clone(), copy_key.clone(), cx))
            .into_any_element(),
        ];
        if surface.forwards(entry) {
            quick.push(
                self.monitor_stop(
                    components::icon_only_button(Icon::Forward, metrics)
                        .id(("monitor.port.forward", idx)),
                )
                .debug_selector(move || format!("monitor.port.forward.{idx}"))
                .tooltip(components::tooltip(wb.monitor_forward_port))
                .on_click(self.port_forward_listener(session_id, entry, cx))
                .into_any_element(),
            );
        }

        table::row(selected, metrics)
            .on_mouse_down(
                MouseButton::Right,
                self.monitor_row_menu_listener(session_id, MonitorRow::Port(key.clone()), cx),
            )
            .id(SharedString::from(format!(
                "{copy_key}.{:?}.{idx}",
                entry.pid
            )))
            .debug_selector(move || format!("monitor.port.{idx}"))
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(st) = view.monitor.get_mut(session_id) {
                    st.selected_port = (!selected).then(|| key.clone());
                    cx.notify();
                }
            }))
            .child(
                table::cell(Some(PORT_PROTO_WIDTH), metrics)
                    .font_family(crate::app::terminal::monospace_family())
                    .child(entry.protocol.label().to_ascii_uppercase()),
            )
            .child(
                table::name(bind.clone(), metrics)
                    .id(("monitor.port.address", idx))
                    .tooltip(components::tooltip(bind))
                    .font_family(crate::app::terminal::monospace_family()),
            )
            .child(
                table::cell(None, metrics)
                    .id(("monitor.port.process", idx))
                    .tooltip(components::tooltip(owner.clone()))
                    .child(owner),
            )
            .when(wide, |row| {
                row.child(table::cell(Some(PORT_STATE_WIDTH), metrics).child(port_state(entry, ux)))
            })
            .when(!selected, |row| {
                row.child(table::quick(
                    format!("monitor.port.quick.{idx}"),
                    self.monitor_floor(),
                    quick,
                    metrics,
                ))
            })
    }

    fn port_details(
        &self,
        surface: PortSurface,
        entry: &NetworkPortEntry,
        cx: &mut Context<Self>,
    ) -> Div {
        let PortSurface {
            session_id,
            kind,
            metrics,
            ..
        } = surface;
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let (bind, copy_key) = Self::port_copy_key(session_id, entry);
        let mut commands = table::commands(metrics).child(
            self.monitor_stop(
                components::compact_button(
                    if self.is_copied_feedback(&copy_key) {
                        ux.copied
                    } else {
                        ux.copy_endpoint
                    },
                    Variant::Ghost,
                    metrics,
                )
                .id("monitor.port.details.copy"),
            )
            .debug_selector(|| "monitor.port.details.copy".to_owned())
            .on_click(self.port_copy_listener(bind.clone(), copy_key, cx)),
        );
        if surface.forwards(entry) {
            commands = commands.child(
                self.monitor_stop(
                    components::compact_button(wb.monitor_forward_port, Variant::Ghost, metrics)
                        .id("monitor.port.details.forward"),
                )
                .debug_selector(|| "monitor.port.details.forward".to_owned())
                .on_click(self.port_forward_listener(session_id, entry, cx)),
            );
        }
        if self.ai_enabled {
            let entry_for_ai = entry.clone();
            commands = commands.child(
                self.monitor_ask_ai_button(
                    "monitor.port.ask_ai".to_owned(),
                    wb.monitor_ask_ai_port,
                    metrics,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_port(session_id, kind, &entry_for_ai, cx);
                })),
            );
        }
        table::details(metrics)
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "monitor.port.details".to_owned())
            .child(table::facts(
                "monitor.port.fact",
                [
                    (ux.port_address, bind),
                    (ux.process_state, port_state(entry, ux)),
                    (ux.port_owner, port_owner(entry, ux)),
                ],
                metrics,
            ))
            .child(commands)
    }

    fn port_copy_listener(
        &self,
        bind: String,
        copy_key: String,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |view, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(bind.clone()));
            view.mark_copied_feedback(copy_key.clone(), cx);
        })
    }

    fn port_forward_listener(
        &self,
        session_id: SessionId,
        entry: &NetworkPortEntry,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let host = entry.forward_target_host().to_owned();
        let port = entry.local_port;
        let hint = entry.process_name.clone();
        cx.listener(move |view, _, _, cx| {
            view.open_forward_prefilled(session_id, &host, port, hint.as_deref(), cx);
        })
    }
}

impl PortSurface {
    /// Whether `entry` can be reached through a forward from here.
    fn forwards(self, entry: &NetworkPortEntry) -> bool {
        self.connected && self.kind == MonitorSourceKind::Ssh && entry.protocol.is_tcp()
    }
}

fn port_owner(entry: &NetworkPortEntry, ux: &MonitorUxStrings) -> String {
    match (entry.pid, entry.process_name.as_deref()) {
        (Some(pid), Some(name)) => format!("{name} ({pid})"),
        (Some(pid), None) => format!("PID {pid}"),
        (None, Some(name)) => name.to_owned(),
        (None, None) => ux.metric_unavailable.to_owned(),
    }
}

fn port_state(entry: &NetworkPortEntry, ux: &MonitorUxStrings) -> String {
    if entry.state.trim().is_empty() {
        ux.metric_unavailable.to_owned()
    } else {
        entry.state.clone()
    }
}
