//! Container overview, engine selection, statistics and lifecycle controls.

use super::*;

const CONTAINER_CARD_WIDE_MIN_WIDTH: f32 = 500.0;
/// Commands and the displayed details use the same sampled container and privilege.
struct ContainerRow<'a> {
    session_id: SessionId,
    kind: MonitorSourceKind,
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    item: &'a ContainerInfo,
    stats: Option<&'a ContainerLiveStats>,
    mounts: Option<&'a [ContainerMountSummary]>,
    connected: bool,
    can_act: bool,
    expanded: bool,
    metrics: Metrics,
}

impl ContainerRow<'_> {
    fn name(&self) -> &str {
        if self.item.name.is_empty() {
            &self.item.id
        } else {
            &self.item.name
        }
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Containers Tab (R2, R9, R10)
    // -----------------------------------------------------------------------

    pub(super) fn monitor_containers_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let header = self.monitor_container_header(session_id, kind, metrics, cx);
        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "monitor.containers".to_owned())
            .child(header);

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(3, metrics));
        };

        if let Some((tone, msg)) = st.container_notice.as_ref() {
            root = root.child(monitor_notice_strip(*tone, msg, metrics));
        }

        let sub_tab = st.container_sub_tab;
        let mut list = div()
            .id("monitor.containers.list")
            .debug_selector(|| "monitor.containers.list".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.container_scrolls[sub_tab as usize].handle(fullscreen))
            .gap(metrics.space(spacing::TIGHT));
        let two_columns = self.monitor_two_columns(metrics);
        let card_width = self.monitor_surface_width(metrics) / if two_columns { 2.0 } else { 1.0 };
        let mut cards: Vec<Div> = Vec::new();

        let Some(overview) = st.container_overview.as_ref() else {
            if connected && st.last_error.is_none() {
                list = list.child(monitor_waiting(st, 3, ux, metrics));
            }
            return root.child(list);
        };

        let engine = overview.engine;
        let active_priv = overview.privilege;
        let connected = connected && !st.sample_predates_connection(MonitorTab::Containers);
        let can_act = connected && !st.container_action_busy;

        match sub_tab {
            ContainerSubTab::Containers => {
                let wb = workbench_ux_for(self.workspace.locale());
                if let Some(reason) = st.container_runtime.stats.reason() {
                    list = list.child(
                        div()
                            .px(metrics.scale(spacing::TIGHT))
                            .py(metrics.scale(spacing::HAIRLINE))
                            .rounded(px(radius::SMALL))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .bg(theme::swatch(palette::CANVAS))
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.containers.stats.unavailable".to_owned())
                            .child(format!("{}: {reason}", wb.monitor_container_stats_label)),
                    );
                }
                let items = st.filtered_containers();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for item in items {
                    let row = ContainerRow {
                        session_id,
                        kind,
                        engine,
                        privilege: active_priv,
                        item,
                        stats: st.container_runtime.stats_for(&item.id),
                        mounts: st.container_runtime.mounts_for(&item.id),
                        connected,
                        can_act,
                        expanded: st.container_actions_for.as_deref() == Some(item.id.as_str()),
                        metrics,
                    };
                    cards.push(self.monitor_container_card(&row, card_width, cx));
                }
            }
            ContainerSubTab::Images => {
                let items = st.filtered_images();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for img in items {
                    let reference = format!("{}:{}", img.repository, img.tag);
                    let img_id = img.id.clone();
                    let ref_clone = reference.clone();
                    let mut remove_btn =
                        components::compact_button(ux.action_remove, Variant::Ghost, metrics)
                            .text_color(theme::swatch(palette::DANGER))
                            .id(SharedString::from(format!("monitor.img.remove.{img_id}")));
                    if can_act {
                        remove_btn = self.monitor_stop(remove_btn).on_click(cx.listener(
                            move |view, _, _, cx| {
                                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                st.pending_confirm = Some(MonitorConfirm::ImageRemove {
                                    engine,
                                    privilege: active_priv,
                                    id: img_id.clone(),
                                    reference: ref_clone.clone(),
                                });
                                cx.notify();
                            },
                        ));
                    } else {
                        remove_btn = remove_btn.opacity(0.45).cursor_default();
                    }
                    cards.push(
                        monitor_card(metrics)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(metrics.scale(spacing::TIGHT))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(metrics.caption_size())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(reference),
                                    )
                                    .child(remove_btn),
                            )
                            .child(monitor_detail_line(
                                format!("{} · {} · {}", img.id, img.size, img.created),
                                metrics,
                            )),
                    );
                }
            }
            ContainerSubTab::Networks => {
                let items = st.filtered_networks();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for net in items {
                    cards.push(
                        monitor_card(metrics)
                            .child(monitor_title_line(net.name.clone(), metrics))
                            .child(monitor_detail_line(
                                format!("{} · {} · {}", net.driver, net.scope, net.id),
                                metrics,
                            )),
                    );
                }
            }
            ContainerSubTab::Volumes => {
                let items = st.filtered_volumes();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for vol in items {
                    cards.push(
                        monitor_card(metrics)
                            .child(monitor_title_line(vol.name.clone(), metrics))
                            .child(monitor_detail_line(
                                format!("{} · {}", vol.driver, vol.mountpoint),
                                metrics,
                            )),
                    );
                }
            }
        }

        root.child(list.children(monitor_card_rows(cards, two_columns, metrics)))
    }
    fn monitor_container_header(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let engine_pref = state.map(|s| s.engine_pref).unwrap_or_default();
        let privilege = state.map(|s| s.privilege).unwrap_or_default();
        let sub_tab = state.map(|s| s.container_sub_tab).unwrap_or_default();
        let action_busy = state.is_some_and(|s| s.container_action_busy);
        let local = kind == MonitorSourceKind::Local;
        let narrow = self.monitor_surface_width(metrics) < metrics.scale(MONITOR_NARROW_WIDTH);
        let docker_label = if narrow {
            ENGINE_DOCKER_SHORT
        } else {
            ux.engine_docker
        };
        let podman_label = if narrow {
            ENGINE_PODMAN_SHORT
        } else {
            ux.engine_podman
        };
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

        let mut engines = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        for (pref, label, tag) in [
            (ContainerEnginePreference::Auto, ux.engine_auto, "auto"),
            (ContainerEnginePreference::Docker, docker_label, "docker"),
            (ContainerEnginePreference::Podman, podman_label, "podman"),
        ] {
            let chip = monitor_choice(
                format!("monitor.containers.engine.{tag}"),
                label,
                engine_pref == pref,
                metrics,
            )
            .when(narrow, |chip| chip.px(metrics.space(spacing::HAIRLINE)));
            engines = engines.child(
                chip.when(action_busy, |chip| chip.opacity(0.45).cursor_default())
                    .when(!action_busy, |chip| {
                        self.monitor_stop(chip)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                if st.set_container_target(pref, st.privilege) {
                                    view.monitor_sync_polling(true, cx);
                                    cx.notify();
                                }
                            }))
                    }),
            );
        }
        let mut engine_bar = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.controls".to_owned())
            .child(engines);
        // Local sessions always use the current user.
        if !local {
            let mut privileges = div()
                .id("monitor.containers.priv.group")
                .debug_selector(|| "monitor.containers.priv.group".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .tooltip(components::tooltip(ux.privilege_hint));
            for (choice, label, tag) in [
                (ContainerPrivilege::CurrentUser, user_label, "user"),
                (ContainerPrivilege::Sudo, sudo_label, "sudo"),
            ] {
                let chip = monitor_choice(
                    format!("monitor.containers.priv.{tag}"),
                    label,
                    privilege == choice,
                    metrics,
                )
                .when(narrow, |chip| chip.px(metrics.space(spacing::HAIRLINE)));
                privileges = privileges.child(
                    chip.when(action_busy, |chip| chip.opacity(0.45).cursor_default())
                        .when(!action_busy, |chip| {
                            self.monitor_stop(chip)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                    if st.set_container_target(st.engine_pref, choice) {
                                        view.monitor_sync_polling(true, cx);
                                        cx.notify();
                                    }
                                }))
                        }),
                );
            }
            engine_bar = engine_bar.child(privileges);
        }

        let mut sub_tabs = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        for tab in ContainerSubTab::ALL {
            let active = tab == sub_tab;
            let label = match tab {
                ContainerSubTab::Containers => ux.sub_containers,
                ContainerSubTab::Images => ux.sub_images,
                ContainerSubTab::Networks => ux.sub_networks,
                ContainerSubTab::Volumes => ux.sub_volumes,
            };
            let sel = format!("monitor.containers.sub.{}", tab.id());
            sub_tabs = sub_tabs.child(
                self.monitor_stop(
                    monitor_choice(sel, label, active, metrics)
                        .when(narrow, |chip| chip.px(metrics.space(spacing::HAIRLINE))),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    if st.container_sub_tab != tab {
                        st.container_sub_tab = tab;
                        st.pending_confirm = None;
                        st.container_actions_for = None;
                        cx.notify();
                    }
                })),
            );
        }

        let mut sub_row = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.sub_row".to_owned())
            .child(sub_tabs);
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            sub_row = sub_row.child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(MONITOR_FILTER_MIN_WIDTH))
                    .debug_selector(|| "monitor.containers.filter".to_owned())
                    .child(field.clone()),
            );
        }

        div()
            .flex()
            .flex_none()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.header".to_owned())
            .child(engine_bar)
            .child(sub_row)
    }

    fn monitor_container_card(
        &self,
        row: &ContainerRow<'_>,
        card_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let item = row.item;
        let cid = &item.id;
        let cname = row.name();
        let (metrics, live_stats, mounts) = (row.metrics, row.stats, row.mounts);
        let card_id = cid.clone();
        let mut card = monitor_card(metrics)
            .debug_selector(move || format!("monitor.ctr.card.{card_id}"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .id(SharedString::from(format!("monitor.ctr.name.{cid}")))
                            .tooltip(components::tooltip(format!("{cname} · {cid}")))
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(cname.to_owned()),
                    )
                    .child(container_state_label(&item.state, ux, metrics)),
            )
            .child(
                monitor_detail_line(format!("{} · {}", item.image, item.status), metrics)
                    .id(SharedString::from(format!("monitor.ctr.image.{cid}")))
                    .tooltip(components::tooltip(format!(
                        "{} · {}",
                        item.image, item.status
                    ))),
            );

        if let Some(stats) = live_stats {
            card = card.child(container_stats(cid, stats, card_width, ux, metrics));
        }

        card = card.children(self.monitor_container_ports(row, cx));
        if let Some(mounts) = mounts
            && !mounts.is_empty()
        {
            let mounts_cid = cid.clone();
            let summary = mounts
                .iter()
                .take(3)
                .map(|m| {
                    let mode = if m.read_only == Some(true) {
                        " (ro)"
                    } else {
                        ""
                    };
                    format!("{} → {}{mode}", m.source, m.destination)
                })
                .collect::<Vec<_>>()
                .join(" · ");
            card = card.child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("monitor.ctr.mounts.{mounts_cid}"))
                    .id(SharedString::from(format!("monitor.ctr.mounts.{cid}")))
                    .tooltip(components::tooltip(summary.clone()))
                    .child(format!("{} · {summary}", wb.monitor_container_mounts_label)),
            );
        }

        card.child(self.monitor_container_actions(row, cx))
            .when(row.expanded, |card| {
                card.child(self.monitor_container_lifecycle(row, cx))
            })
    }

    fn monitor_container_actions(&self, row: &ContainerRow<'_>, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let (session_id, kind, metrics) = (row.session_id, row.kind, row.metrics);
        let (connected, can_act) = (row.connected, row.can_act);
        let (engine, active_priv) = (row.engine, row.privilege);
        let (item, live_stats, mounts) = (row.item, row.stats, row.mounts);
        let running = item.state.eq_ignore_ascii_case("running");
        let cid = &item.id;
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));

        let mut terminal_actions = vec![(true, ux.action_logs, "logs")];
        if running {
            terminal_actions.push((false, ux.action_shell, "shell"));
        }
        for (logs, label, tag) in terminal_actions {
            let open_cid = cid.clone();
            let open_name = row.name().to_owned();
            actions = actions.child(
                components::compact_button(label, Variant::Ghost, metrics)
                    .id(SharedString::from(format!("monitor.ctr.{tag}.{cid}")))
                    .debug_selector(move || format!("monitor.ctr.{tag}"))
                    .when(!connected, |b| b.opacity(0.45).cursor_default())
                    .when(connected, |b| {
                        self.monitor_stop(b)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.monitor_open_container_command(
                                    session_id,
                                    engine,
                                    active_priv,
                                    &open_cid,
                                    &open_name,
                                    logs,
                                    cx,
                                );
                            }))
                    }),
            );
        }

        let expanded = row.expanded;
        let manage_cid = cid.clone();
        let manage = monitor_choice(
            format!("monitor.ctr.manage.{cid}"),
            ux.action_manage,
            expanded,
            metrics,
        )
        .child(icons::icon(
            if expanded {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            metrics.small_icon_size(),
            theme::swatch(palette::TEXT_SECONDARY),
        ))
        .gap(metrics.space(spacing::HAIRLINE))
        .when(!can_act, |btn| btn.opacity(0.45).cursor_default())
        .when(can_act, |btn| {
            self.monitor_stop(btn)
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.container_actions_for = (!expanded).then(|| manage_cid.clone());
                    cx.notify();
                }))
        });
        actions = actions.child(manage);
        if self.ai_enabled {
            let item_for_ai = item.clone();
            let stats_for_ai = live_stats.cloned();
            let mounts_for_ai = mounts.map(<[ContainerMountSummary]>::to_vec);
            let ask_cid = cid.clone();
            actions = actions.child(
                self.monitor_stop(
                    components::icon_only_button(Icon::Sparkle, metrics)
                        .id(SharedString::from(format!("monitor.ctr.ask_ai.{cid}"))),
                )
                .debug_selector(move || format!("monitor.ctr.ask_ai.{ask_cid}"))
                .tooltip(components::tooltip(wb.monitor_ask_ai_container))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_container(
                        session_id,
                        kind,
                        &item_for_ai,
                        stats_for_ai.as_ref(),
                        mounts_for_ai.as_deref(),
                        cx,
                    );
                })),
            );
        }

        actions
    }

    fn monitor_container_lifecycle(&self, row: &ContainerRow<'_>, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let (session_id, metrics, can_act) = (row.session_id, row.metrics, row.can_act);
        let (engine, active_priv) = (row.engine, row.privilege);
        let running = row.item.state.eq_ignore_ascii_case("running");
        let cid = &row.item.id;
        let lifecycle: &[(ContainerAction, &str, &str)] = if running {
            &[
                (ContainerAction::Stop, ux.action_stop, "stop"),
                (ContainerAction::Restart, ux.action_restart, "restart"),
                (
                    ContainerAction::ForceStop,
                    ux.action_force_stop,
                    "forcestop",
                ),
                (ContainerAction::Remove, ux.action_remove, "remove"),
            ]
        } else {
            &[
                (ContainerAction::Start, ux.action_start, "start"),
                (ContainerAction::Remove, ux.action_remove, "remove"),
            ]
        };
        let menu_id = cid.clone();
        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .pt(metrics.space(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || format!("monitor.ctr.actions.{menu_id}"));
        for &(action, label, tag) in lifecycle {
            let act_cid = cid.clone();
            let act_cname = row.name().to_owned();
            let btn = components::compact_button(label, Variant::Ghost, metrics)
                .id(SharedString::from(format!("monitor.ctr.{tag}.{cid}")))
                .debug_selector(move || format!("monitor.ctr.{tag}"))
                .px(metrics.space(spacing::TIGHT))
                .when(action.requires_confirmation(), |btn| {
                    btn.text_color(theme::swatch(palette::DANGER))
                })
                .when(!can_act, |btn| btn.opacity(0.45).cursor_default())
                .when(can_act, |btn| {
                    self.monitor_stop(btn)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_request_container_action(
                                session_id,
                                engine,
                                active_priv,
                                action,
                                act_cid.clone(),
                                act_cname.clone(),
                                cx,
                            );
                        }))
                });
            controls = controls.child(btn);
        }

        controls
    }

    fn monitor_container_ports(
        &self,
        row: &ContainerRow<'_>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let wb = workbench_ux_for(self.workspace.locale());
        let (session_id, kind, metrics) = (row.session_id, row.kind, row.metrics);
        let (item, connected) = (row.item, row.connected);
        let cid = &item.id;
        let port_mappings = item.port_mappings();
        if !port_mappings.is_empty() {
            let ports_cid = cid.clone();
            let mut ports_box = div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(move || format!("monitor.ctr.ports.{ports_cid}"));
            for (p_idx, mapping) in port_mappings.iter().enumerate() {
                let label = match (&mapping.host_ip, mapping.host_port) {
                    (Some(ip), Some(hp)) => format!(
                        "{} → {}/{}",
                        format_socket_endpoint(ip, hp),
                        mapping.container_port,
                        mapping.protocol
                    ),
                    (None, Some(hp)) => {
                        format!("{hp} → {}/{}", mapping.container_port, mapping.protocol)
                    }
                    (_, None) => {
                        format!("{}/{}", mapping.container_port, mapping.protocol)
                    }
                };
                let mut prow = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(label),
                    );
                if connected
                    && kind == MonitorSourceKind::Ssh
                    && let Some((target_host, target_port)) = mapping.forward_target()
                {
                    let fwd_cid = cid.clone();
                    let hint = row.name().to_owned();
                    prow = prow.child(
                        self.monitor_stop(
                            components::compact_button(
                                wb.monitor_forward_port,
                                Variant::Ghost,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "monitor.ctr.port.forward.{cid}.{p_idx}"
                            ))),
                        )
                        .debug_selector(move || {
                            format!("monitor.ctr.port.forward.{fwd_cid}.{target_port}")
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.open_forward_prefilled(
                                session_id,
                                &target_host,
                                target_port,
                                Some(&hint),
                                cx,
                            );
                        })),
                    );
                }
                ports_box = ports_box.child(prow);
            }
            Some(ports_box)
        } else if !item.ports.is_empty() {
            Some(monitor_detail_line(item.ports.clone(), metrics))
        } else {
            None
        }
    }
}

fn container_state_label(state: &str, ux: &MonitorUxStrings, metrics: Metrics) -> Div {
    let (label, tone) = match state.trim().to_ascii_lowercase().as_str() {
        "running" => (ux.process_filter_running, Tone::Positive),
        "paused" => (ux.status_paused, Tone::Warning),
        "restarting" => (ux.state_restarting, Tone::Warning),
        "created" => (ux.state_created, Tone::Neutral),
        "removing" => (ux.state_removing, Tone::Warning),
        "exited" => (ux.state_exited, Tone::Neutral),
        "dead" => (ux.state_dead, Tone::Danger),
        _ => (state, Tone::Neutral),
    };
    monitor_state_label(label.to_owned(), tone, metrics)
}

/// Group each value with its unit and label. The current memory usage and
/// percentage stay visible while the full limit remains available on hover.
fn container_stats(
    id: &str,
    stats: &ContainerLiveStats,
    card_width: Pixels,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let percent = format_percent(stats.mem_percent, ux.metric_unavailable);
    let memory = match stats.mem_used_bytes {
        Some(used) if stats.mem_percent.is_some() => format!("{} · {percent}", format_bytes(used)),
        Some(used) => format_bytes(used),
        None if !stats.mem_usage_text.is_empty() => stats.mem_usage_text.clone(),
        None => percent.clone(),
    };
    let mut values = vec![
        (
            ux.process_cpu,
            format_percent(stats.cpu_percent, ux.metric_unavailable),
        ),
        (ux.memory_label, memory),
    ];
    if !stats.net_io_text.is_empty() {
        values.push((ux.network_label, stats.net_io_text.clone()));
    }
    if !stats.block_io_text.is_empty() {
        values.push((ux.block_io_label, stats.block_io_text.clone()));
    }
    let wide = card_width >= metrics.scale(CONTAINER_CARD_WIDE_MIN_WIDTH);
    let key = id.to_owned();
    let mut block = div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
        .py(metrics.space(spacing::TIGHT))
        .debug_selector(move || format!("monitor.ctr.stats.{key}"));
    for chunk in values.chunks(if wide { 4 } else { 2 }) {
        let mut row = div().flex().min_w_0().gap(metrics.space(spacing::TIGHT));
        for (label, value) in chunk {
            let hint = if *label == ux.memory_label && !stats.mem_usage_text.is_empty() {
                format!("{label} · {} · {percent}", stats.mem_usage_text)
            } else {
                format!("{label} · {value}")
            };
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "monitor.ctr.stats.{id}.{label}"
                    )))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .tooltip(components::tooltip(hint))
                    .child(monitor_detail_line((*label).to_owned(), metrics))
                    .child(monitor_title_line(value.clone(), metrics)),
            );
        }
        block = block.child(row);
    }
    block
}
