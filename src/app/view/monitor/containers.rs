//! Container overview, engine selection, statistics and lifecycle controls.

use super::menu::MonitorRow;
use super::*;
use crate::app::monitor::image_key;
use gpui::MouseButton;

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
    wide: bool,
    metrics: Metrics,
}

impl ContainerRow<'_> {
    fn name(&self) -> &str {
        container_name(self.item)
    }

    fn running(&self) -> bool {
        container_running(self.item)
    }
}

pub(super) fn container_name(item: &ContainerInfo) -> &str {
    if item.name.is_empty() {
        &item.id
    } else {
        &item.name
    }
}

pub(super) fn container_running(item: &ContainerInfo) -> bool {
    item.state.eq_ignore_ascii_case("running")
}

/// What can be done to a container, for its details and its menu: the action, its words
/// and the end of its selector.
pub(super) fn container_lifecycle(
    running: bool,
    ux: &MonitorUxStrings,
) -> Vec<(ContainerAction, &'static str, &'static str)> {
    if running {
        vec![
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
        vec![
            (ContainerAction::Start, ux.action_start, "start"),
            (ContainerAction::Remove, ux.action_remove, "remove"),
        ]
    }
}

/// The narrowest panel in which the four container lists are named on one line.
const SUB_TABS_WIDTH: f32 = 320.0;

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
        let wb = workbench_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let mut root = table::page("monitor.containers", metrics)
            .child(self.monitor_container_toolbar(session_id, kind, metrics, cx));
        if state.is_some_and(|st| st.open_dropdown == Some(MonitorDropdown::ContainerTarget)) {
            root = root.child(
                table::margin(metrics)
                    .child(self.monitor_container_target_menu(session_id, kind, metrics, cx)),
            );
        }

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(table::margin(metrics).child(problem));
        }

        let Some(st) = state else {
            return root.child(table::margin(metrics).child(monitor_placeholders(3, metrics)));
        };

        if let Some((tone, msg)) = st.container_notice.as_ref() {
            root =
                root.child(table::margin(metrics).child(monitor_notice_strip(*tone, msg, metrics)));
        }

        let Some(overview) = st.container_overview.as_ref() else {
            if connected && st.last_error.is_none() {
                root =
                    root.child(table::margin(metrics).child(monitor_waiting(st, 3, ux, metrics)));
            }
            return root;
        };

        let engine = overview.engine;
        let privilege = overview.privilege;
        let connected = connected && !st.sample_predates_connection(MonitorTab::Containers);
        let can_act = connected && !st.container_action_busy;
        let wide = self.monitor_two_columns(metrics);
        let chosen = st.container_actions_for.as_deref();
        let sub_tab = st.container_sub_tab;
        // A column's heading and its cells are given together, so they cannot drift.
        let plain = |label: &'static str| table::cell(None, metrics).child(label);

        let (heading, rows): (Vec<Div>, Vec<Div>) = match sub_tab {
            ContainerSubTab::Containers => {
                if let Some(reason) = st.container_runtime.stats.reason() {
                    root = root.child(
                        table::margin(metrics)
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.containers.stats.unavailable".to_owned())
                            .child(format!("{}: {reason}", wb.monitor_container_stats_label)),
                    );
                }
                let mut heading = vec![plain(ux.process_name)];
                if wide {
                    heading.push(plain(ux.image_label));
                }
                for label in [SORT_CPU, ux.sort_mem] {
                    heading.push(table::share_heading(label, share_width(wide), metrics));
                }
                heading.push(table::state_cell(metrics).child(ux.process_state));
                let rows = st
                    .filtered_containers()
                    .into_iter()
                    .map(|item| {
                        let row = ContainerRow {
                            session_id,
                            kind,
                            engine,
                            privilege,
                            item,
                            stats: st.container_runtime.stats_for(&item.id),
                            mounts: st.container_runtime.mounts_for(&item.id),
                            connected,
                            can_act,
                            expanded: chosen == Some(item.id.as_str()),
                            wide,
                            metrics,
                        };
                        self.monitor_container_row(&row, cx)
                    })
                    .collect();
                (heading, rows)
            }
            ContainerSubTab::Images => {
                let mut heading = vec![plain(ux.image_label)];
                if wide {
                    heading.push(plain(ux.image_created));
                }
                heading.push(
                    table::cell(Some(COL_RSS_WIDTH), metrics)
                        .text_right()
                        .child(ux.image_size),
                );
                let rows = st
                    .filtered_images()
                    .into_iter()
                    .map(|image| {
                        let reference = format!("{}:{}", image.repository, image.tag);
                        let pick = image_key(image);
                        let selected = chosen == Some(pick.as_str());
                        let selector = format!("monitor.img.{reference}");
                        let menu = MonitorRow::Image(pick.clone());
                        let row = table::row(selected, metrics)
                            .id(SharedString::from(format!("monitor.img.{pick}")))
                            .debug_selector(move || selector.clone())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                st.container_actions_for = (!selected).then(|| pick.clone());
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                self.monitor_row_menu_listener(session_id, menu, cx),
                            )
                            .child(table::name(reference.clone(), metrics))
                            .when(wide, |row| {
                                row.child(table::text(&image.created, None, metrics))
                            })
                            .child(table::figure(
                                (!image.size.is_empty()).then(|| image.size.clone()),
                                COL_RSS_WIDTH,
                                metrics,
                            ));
                        let details = selected.then(|| {
                            let remove = components::compact_button(
                                ux.action_remove,
                                Variant::Danger,
                                metrics,
                            )
                            .id("monitor.img.remove")
                            .debug_selector(|| "monitor.img.remove".to_owned())
                            .when(!can_act, |b| b.opacity(0.45).cursor_default())
                            .when(can_act, |b| {
                                let id = image.id.clone();
                                self.monitor_stop(b)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.monitor_request_image_remove(
                                            session_id,
                                            engine,
                                            privilege,
                                            id.clone(),
                                            reference.clone(),
                                            cx,
                                        );
                                    }))
                            });
                            table::details(metrics)
                                .child(table::facts(
                                    "monitor.img.fact",
                                    [
                                        ("ID", image.id.clone()),
                                        (ux.image_created, image.created.clone()),
                                    ],
                                    metrics,
                                ))
                                .child(table::commands(
                                    Vec::new(),
                                    vec![remove.into_any_element()],
                                    metrics,
                                ))
                        });
                        table::slot(row, details, metrics)
                    })
                    .collect();
                (heading, rows)
            }
            ContainerSubTab::Networks => (
                vec![
                    plain(ux.process_name),
                    plain(ux.network_driver),
                    plain(ux.network_scope),
                ],
                st.filtered_networks()
                    .into_iter()
                    .enumerate()
                    .map(|(index, net)| {
                        table::slot(
                            table::row(false, metrics)
                                .cursor_default()
                                .id(("monitor.network", index))
                                .tooltip(components::tooltip(format!("{} · {}", net.name, net.id)))
                                .child(table::name(net.name.clone(), metrics))
                                .child(table::text(&net.driver, None, metrics))
                                .child(table::text(&net.scope, None, metrics)),
                            None,
                            metrics,
                        )
                    })
                    .collect(),
            ),
            ContainerSubTab::Volumes => (
                vec![plain(ux.process_name), plain(ux.volume_mountpoint)],
                st.filtered_volumes()
                    .into_iter()
                    .enumerate()
                    .map(|(index, volume)| {
                        table::slot(
                            table::row(false, metrics)
                                .cursor_default()
                                .id(("monitor.volume", index))
                                .tooltip(components::tooltip(format!(
                                    "{} · {}\n{}",
                                    volume.name, volume.driver, volume.mountpoint
                                )))
                                .child(table::name(volume.name.clone(), metrics))
                                .child(table::text(&volume.mountpoint, None, metrics)),
                            None,
                            metrics,
                        )
                    })
                    .collect(),
            ),
        };

        let list = table::rows(
            "monitor.containers.list",
            st.container_scrolls[sub_tab as usize].handle(fullscreen),
        )
        .when(rows.is_empty(), |list| {
            list.child(monitor_empty_table(ux.container_empty, None, metrics))
        })
        .children(rows);
        root.child(
            table::frame(metrics).child(
                table::card(metrics)
                    .child(
                        table::heading(metrics)
                            .debug_selector(|| "monitor.containers.columns".to_owned())
                            .children(heading),
                    )
                    .child(list),
            ),
        )
    }

    /// The search, what is listed, and the engine it is read from, on one line (R3).
    fn monitor_container_toolbar(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let sub_tab = state.map(|s| s.container_sub_tab).unwrap_or_default();
        let width = self.monitor_surface_width(metrics);
        let narrow = width < metrics.scale(MONITOR_NARROW_WIDTH);
        let search = self.monitor_container_filter_field.as_ref().map(|field| {
            div()
                .debug_selector(|| "monitor.containers.filter".to_owned())
                .child(field.clone())
                .into_any_element()
        });

        let cramped = width < metrics.scale(SUB_TABS_WIDTH);
        // The four names are wider than the narrowest panel. There the track takes a line of
        // its own, and wraps inside that known width.
        let mut sub_tabs = monitor_choices(metrics)
            .when(cramped, |track| track.flex_shrink().w_full().flex_wrap())
            .debug_selector(|| "monitor.containers.sub".to_owned());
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

        let open =
            state.is_some_and(|st| st.open_dropdown == Some(MonitorDropdown::ContainerTarget));
        let target = self
            .monitor_stop(
                components::select_trigger(
                    container_target_label(state, kind, ux),
                    None,
                    open,
                    true,
                    components::TriggerShape::default(),
                    metrics,
                )
                .text_size(metrics.caption_size())
                .id("monitor.containers.target"),
            )
            .debug_selector(|| "monitor.containers.target".to_owned())
            .tooltip(components::tooltip(if kind == MonitorSourceKind::Local {
                ux.engine_label.to_owned()
            } else {
                format!("{} · {}", ux.engine_label, ux.privilege_label)
            }))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::ContainerTarget, cx);
            }));
        let (search, choices) = if table::on_one_line(width, metrics) {
            let choices = vec![sub_tabs.into_any_element(), target.into_any_element()];
            (search, choices)
        } else {
            // A panel has room for the engine beside the search, not beside the four lists.
            let line = div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(metrics.space(spacing::NARROW))
                .children(search.map(|search| div().flex_1().min_w_0().child(search)))
                .child(target);
            (
                Some(line.into_any_element()),
                vec![sub_tabs.into_any_element()],
            )
        };
        table::toolbar(search, choices, width, metrics)
            .debug_selector(|| "monitor.containers.header".to_owned())
    }

    /// Which engine is asked, and as whom.
    fn monitor_container_target_menu(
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
        let busy = state.is_some_and(|s| s.container_action_busy);
        let choice = |selector: String,
                      label: &'static str,
                      active: bool,
                      target: (
            Option<ContainerEnginePreference>,
            Option<ContainerPrivilege>,
        ),
                      cx: &mut Context<Self>| {
            let chip = monitor_choice(selector, label, active, metrics);
            if busy {
                return chip.opacity(0.45).cursor_default();
            }
            self.monitor_stop(chip)
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    let engine = target.0.unwrap_or(st.engine_pref);
                    let privilege = target.1.unwrap_or(st.privilege);
                    st.open_dropdown = None;
                    if st.set_container_target(engine, privilege) {
                        view.monitor_sync_polling(true, cx);
                    }
                    cx.notify();
                }))
        };
        let engines = [
            (ContainerEnginePreference::Auto, ux.engine_auto, "auto"),
            (
                ContainerEnginePreference::Docker,
                ENGINE_DOCKER_SHORT,
                "docker",
            ),
            (
                ContainerEnginePreference::Podman,
                ENGINE_PODMAN_SHORT,
                "podman",
            ),
        ];
        let names = engines.map(|(_, label, _)| label.to_owned());
        let chips = engines
            .into_iter()
            .map(|(pref, label, tag)| {
                choice(
                    format!("monitor.containers.engine.{tag}"),
                    label,
                    engine_pref == pref,
                    (Some(pref), None),
                    cx,
                )
            })
            .collect();
        let mut menu = super::header::monitor_menu_card("monitor.containers.controls", metrics)
            .child(self.monitor_menu_group(
                ux.engine_label,
                &names,
                monitor_choices(metrics).debug_selector(|| "monitor.containers.engine".to_owned()),
                chips,
                metrics,
            ));
        // Local sessions always use the current user.
        if kind != MonitorSourceKind::Local {
            let privileges = [
                (ContainerPrivilege::CurrentUser, ux.privilege_user, "user"),
                (ContainerPrivilege::Sudo, ux.privilege_sudo, "sudo"),
            ];
            let names = privileges.map(|(_, label, _)| label.to_owned());
            let chips = privileges
                .into_iter()
                .map(|(value, label, tag)| {
                    choice(
                        format!("monitor.containers.priv.{tag}"),
                        label,
                        privilege == value,
                        (None, Some(value)),
                        cx,
                    )
                })
                .collect();
            menu = menu
                .child(
                    self.monitor_menu_group(
                        ux.privilege_label,
                        &names,
                        monitor_choices(metrics)
                            .debug_selector(|| "monitor.containers.priv.group".to_owned()),
                        chips,
                        metrics,
                    ),
                )
                .child(
                    monitor_detail_line(ux.privilege_hint.to_owned(), metrics).whitespace_normal(),
                );
        }
        menu
    }

    /// One container. Its log and shell are at hand while the row is pointed at; choosing
    /// it shows its image, traffic, ports, mounts and everything it offers.
    fn monitor_container_row(&self, row: &ContainerRow<'_>, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let (metrics, session_id, item) = (row.metrics, row.session_id, row.item);
        let cid = item.id.clone();
        let selected = row.expanded;
        let share = |value: Option<f32>, hue: theme::Token| {
            table::share(value, hue, share_width(row.wide), metrics)
        };
        let pick = cid.clone();
        let selector = cid.clone();
        let line = table::row(selected, metrics)
            .id(SharedString::from(format!("monitor.ctr.row.{cid}")))
            .debug_selector(move || format!("monitor.ctr.row.{selector}"))
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                st.container_actions_for = (!selected).then(|| pick.clone());
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.monitor_row_menu_listener(session_id, MonitorRow::Container(cid.clone()), cx),
            )
            .child(
                table::name(row.name().to_owned(), metrics)
                    .id(SharedString::from(format!("monitor.ctr.name.{cid}")))
                    .tooltip(components::tooltip(format!(
                        "{} · {cid}\n{} · {}",
                        row.name(),
                        item.image,
                        item.status
                    ))),
            )
            .when(row.wide, |line| {
                line.child(
                    table::cell(None, metrics).child(format!("{} · {}", item.image, item.status)),
                )
            })
            .child(share(
                row.stats.and_then(|stats| stats.cpu_percent),
                palette::CHART_CPU,
            ))
            .child(share(
                row.stats.and_then(|stats| stats.mem_percent),
                palette::CHART_MEMORY,
            ))
            .child(container_state_label(&item.state, ux, metrics))
            .when(!selected, |line| {
                line.child(table::quick(
                    format!("monitor.ctr.quick.{cid}"),
                    self.monitor_container_terminals(row, "quick.", Variant::Ghost, cx),
                    metrics,
                ))
            });
        table::slot(
            line,
            selected.then(|| self.monitor_container_details(row, cx)),
            metrics,
        )
    }

    fn monitor_container_details(&self, row: &ContainerRow<'_>, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let (metrics, item) = (row.metrics, row.item);
        let cid = item.id.clone();
        let mut facts = vec![
            (ux.image_label, item.image.clone()),
            (ux.process_state, item.status.clone()),
        ];
        if let Some(stats) = row.stats {
            let used = stats.mem_used_bytes.map(format_bytes);
            facts.extend(
                [
                    (
                        ux.memory_label,
                        if stats.mem_usage_text.is_empty() {
                            used.unwrap_or_default()
                        } else {
                            stats.mem_usage_text.clone()
                        },
                    ),
                    (ux.network_label, stats.net_io_text.clone()),
                    (ux.block_io_label, stats.block_io_text.clone()),
                ]
                .into_iter()
                .filter(|(_, value)| !value.is_empty()),
            );
        }
        let stats_id = cid.clone();
        let measured = row.stats.is_some();
        let mut details = table::details(metrics).child(
            table::facts("monitor.ctr.fact", facts, metrics).when(measured, |facts| {
                facts.debug_selector(move || format!("monitor.ctr.stats.{stats_id}"))
            }),
        );
        details = details.children(self.monitor_container_ports(row, cx));
        if let Some(mounts) = row.mounts
            && !mounts.is_empty()
        {
            let summary = mounts
                .iter()
                .map(|m| {
                    let mode = if m.read_only == Some(true) {
                        " (ro)"
                    } else {
                        ""
                    };
                    format!("{} → {}{mode}", m.source, m.destination)
                })
                .collect::<Vec<_>>();
            let mounts_id = cid.clone();
            details = details.child(
                div()
                    .id(SharedString::from(format!("monitor.ctr.mounts.{cid}")))
                    .debug_selector(move || format!("monitor.ctr.mounts.{mounts_id}"))
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .tooltip(components::tooltip(summary.join("\n")))
                    .child(format!(
                        "{} · {}",
                        wb.monitor_container_mounts_label,
                        summary.join(" · ")
                    )),
            );
        }
        details.child(self.monitor_container_commands(row, cx))
    }

    /// The container's log and, while it runs, its shell: both open in a terminal.
    fn monitor_container_terminals(
        &self,
        row: &ContainerRow<'_>,
        place: &'static str,
        variant: Variant,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ux = monitor_ux_for(self.workspace.locale());
        let (session_id, metrics, connected) = (row.session_id, row.metrics, row.connected);
        let (engine, privilege) = (row.engine, row.privilege);
        let cid = &row.item.id;
        let mut offers = vec![(true, ux.action_logs, "logs")];
        if row.running() {
            offers.push((false, ux.action_shell, "shell"));
        }
        offers
            .into_iter()
            .map(|(logs, label, tag)| {
                let open_cid = cid.clone();
                let open_name = row.name().to_owned();
                let key = cid.clone();
                components::compact_button(label, variant, metrics)
                    .id(SharedString::from(format!(
                        "monitor.ctr.{place}{tag}.{cid}"
                    )))
                    .debug_selector(move || {
                        if place.is_empty() {
                            format!("monitor.ctr.{tag}")
                        } else {
                            format!("monitor.ctr.{place}{tag}.{key}")
                        }
                    })
                    .when(!connected, |b| b.opacity(0.45).cursor_default())
                    .when(connected, |b| {
                        self.monitor_stop(b)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.monitor_open_container_command(
                                    session_id, engine, privilege, &open_cid, &open_name, logs, cx,
                                );
                            }))
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn monitor_container_commands(&self, row: &ContainerRow<'_>, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let (session_id, kind, metrics, can_act) =
            (row.session_id, row.kind, row.metrics, row.can_act);
        let (engine, privilege) = (row.engine, row.privilege);
        let cid = &row.item.id;
        let lifecycle = container_lifecycle(row.running(), ux);
        let key = cid.clone();
        let mut ordinary = self.monitor_container_terminals(row, "", Variant::Soft, cx);
        let mut dangerous = Vec::new();
        for (action, label, tag) in lifecycle {
            let act_cid = cid.clone();
            let act_cname = row.name().to_owned();
            // What stops or removes the container stands apart from the rest.
            let harmful = action == ContainerAction::Stop || action.requires_confirmation();
            let variant = if harmful {
                Variant::Danger
            } else {
                Variant::Soft
            };
            let btn = components::compact_button(label, variant, metrics)
                .id(SharedString::from(format!("monitor.ctr.{tag}.{cid}")))
                .debug_selector(move || format!("monitor.ctr.{tag}"))
                .when(!can_act, |btn| btn.opacity(0.45).cursor_default())
                .when(can_act, |btn| {
                    self.monitor_stop(btn)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_request_container_action(
                                session_id,
                                engine,
                                privilege,
                                action,
                                act_cid.clone(),
                                act_cname.clone(),
                                cx,
                            );
                        }))
                });
            if harmful {
                dangerous.push(btn.into_any_element());
            } else {
                ordinary.push(btn.into_any_element());
            }
        }
        if self.ai_enabled {
            let item_for_ai = row.item.clone();
            let stats_for_ai = row.stats.cloned();
            let mounts_for_ai = row.mounts.map(<[ContainerMountSummary]>::to_vec);
            ordinary.push(
                self.monitor_ask_ai_button(
                    format!("monitor.ctr.ask_ai.{cid}"),
                    wb.monitor_ask_ai_container,
                    metrics,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_container(
                        session_id,
                        kind,
                        &item_for_ai,
                        stats_for_ai.as_ref(),
                        mounts_for_ai.as_deref(),
                        cx,
                    );
                }))
                .into_any_element(),
            );
        }
        table::commands(ordinary, dangerous, metrics)
            .debug_selector(move || format!("monitor.ctr.actions.{key}"))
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

/// The width of a share: with room for its bar in a wide table.
const fn share_width(wide: bool) -> f32 {
    if wide { COL_SHARE_WIDTH } else { COL_PCT_WIDTH }
}

/// The engine that answered, or the one that is asked for, and the privilege where it is not
/// the user's own.
fn container_target_label(
    state: Option<&SessionMonitorState>,
    kind: MonitorSourceKind,
    ux: &MonitorUxStrings,
) -> String {
    let name = |engine: ContainerEngine| match engine {
        ContainerEngine::Docker => ENGINE_DOCKER_SHORT,
        ContainerEngine::Podman => ENGINE_PODMAN_SHORT,
    };
    let answered = state
        .and_then(|st| st.container_overview.as_ref())
        .map(|overview| name(overview.engine));
    let mut label = match state.map(|st| st.engine_pref).unwrap_or_default() {
        ContainerEnginePreference::Auto => answered.unwrap_or(ux.engine_auto),
        ContainerEnginePreference::Docker => ENGINE_DOCKER_SHORT,
        ContainerEnginePreference::Podman => ENGINE_PODMAN_SHORT,
    }
    .to_owned();
    if kind != MonitorSourceKind::Local
        && state.is_some_and(|st| st.privilege == ContainerPrivilege::Sudo)
    {
        label.push_str(" · ");
        label.push_str(PRIVILEGE_SUDO_SHORT);
    }
    label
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
    table::state(label.to_owned(), tone, metrics)
}
