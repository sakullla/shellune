//! Host information and current resource readings for the monitor surface.

use super::*;

use shellune_ssh::monitor::ResourceSnapshot;

/// A single coherent observation shared by all the cards in one render.
struct ResourceData<'a> {
    session_id: SessionId,
    state: &'a SessionMonitorState,
    snapshot: &'a ResourceSnapshot,
    ux: &'static MonitorUxStrings,
    metrics: Metrics,
    two_columns: bool,
    trends: bool,
}

impl ResourceData<'_> {
    fn chart_height(&self) -> f32 {
        if self.two_columns {
            MONITOR_SPARKLINE_HEIGHT
        } else {
            MONITOR_INLINE_SPARKLINE_HEIGHT
        }
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Resources Tab (R1)
    // -----------------------------------------------------------------------

    pub(super) fn monitor_resources_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let state = self.monitor.get(session_id);
        let two_columns = self.monitor_two_columns(metrics);

        let mut content = div()
            .id("monitor.resources.scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .when_some(state, |content, state| {
                content.track_scroll(state.resources_scroll.handle(fullscreen))
            })
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "monitor.resources".to_owned());

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            content = content.child(problem);
        }

        let Some(st) = state else {
            return content.child(monitor_placeholders(3, metrics));
        };
        let Some(snap) = st.latest_resource.as_ref() else {
            if connected && st.last_error.is_none() {
                content = content.child(monitor_waiting(st, 3, ux, metrics));
            }
            return content;
        };

        let data = ResourceData {
            session_id,
            state: st,
            snapshot: snap,
            ux,
            metrics,
            two_columns,
            trends: st.sampler.history().len() >= 2,
        };
        content = content.child(self.monitor_time_window_bar(&data, cx));

        let cards = vec![
            self.monitor_cpu_card(&data, cx)
                .debug_selector(|| "monitor.card.cpu".to_owned()),
            self.monitor_memory_card(&data, cx)
                .debug_selector(|| "monitor.card.memory".to_owned()),
            self.monitor_disk_card(&data, kind, connected, cx)
                .debug_selector(|| "monitor.card.disk".to_owned()),
            self.monitor_net_card(&data, cx)
                .debug_selector(|| "monitor.card.network".to_owned()),
        ];
        content = content.children(monitor_card_rows(cards, two_columns, metrics));
        if !matches!(st.latest_disk_io, MonitorModuleStatus::NotProbed) {
            content = content.child(
                self.monitor_disk_io_card(&data, cx)
                    .debug_selector(|| "monitor.card.disk_io".to_owned()),
            );
        }

        let load_not_applicable =
            kind == MonitorSourceKind::Local && !ProcessPlatform::current().has_load_average();
        content.child(self.monitor_host_section(
            session_id,
            &snap.host,
            st.host_expanded,
            load_not_applicable,
            metrics,
            cx,
        ))
    }

    /// Selectable `1m / 5m / 15m` history time-window switcher for interactive resource charts (R8).
    fn monitor_time_window_bar(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let metrics = data.metrics;
        let ux = data.ux;
        let session_id = data.session_id;
        let active = data.state.time_window;
        let mut options = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF));
        for window in MonitorTimeWindow::ALL {
            let label = match window {
                MonitorTimeWindow::OneMinute => wb.monitor_window_1m,
                MonitorTimeWindow::FiveMinutes => wb.monitor_window_5m,
                MonitorTimeWindow::FifteenMinutes => wb.monitor_window_15m,
            };
            let selector = format!("monitor.window.{}", window.label());
            let option = self
                .monitor_stop(monitor_choice(selector, label, window == active, metrics))
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    if st.time_window != window {
                        st.time_window = window;
                        st.chart_hover = None;
                        cx.notify();
                    }
                }));
            options = options.child(option);
        }
        let show_count = self.monitor_surface_width(metrics) >= metrics.scale(MONITOR_NARROW_WIDTH);
        let mut title = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(ux.trends),
            );
        if show_count {
            let count = data
                .state
                .sampler
                .window_points(active)
                .into_iter()
                .filter(|point| {
                    point.cpu_percent.is_some()
                        || point.memory_percent.is_some()
                        || !point.disk_percents.is_empty()
                        || !point.net_rates.is_empty()
                })
                .count();
            title = title.child(if count < 2 {
                ux.trend_waiting.to_owned()
            } else {
                copy::fill(ux.sample_count, &[("count", &count.to_string())])
            });
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .debug_selector(|| "monitor.window.bar".to_owned())
            .child(title)
            .child(options)
    }

    /// CPU resource card with interactive percentage chart and expandable per-core bars (R8, R9).
    fn monitor_cpu_card(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let cpu_percent = snapshot.cpu_percent;
        let cpu_breakdown = snapshot.cpu_breakdown;
        let warming = state.cpu_is_warming();
        let cpu_cores = snapshot.host.cpu_cores;
        let per_core = &state.latest_cpu_cores;
        let cores_expanded = state.cpu_cores_expanded;
        let two_columns = data.two_columns;
        let series = trends.then(|| state.cpu_series());
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = resource_card(metrics);
        let title = match cpu_cores {
            Some(cores) => format!(
                "{} · {}",
                ux.cpu_label,
                copy::fill(ux.cores_unit, &[("count", &cores.to_string())])
            ),
            None => ux.cpu_label.to_owned(),
        };
        card = match cpu_percent {
            Some(pct) => card
                .child(monitor_usage_header(&title, Some(pct), ux, metrics))
                .when(!trends, |section| {
                    section.child(monitor_progress_bar(
                        pct,
                        theme::swatch(palette::ACCENT),
                        metrics,
                    ))
                }),
            None => card.child(monitor_card_header(
                &title,
                if warming {
                    ux.cpu_warming
                } else {
                    ux.metric_unavailable
                }
                .to_owned(),
                metrics,
            )),
        };
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Cpu,
                series,
                theme::swatch(palette::ACCENT),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        if let Some(breakdown) = cpu_breakdown {
            card = card.child(reading_detail(
                copy::fill(
                    ux.cpu_breakdown,
                    &[
                        ("user", &format!("{:.1}%", breakdown.user_percent)),
                        ("sys", &format!("{:.1}%", breakdown.system_percent)),
                        ("iowait", &format!("{:.1}%", breakdown.iowait_percent)),
                    ],
                ),
                metrics,
            ));
        }
        if let Some([one, five, fifteen]) = snapshot.host.load_avg {
            card = card.child(
                reading_detail(
                    format!(
                        "{}   {one:.2}  /  {five:.2}  /  {fifteen:.2}",
                        ux.load_label
                    ),
                    metrics,
                )
                .debug_selector(|| "monitor.cpu.load".to_owned()),
            );
        }
        if !matches!(per_core, MonitorModuleStatus::NotProbed) {
            let toggle_label = if cores_expanded {
                wb.monitor_per_core_collapse
            } else {
                wb.monitor_per_core_expand
            };
            card = card.child(
                self.monitor_stop(
                    components::disclosure(cores_expanded, toggle_label, String::new(), metrics)
                        .id("monitor.cpu.cores.toggle"),
                )
                .debug_selector(|| "monitor.cpu.cores.toggle".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.cpu_cores_expanded = !st.cpu_cores_expanded;
                    cx.notify();
                })),
            );
            if cores_expanded {
                match per_core {
                    MonitorModuleStatus::Available(cores) if !cores.is_empty() => {
                        let cols = if two_columns { 4 } else { 2 };
                        let mut grid = div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .debug_selector(|| "monitor.cpu.cores.grid".to_owned());
                        for chunk in cores.chunks(cols) {
                            let mut row = div()
                                .flex()
                                .w_full()
                                .min_w_0()
                                .gap(metrics.scale(spacing::TIGHT));
                            for core in chunk {
                                let core_idx = core.core_index;
                                let pct_text =
                                    format_percent(core.usage_percent, ux.metric_unavailable);
                                let pct = core.usage_percent.unwrap_or(0.0).clamp(0.0, 100.0);
                                row = row.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(metrics.scale(spacing::HAIRLINE))
                                        .debug_selector(move || {
                                            format!("monitor.cpu.core.{core_idx}")
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .text_size(metrics.caption_size())
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(theme::swatch(
                                                            palette::TEXT_MUTED,
                                                        ))
                                                        .child(core.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(theme::swatch(
                                                            palette::TEXT_PRIMARY,
                                                        ))
                                                        .child(pct_text),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(metrics.scale(PER_CORE_BAR_HEIGHT))
                                                .rounded(px(radius::SMALL))
                                                .bg(theme::swatch(palette::SURFACE_HOVER))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(gpui::relative(pct / 100.0))
                                                        .bg(usage_fill(
                                                            pct,
                                                            theme::swatch(palette::ACCENT),
                                                        )),
                                                ),
                                        ),
                                );
                            }
                            grid = grid.child(row);
                        }
                        card = card.child(grid);
                    }
                    MonitorModuleStatus::Unavailable { reason }
                    | MonitorModuleStatus::Error { detail: reason } => {
                        card = card.child(
                            div()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "monitor.cpu.cores.unavailable".to_owned())
                                .child(reason.clone()),
                        );
                    }
                    _ => {}
                }
            }
        }
        card
    }

    /// Memory & swap resource card with interactive percentage chart (R8).
    fn monitor_memory_card(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let memory = snapshot.memory;
        let swap = snapshot.swap;
        let series = trends.then(|| state.memory_series());
        let mut card = resource_card(metrics).child(monitor_usage_header(
            ux.memory_label,
            memory.map(|m| m.usage_percent),
            ux,
            metrics,
        ));
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Memory,
                series,
                theme::swatch(palette::POSITIVE),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        if let Some(m) = memory {
            let mut detail = format!(
                "{} / {} · {}",
                format_bytes(m.used_bytes),
                format_bytes(m.total_bytes),
                copy::fill(
                    ux.memory_available,
                    &[("avail", &format_bytes(m.available_bytes))],
                )
            );
            if let Some(cached) = m.cached_bytes {
                detail.push_str(" · ");
                detail.push_str(&copy::fill(
                    ux.memory_cached,
                    &[("cache", &format_bytes(cached))],
                ));
            }
            card = card
                .when(!trends, |section| {
                    section.child(monitor_memory_progress_bar(m, metrics))
                })
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "monitor.memory.detail".to_owned())
                        .child(detail),
                );
        }
        if let Some(s) = swap {
            let usage = format_percent(Some(s.usage_percent), ux.metric_unavailable);
            let size = format!(
                "{} / {}",
                format_bytes(s.used_bytes),
                format_bytes(s.total_bytes)
            );
            let color = usage_fill(s.usage_percent, theme::swatch(palette::TEXT_SECONDARY));
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "monitor.memory.swap".to_owned())
                    .child(ux.swap_label)
                    .child(div().flex_1().min_w_0().child(monitor_progress_bar(
                        s.usage_percent,
                        theme::swatch(palette::ACCENT),
                        metrics,
                    )))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(size),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_color(color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(usage),
                    ),
            );
        }
        card
    }

    /// The host's facts, folded until asked for: they rarely change and are not what a
    /// look at the monitor is for (R7).
    fn monitor_host_section(
        &self,
        session_id: SessionId,
        host: &HostSystemInfo,
        expanded: bool,
        load_not_applicable: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let mut hint = host
            .hostname
            .clone()
            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
        if let Some(uptime) = host.uptime_secs {
            hint.push_str(&format!(
                " · {} {}",
                ux.uptime_label,
                format_uptime(uptime, locale)
            ));
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.host".to_owned())
            .child(
                self.monitor_stop(
                    components::disclosure(expanded, ux.host_info, hint, metrics)
                        .id("monitor.host.toggle"),
                )
                .debug_selector(|| "monitor.host.toggle".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.host_expanded = !st.host_expanded;
                    cx.notify();
                })),
            )
            .when(expanded, |section| {
                section.child(monitor_host_card(
                    host,
                    load_not_applicable,
                    locale,
                    ux,
                    metrics,
                ))
            })
    }

    /// One dropdown for the mount point: system volumes left out, `/` first, long paths
    /// truncated with the full path in a tooltip (R2, R3).
    fn monitor_disk_selector(
        &self,
        session_id: SessionId,
        disks: &[DiskMountUsage],
        selected: Option<&str>,
        open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let ranked = ranked_disks(disks);
        let current = selected
            .map(str::to_owned)
            .or_else(|| ranked.first().map(|d| d.mount_point.clone()))
            .unwrap_or_default();
        let trigger = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.disk.picker",
                current.clone(),
                open,
                metrics,
            ))
            .tooltip(components::tooltip(format!(
                "{}: {current}",
                ux.disk_picker
            )))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::DiskMount, cx);
            }));
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(trigger);
        if open {
            let items = ranked
                .iter()
                .enumerate()
                .map(|(idx, disk)| {
                    let mount = disk.mount_point.clone();
                    let label = format!(
                        "{} · {}",
                        disk.mount_point,
                        format_percent(Some(disk.usage_percent), ux.metric_unavailable)
                    );
                    let on_pick: MenuPick = Box::new(move |view, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_disk_mount = Some(mount.clone());
                        st.chart_hover = None;
                        st.open_dropdown = None;
                        cx.notify();
                    });
                    (
                        label,
                        format!("monitor.disk.mount.{idx}"),
                        Some(disk.mount_point.as_str()) == selected,
                        on_pick,
                    )
                })
                .collect();
            column =
                column.child(self.monitor_dropdown_menu("monitor.disk.menu", items, metrics, cx));
        }
        column
    }

    fn monitor_disk_card(
        &self,
        data: &ResourceData<'_>,
        kind: MonitorSourceKind,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let disks = &snapshot.disks;
        let selected = state.selected_disk_mount.as_deref();
        let open = state.open_dropdown == Some(MonitorDropdown::DiskMount);
        let series = trends.then(|| state.selected_disk_series());
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = resource_card(metrics);
        let ranked = ranked_disks(disks);
        let active = selected
            .and_then(|m| disks.iter().find(|d| d.mount_point == m))
            .or_else(|| ranked.first().copied());
        let value = active.map(|d| d.usage_percent);
        card = card.child(monitor_usage_header(ux.disk_label, value, ux, metrics));
        let Some(disk) = active else {
            return card.child(reading_detail(ux.no_disks.to_owned(), metrics));
        };
        if !trends {
            card = card.child(monitor_progress_bar(
                disk.usage_percent,
                theme::swatch(palette::ACCENT),
                metrics,
            ));
        }
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Disk,
                series,
                theme::swatch(palette::ACCENT),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        let free = copy::fill(
            ux.disk_available,
            &[("free", &format_bytes(disk.available_bytes))],
        );
        card = card.child(reading_detail(
            format!(
                "{} / {} · {free}",
                format_bytes(disk.used_bytes),
                format_bytes(disk.total_bytes)
            ),
            metrics,
        ));

        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW));
        if ranked.len() > 1 {
            controls = controls.child(
                self.monitor_disk_selector(session_id, disks, selected, open, metrics, cx)
                    .min_w_0()
                    .max_w_full()
                    .when(open, |picker| picker.w_full()),
            );
            let other_high = ranked.iter().filter(|d| {
                d.mount_point != disk.mount_point
                    && d.usage_percent >= MONITOR_OTHER_DISK_WARN_PERCENT
            });
            let count = other_high.clone().count();
            if let Some(fullest) =
                other_high.max_by(|a, b| a.usage_percent.total_cmp(&b.usage_percent))
            {
                let mount = fullest.mount_point.clone();
                let usage = format_percent(Some(fullest.usage_percent), ux.metric_unavailable);
                let hint = copy::fill(ux.disk_jump, &[("mount", &mount), ("usage", &usage)]);
                controls = controls.child(
                    self.monitor_stop(div().id("monitor.disk.other_high"))
                        .flex()
                        .items_center()
                        .h(metrics.hit_target())
                        .gap(metrics.space(spacing::HAIRLINE))
                        .rounded(metrics.radius_small())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::WARNING))
                        .hover(|style| style.bg(theme::swatch(palette::WARNING_TINT)))
                        .debug_selector(|| "monitor.disk.other_high".to_owned())
                        .cursor_pointer()
                        .tooltip(components::tooltip(hint))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let state = view.monitor.ensure(session_id, &view.monitor_prefs);
                            state.selected_disk_mount = Some(mount.clone());
                            state.open_dropdown = None;
                            state.chart_hover = None;
                            cx.notify();
                        }))
                        .child(copy::fill(
                            ux.disk_other_high,
                            &[("count", &count.to_string())],
                        ))
                        .child(icons::icon(
                            Icon::ArrowRight,
                            metrics.small_icon_size(),
                            theme::swatch(palette::WARNING),
                        )),
                );
            }
        } else {
            controls = controls.child(monitor_detail_line(disk.mount_point.clone(), metrics));
        }
        if connected
            && kind == MonitorSourceKind::Ssh
            && self.allows(session_id, shellune_core::Capability::Files)
            && self.files.can_browse(session_id)
        {
            let mount = disk.mount_point.clone();
            controls = controls.child(
                self.monitor_stop(
                    components::icon_label_button_sized(
                        Icon::FolderOpen,
                        wb.monitor_open_in_sftp,
                        Variant::Ghost,
                        components::ButtonSize::Compact,
                        metrics,
                    )
                    .ml_auto()
                    .id("monitor.disk.open_sftp"),
                )
                .debug_selector(|| "monitor.disk.open_sftp".to_owned())
                .tooltip(components::tooltip(format!(
                    "{} · {mount}",
                    wb.monitor_open_in_sftp
                )))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.open_files_at_remote_path(session_id, &mount, cx);
                })),
            );
        }
        card.child(controls)
    }

    /// Block-device Disk I/O throughput card with device picker, interactive Read/Write chart,
    /// and isolated degraded state when OS counters are unavailable (R8, R9).
    fn monitor_disk_io_card(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let disk_io = &state.latest_disk_io;
        let selected = state.selected_disk_io_device.as_deref();
        let open = state.open_dropdown == Some(MonitorDropdown::DiskIoDevice);
        let series = trends.then(|| state.selected_disk_io_series());
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = resource_card(metrics);
        match disk_io {
            MonitorModuleStatus::Available(rates) if !rates.is_empty() => {
                let active = selected
                    .and_then(|dev| rates.iter().find(|r| r.device == dev))
                    .or_else(|| rates.iter().find(|r| r.active))
                    .or_else(|| rates.first());
                let header_value = active
                    .and_then(|r| r.busy_percent)
                    .map(|busy| format!("{busy:.0}%"))
                    .unwrap_or_default();
                card = card.child(monitor_card_header(
                    wb.monitor_disk_io_label,
                    header_value,
                    metrics,
                ));
                if let Some(rate) = active {
                    card = card.child(
                        rate_pair(metrics)
                            .child(monitor_legend_kv_row(
                                wb.monitor_disk_io_read,
                                rate_text(rate.read_bytes_per_sec, ux.metric_unavailable),
                                theme::swatch(palette::ACCENT),
                                metrics,
                            ))
                            .child(monitor_legend_kv_row(
                                wb.monitor_disk_io_write,
                                rate_text(rate.write_bytes_per_sec, ux.metric_unavailable),
                                theme::swatch(palette::POSITIVE),
                                metrics,
                            )),
                    );
                    if let Some((read_series, write_series)) = series {
                        card = card.children(self.monitor_interactive_rate_chart(
                            session_id,
                            MonitorChartKind::DiskIo,
                            (
                                wb.monitor_disk_io_read,
                                read_series,
                                theme::swatch(palette::ACCENT),
                            ),
                            (
                                wb.monitor_disk_io_write,
                                write_series,
                                theme::swatch(palette::POSITIVE),
                            ),
                            chart_hover,
                            trend_height,
                            ux,
                            metrics,
                            cx,
                        ));
                    }
                    card = card.child(reading_detail(
                        format!(
                            "{}: {} {} · {} {}",
                            ux.net_total,
                            wb.monitor_disk_io_read,
                            format_bytes(rate.read_bytes_total),
                            wb.monitor_disk_io_write,
                            format_bytes(rate.write_bytes_total)
                        ),
                        metrics,
                    ));
                }
                if rates.len() > 1 {
                    let current = active.map(|r| r.device.clone()).unwrap_or_default();
                    let trigger = self
                        .monitor_stop(monitor_dropdown_trigger(
                            "monitor.disk_io.picker",
                            current.clone(),
                            open,
                            metrics,
                        ))
                        .tooltip(components::tooltip(format!(
                            "{}: {current}",
                            wb.monitor_disk_io_label
                        )))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_toggle_dropdown(
                                session_id,
                                MonitorDropdown::DiskIoDevice,
                                cx,
                            );
                        }));
                    card = card.child(div().flex().min_w_0().child(trigger));
                    if open {
                        let items = rates
                            .iter()
                            .enumerate()
                            .map(|(idx, rate)| {
                                let dev = rate.device.clone();
                                let on_pick: MenuPick = Box::new(move |view, cx| {
                                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                    st.selected_disk_io_device = Some(dev.clone());
                                    st.chart_hover = None;
                                    st.open_dropdown = None;
                                    cx.notify();
                                });
                                (
                                    rate.device.clone(),
                                    format!("monitor.disk_io.device.{idx}"),
                                    Some(rate.device.as_str()) == selected,
                                    on_pick,
                                )
                            })
                            .collect();
                        card = card.child(self.monitor_dropdown_menu(
                            "monitor.disk_io.menu",
                            items,
                            metrics,
                            cx,
                        ));
                    }
                } else if let Some(rate) = active {
                    card = card.child(monitor_detail_line(rate.device.clone(), metrics));
                }
            }
            MonitorModuleStatus::Unavailable { reason }
            | MonitorModuleStatus::Error { detail: reason } => {
                card = card
                    .child(monitor_card_header(
                        wb.monitor_disk_io_label,
                        ux.metric_unavailable.to_owned(),
                        metrics,
                    ))
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.disk_io.unavailable".to_owned())
                            .child(reason.clone()),
                    );
            }
            _ => {
                card = card.child(monitor_card_header(
                    wb.monitor_disk_io_label,
                    ux.metric_unavailable.to_owned(),
                    metrics,
                ));
            }
        }
        card
    }

    fn monitor_net_selector(
        &self,
        session_id: SessionId,
        ifaces: &[NetInterfaceRate],
        selected: Option<&str>,
        open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let ranked = ranked_net_interfaces(ifaces);
        let current = selected
            .map(str::to_owned)
            .or_else(|| ranked.first().map(|n| n.name.clone()))
            .unwrap_or_default();
        let trigger = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.net.picker",
                current.clone(),
                open,
                metrics,
            ))
            .tooltip(components::tooltip(format!("{}: {current}", ux.net_picker)))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::NetIface, cx);
            }));
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(trigger);
        if open {
            let items = ranked
                .iter()
                .enumerate()
                .map(|(idx, iface)| {
                    let name = iface.name.clone();
                    let on_pick: MenuPick = Box::new(move |view, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_net_iface = Some(name.clone());
                        st.chart_hover = None;
                        st.open_dropdown = None;
                        cx.notify();
                    });
                    (
                        iface.name.clone(),
                        format!("monitor.net.iface.{idx}"),
                        Some(iface.name.as_str()) == selected,
                        on_pick,
                    )
                })
                .collect();
            column =
                column.child(self.monitor_dropdown_menu("monitor.net.menu", items, metrics, cx));
        }
        column
    }

    fn monitor_net_card(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let ifaces = &snapshot.net;
        let selected = state.selected_net_iface.as_deref();
        let open = state.open_dropdown == Some(MonitorDropdown::NetIface);
        let series = trends.then(|| state.selected_net_series());
        let mut card = resource_card(metrics);
        let active = state.active_interface(ifaces);
        let mut header = div()
            .flex()
            .items_center()
            .min_w_0()
            .justify_between()
            .gap(metrics.space(spacing::TIGHT))
            .child(monitor_card_header(
                ux.network_label,
                String::new(),
                metrics,
            ));
        if ifaces.len() > 1 && !open {
            header = header.child(
                self.monitor_net_selector(session_id, ifaces, selected, false, metrics, cx)
                    .min_w_0(),
            );
        } else if let Some(net) = active {
            header = header.child(monitor_detail_line(net.name.clone(), metrics));
        }
        card = card.child(header);
        let Some(net) = active else {
            return card.child(reading_detail(ux.no_interfaces.to_owned(), metrics));
        };
        if open && ifaces.len() > 1 {
            card = card
                .child(self.monitor_net_selector(session_id, ifaces, selected, open, metrics, cx));
        }
        card = card.child(
            rate_pair(metrics)
                .child(monitor_legend_kv_row(
                    ux.net_rx,
                    rate_text(net.rx_bytes_per_sec, ux.metric_unavailable),
                    theme::swatch(palette::ACCENT),
                    metrics,
                ))
                .child(monitor_legend_kv_row(
                    ux.net_tx,
                    rate_text(net.tx_bytes_per_sec, ux.metric_unavailable),
                    theme::swatch(palette::POSITIVE),
                    metrics,
                )),
        );
        if let Some((rx, tx)) = series {
            card = card.children(self.monitor_interactive_rate_chart(
                session_id,
                MonitorChartKind::Network,
                (ux.net_rx, rx, theme::swatch(palette::ACCENT)),
                (ux.net_tx, tx, theme::swatch(palette::POSITIVE)),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        card = card.child(reading_detail(
            format!(
                "{}: {} {} · {} {}",
                ux.net_total,
                ux.net_rx,
                format_bytes(net.rx_bytes_total),
                ux.net_tx,
                format_bytes(net.tx_bytes_total)
            ),
            metrics,
        ));
        card
    }
}

fn resource_card(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .gap(metrics.space(spacing::NARROW))
        .p(metrics.space(spacing::SNUG))
        .rounded(metrics.radius_medium())
        .bg(theme::swatch(palette::CANVAS))
        .border_1()
        .border_color(theme::swatch(palette::BORDER_SUBTLE))
}

fn monitor_card_header(label: &str, value: String, metrics: Metrics) -> Div {
    monitor_card_header_colored(label, value, theme::swatch(palette::TEXT_PRIMARY), metrics)
}

fn monitor_card_header_colored(
    label: &str,
    value: String,
    value_color: gpui::Rgba,
    metrics: Metrics,
) -> Div {
    let numeric = value.ends_with('%');
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(metrics.space(spacing::NARROW))
        .child(
            div()
                .flex_none()
                .text_size(metrics.label_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(label.to_owned()),
        )
        .when(!value.is_empty(), |row| {
            row.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(if numeric {
                        metrics.heading_size()
                    } else {
                        metrics.label_size()
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(value_color)
                    .child(value),
            )
        })
}

fn reading_detail(text: String, metrics: Metrics) -> Div {
    div()
        .min_w_0()
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(text)
}

/// A usage header whose value says "High" in words, not only in colour, at or above
/// [`MONITOR_HIGH_USAGE_PERCENT`] (R3), and tints amber at or above
/// [`MONITOR_WARNING_USAGE_PERCENT`].
fn monitor_usage_header(
    label: &str,
    percent: Option<f32>,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let high = percent.is_some_and(|p| p >= MONITOR_HIGH_USAGE_PERCENT);
    let elevated = !high && percent.is_some_and(|p| p >= MONITOR_WARNING_USAGE_PERCENT);
    let value = format_percent(percent, ux.metric_unavailable);
    let value = if high {
        format!("{}  {value}", ux.high_usage)
    } else {
        value
    };
    let color = if high {
        theme::swatch(palette::DANGER)
    } else if elevated {
        theme::swatch(palette::WARNING)
    } else {
        theme::swatch(palette::TEXT_PRIMARY)
    };
    monitor_card_header_colored(label, value, color, metrics)
}

fn rate_pair(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .min_w_0()
        .gap(metrics.space(spacing::NARROW))
}

fn monitor_legend_kv_row(key: &str, value: String, dot_color: gpui::Rgba, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.space(spacing::NARROW))
        .text_size(metrics.caption_size())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_none()
                        .size(metrics.scale(STATUS_DOT_SIZE))
                        .rounded_full()
                        .bg(dot_color),
                )
                .child(
                    div()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(key.to_owned()),
                ),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_right()
                .text_size(metrics.label_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(value),
        )
}

fn monitor_progress_bar(percent: f32, fill: gpui::Rgba, metrics: Metrics) -> Div {
    let clamped = percent.clamp(0.0, 100.0);
    let fill = usage_fill(percent, fill);
    div()
        .w_full()
        .h(metrics.scale(MONITOR_PROGRESS_BAR_HEIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE_HOVER))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(gpui::relative(clamped / 100.0))
                .rounded(px(radius::SMALL))
                .bg(fill),
        )
}

fn monitor_memory_progress_bar(memory: MemoryUsage, metrics: Metrics) -> Div {
    let used_pct = memory.usage_percent.clamp(0.0, 100.0);
    let fill = usage_fill(memory.usage_percent, theme::swatch(palette::POSITIVE));
    let cached_pct = memory
        .cached_bytes
        .filter(|_| memory.total_bytes > 0)
        .map(|cached| ((cached as f64 / memory.total_bytes as f64) * 100.0) as f32)
        .unwrap_or(0.0)
        .clamp(0.0, (100.0 - used_pct).max(0.0));
    div()
        .flex()
        .w_full()
        .h(metrics.scale(MONITOR_PROGRESS_BAR_HEIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE_HOVER))
        .overflow_hidden()
        .child(div().h_full().w(gpui::relative(used_pct / 100.0)).bg(fill))
        .when(cached_pct > 0.5, |bar| {
            bar.child(
                div()
                    .h_full()
                    .w(gpui::relative(cached_pct / 100.0))
                    .bg(theme::faded(theme::swatch(palette::ACCENT), 0.35)),
            )
        })
}

/// Host identity as a key-value grid; the load average is labelled 1/5/15 and, where the
/// platform has none (Windows), says "Not applicable" instead of 0 (R2, R3).
fn monitor_host_card(
    host: &HostSystemInfo,
    load_not_applicable: bool,
    locale: copy::Locale,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let missing = || ux.metric_unavailable.to_owned();
    let mut card = resource_card(metrics).debug_selector(|| "monitor.host.details".to_owned());
    let kernel = match (host.kernel.as_ref(), host.arch.as_ref()) {
        (Some(kernel), Some(arch)) => format!("{kernel} ({arch})"),
        (Some(kernel), None) => kernel.clone(),
        (None, Some(arch)) => arch.clone(),
        (None, None) => missing(),
    };
    let load = if load_not_applicable {
        ux.load_not_applicable.to_owned()
    } else {
        host.load_avg.map_or_else(missing, |load| {
            let base = format!("{:.2} / {:.2} / {:.2}", load[0], load[1], load[2]);
            match host.cpu_cores {
                Some(cores) => format!(
                    "{base} · {}",
                    copy::fill(ux.cores_unit, &[("count", &cores.to_string())])
                ),
                None => base,
            }
        })
    };
    let pairs: [(&str, String); 4] = [
        (ux.os_label, host.os_name.clone().unwrap_or_else(missing)),
        (
            if host.kernel.is_some() {
                ux.kernel_label
            } else {
                ux.arch_label
            },
            kernel,
        ),
        (
            ux.uptime_label,
            host.uptime_secs
                .map_or_else(missing, |secs| format_uptime(secs, locale)),
        ),
        (ux.load_label, load),
    ];
    for (key, value) in pairs {
        card = card.child(monitor_kv_row(key, value, metrics));
    }
    card
}
