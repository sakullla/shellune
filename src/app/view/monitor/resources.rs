//! The four resource sections and the host's facts (R7, ADR-8).
//!
//! Each section is a summary - its name, the current value and a small trend, with what
//! needs attention under it - and opens into the figures behind the value, the whole
//! chart and the details.

use super::*;

use shellune_ssh::monitor::ResourceSnapshot;

/// Room of the small trend beside a value, before scaling. It gives way first.
const SPARK_WIDTH: f32 = 96.0;
const SPARK_HEIGHT: f32 = 28.0;
/// One height for the summaries of a page: that of the two rates of the network, so two
/// summaries side by side stand on one line.
const PAGE_SUMMARY_HEIGHT: f32 = 40.0;
/// One edge for all four values, whatever their unit.
const VALUE_WIDTH: f32 = 92.0;
/// The least one processor core needs for its name and its figure.
const CORE_MIN_WIDTH: f32 = 104.0;
/// The most cores shown without being asked for.
const CORES_AT_A_GLANCE: usize = 16;

/// A single coherent observation shared by all the sections in one render.
struct ResourceData<'a> {
    session_id: SessionId,
    kind: MonitorSourceKind,
    connected: bool,
    state: &'a SessionMonitorState,
    snapshot: &'a ResourceSnapshot,
    ux: &'static MonitorUxStrings,
    metrics: Metrics,
    fullscreen: bool,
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

    fn open(&self, section: MonitorChartKind) -> bool {
        self.state.section_open(section)
    }
}

/// What a section says of itself: all but `line` while it is folded.
struct Summary {
    title: String,
    /// Which of several things the value is of, where the notes do not make sense without.
    subject: Option<String>,
    /// The usage the section is about, for the sections that have one.
    usage: Option<f32>,
    value: Div,
    trend: Option<AnyElement>,
    /// The figures behind the value, said once the section is open.
    line: String,
}

impl ShelluneView {
    pub(super) fn monitor_resources_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ux = monitor_ux_for(self.workspace.locale());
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
            .px(metrics.space(spacing::HAIRLINE))
            .py(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.resources".to_owned());

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            content = content.child(
                div()
                    .flex_none()
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HAIRLINE))
                    .child(problem),
            );
        }

        let Some(st) = state else {
            return content.child(monitor_placeholders(4, metrics));
        };
        let Some(snap) = st.latest_resource.as_ref() else {
            if connected && st.last_error.is_none() {
                content = content.child(
                    div()
                        .p(metrics.space(spacing::TIGHT))
                        .child(monitor_waiting(st, 4, ux, metrics)),
                );
            }
            return content;
        };

        let data = ResourceData {
            session_id,
            kind,
            connected,
            state: st,
            snapshot: snap,
            ux,
            metrics,
            fullscreen,
            two_columns,
            trends: st.sampler.history().len() >= 2,
        };
        let sections = vec![
            self.monitor_cpu_section(&data, cx),
            self.monitor_memory_section(&data, cx),
            self.monitor_disk_section(&data, cx),
            self.monitor_net_section(&data, cx),
        ];
        let load_not_applicable =
            kind == MonitorSourceKind::Local && !ProcessPlatform::current().has_load_average();
        let host = self.monitor_host_section(
            session_id,
            &snap.host,
            st.host_expanded,
            load_not_applicable,
            metrics,
            cx,
        );
        let rows = monitor_columns(sections, two_columns, metrics)
            .into_iter()
            .chain([host])
            .map(IntoElement::into_any_element);
        content.child(
            components::plain_section("monitor.sections", None, None, rows, metrics)
                .flex_none()
                .when(fullscreen, |sections| {
                    sections.gap(metrics.roomy(spacing::HAIRLINE, spacing::TIGHT))
                }),
        )
    }

    /// One section: the summary is the button that opens the details, `notes` stay in
    /// view either way.
    fn monitor_section(
        &self,
        data: &ResourceData<'_>,
        section: MonitorChartKind,
        summary: Summary,
        notes: Vec<Div>,
        details: Vec<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let (metrics, ux, session_id) = (data.metrics, data.ux, data.session_id);
        let open = data.open(section);
        let id = section.id();
        let high = summary
            .usage
            .is_some_and(|usage| usage >= MONITOR_HIGH_USAGE_PERCENT);
        let line = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(if data.fullscreen {
                metrics.roomy(spacing::TIGHT, spacing::BASE)
            } else {
                metrics.space(spacing::TIGHT)
            })
            .min_h(if data.fullscreen {
                metrics.scale(SPARK_HEIGHT) + metrics.roomy(0.0, PAGE_SUMMARY_HEIGHT - SPARK_HEIGHT)
            } else {
                metrics.scale(SPARK_HEIGHT)
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(summary.title),
                    )
                    .children(summary.subject.map(|subject| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(move || format!("monitor.section.{id}.subject"))
                            .child(subject)
                    }))
                    // High usage is said in a word, not only in colour (R3).
                    .when(high, |name| {
                        name.child(
                            monitor_state_label(ux.high_usage, Tone::Danger, metrics)
                                .debug_selector(move || format!("monitor.section.{id}.high")),
                        )
                    }),
            )
            // The whole chart below says it better once the section is open.
            .when(!open, |line| {
                line.child(
                    div()
                        .flex()
                        .items_center()
                        .w(metrics.scale(SPARK_WIDTH))
                        .min_w_0()
                        .h(metrics.scale(SPARK_HEIGHT))
                        .debug_selector(move || format!("monitor.section.{id}.trend"))
                        .children(summary.trend),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(metrics.scale(VALUE_WIDTH))
                    .debug_selector(move || format!("monitor.section.{id}.value"))
                    .child(summary.value),
            )
            .child(icons::icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ));
        let head = self
            .monitor_stop(div().id(SharedString::from(format!("monitor.section.{id}"))))
            .debug_selector(move || format!("monitor.section.{id}"))
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(if open {
                ux.section_hide
            } else {
                ux.section_show
            }))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor
                    .ensure(session_id, &view.monitor_prefs)
                    .toggle_section(section);
                cx.notify();
            }))
            .child(line);
        let figures = (open && !summary.line.is_empty()).then(|| {
            reading_detail(summary.line, metrics)
                .debug_selector(move || format!("monitor.{id}.detail"))
        });
        let body = |children: Vec<Div>, name: &'static str| {
            (!children.is_empty()).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(metrics.space(spacing::NARROW))
                    .px(metrics.space(spacing::TIGHT))
                    .debug_selector(move || format!("monitor.section.{id}.{name}"))
                    .children(children)
            })
        };
        div()
            .debug_selector(move || format!("monitor.card.{id}"))
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .child(head)
            .children(body(notes, "notes"))
            .children(
                open.then(|| body(figures.into_iter().chain(details).collect(), "details"))
                    .flatten(),
            )
    }

    fn monitor_cpu_section(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            ..
        } = *data;
        let color = theme::swatch(palette::ACCENT);
        let series = data.trends.then(|| state.cpu_series());
        let missing = if state.cpu_is_warming() {
            ux.cpu_warming
        } else {
            ux.metric_unavailable
        };
        let mut line = Vec::new();
        if let Some(cores) = snapshot.host.cpu_cores {
            line.push(copy::fill(ux.cores_unit, &[("count", &cores.to_string())]));
        }
        if let Some([one, five, fifteen]) = snapshot.host.load_avg {
            line.push(format!(
                "{} {one:.2} / {five:.2} / {fifteen:.2}",
                ux.load_label
            ));
        }
        let summary = Summary {
            title: ux.cpu_label.to_owned(),
            subject: None,
            usage: snapshot.cpu_percent,
            value: usage_value(snapshot.cpu_percent, missing, metrics),
            trend: usage_trend(series.as_ref(), snapshot.cpu_percent, color, metrics),
            line: line.join(" · "),
        };

        let mut details = Vec::new();
        if data.open(MonitorChartKind::Cpu) {
            details.extend(series.and_then(|series| {
                self.monitor_interactive_percent_chart(
                    session_id,
                    MonitorChartKind::Cpu,
                    series,
                    color,
                    state.chart_hover,
                    data.chart_height(),
                    ux,
                    metrics,
                    cx,
                )
            }));
            if let Some(breakdown) = snapshot.cpu_breakdown {
                details.push(reading_detail(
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
            details.extend(self.monitor_cores(data, cx));
        }
        self.monitor_section(
            data,
            MonitorChartKind::Cpu,
            summary,
            Vec::new(),
            details,
            cx,
        )
    }

    /// Every core's own load, foldable where there are many of them.
    fn monitor_cores(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Vec<Div> {
        let (metrics, ux, session_id) = (data.metrics, data.ux, data.session_id);
        let cores = match &data.state.latest_cpu_cores {
            MonitorModuleStatus::Available(cores) if !cores.is_empty() => cores,
            MonitorModuleStatus::Unavailable { reason }
            | MonitorModuleStatus::Error { detail: reason } => {
                return vec![
                    reading_detail(reason.clone(), metrics)
                        .debug_selector(|| "monitor.cpu.cores.unavailable".to_owned()),
                ];
            }
            _ => return Vec::new(),
        };
        let wb = workbench_ux_for(self.workspace.locale());
        let expanded = data
            .state
            .cpu_cores_expanded
            .unwrap_or(cores.len() <= CORES_AT_A_GLANCE);
        let toggle = self
            .monitor_stop(
                quiet_disclosure(
                    expanded,
                    if expanded {
                        wb.monitor_per_core_collapse
                    } else {
                        wb.monitor_per_core_expand
                    },
                    metrics,
                )
                .id("monitor.cpu.cores.toggle"),
            )
            .debug_selector(|| "monitor.cpu.cores.toggle".to_owned())
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor
                    .ensure(session_id, &view.monitor_prefs)
                    .cpu_cores_expanded = Some(!expanded);
                cx.notify();
            }));
        let mut parts = vec![div().child(toggle)];
        if expanded {
            let share = if data.two_columns { 2.0 } else { 1.0 };
            let room =
                self.monitor_surface_width(metrics) / share - metrics.space(spacing::SNUG) * 2.0;
            let cols = ((room / metrics.scale(CORE_MIN_WIDTH)).floor() as usize).clamp(1, 8);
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
                    let pct_text = format_percent(core.usage_percent, ux.metric_unavailable);
                    let pct = core.usage_percent.unwrap_or(0.0).clamp(0.0, 100.0);
                    row = row.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .debug_selector(move || format!("monitor.cpu.core.{core_idx}"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(metrics.caption_size())
                                    .font_family(crate::app::terminal::monospace_family())
                                    .child(
                                        div()
                                            .text_color(theme::swatch(palette::TEXT_MUTED))
                                            .child(core.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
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
                                            .bg(usage_fill(pct, theme::swatch(palette::ACCENT))),
                                    ),
                            ),
                    );
                }
                grid = grid.child(row);
            }
            parts.push(grid);
        }
        parts
    }

    fn monitor_memory_section(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            ..
        } = *data;
        let color = theme::swatch(palette::POSITIVE);
        let series = data.trends.then(|| state.memory_series());
        let usage = snapshot.memory.map(|m| m.usage_percent);
        let line = snapshot.memory.map_or_else(
            || ux.metric_unavailable.to_owned(),
            |m| {
                let mut line = format!(
                    "{} / {} · {}",
                    format_bytes(m.used_bytes),
                    format_bytes(m.total_bytes),
                    copy::fill(
                        ux.memory_available,
                        &[("avail", &format_bytes(m.available_bytes))],
                    )
                );
                if let Some(cached) = m.cached_bytes {
                    line.push_str(" · ");
                    line.push_str(&copy::fill(
                        ux.memory_cached,
                        &[("cache", &format_bytes(cached))],
                    ));
                }
                line
            },
        );
        let trend = usage_trend(series.as_ref(), usage, color, metrics);
        let summary = Summary {
            title: ux.memory_label.to_owned(),
            subject: None,
            usage,
            value: usage_value(usage, ux.metric_unavailable, metrics),
            trend,
            line,
        };

        let mut details = Vec::new();
        if data.open(MonitorChartKind::Memory) {
            let chart = series.and_then(|series| {
                self.monitor_interactive_percent_chart(
                    session_id,
                    MonitorChartKind::Memory,
                    series,
                    color,
                    state.chart_hover,
                    data.chart_height(),
                    ux,
                    metrics,
                    cx,
                )
            });
            details.extend(chart.or_else(|| {
                snapshot
                    .memory
                    .map(|memory| monitor_memory_progress_bar(memory, metrics))
            }));
            if let Some(swap) = snapshot.swap {
                details.push(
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
                            swap.usage_percent,
                            theme::swatch(palette::ACCENT),
                            metrics,
                        )))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(format!(
                                    "{} / {}",
                                    format_bytes(swap.used_bytes),
                                    format_bytes(swap.total_bytes)
                                )),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_color(usage_fill(
                                    swap.usage_percent,
                                    theme::swatch(palette::TEXT_SECONDARY),
                                ))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format_percent(
                                    Some(swap.usage_percent),
                                    ux.metric_unavailable,
                                )),
                        ),
                );
            }
        }
        self.monitor_section(
            data,
            MonitorChartKind::Memory,
            summary,
            Vec::new(),
            details,
            cx,
        )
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
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.host".to_owned())
            .child(
                self.monitor_stop(
                    // Its name stands under the names of the sections and its arrow under
                    // theirs, rather than an arrow in front of the name.
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .min_w_0()
                        .min_h(metrics.hit_target())
                        .px(metrics.space(spacing::TIGHT))
                        .rounded(metrics.radius_small())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                        .child(
                            div()
                                .text_size(metrics.label_size())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(ux.host_info),
                        )
                        .child(icons::icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        ))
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

    fn monitor_disk_section(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            ..
        } = *data;
        let section = MonitorChartKind::Disk;
        let color = theme::swatch(palette::ACCENT);
        let selected = state.selected_disk_mount.as_deref();
        let ranked = ranked_disks(&snapshot.disks);
        let active = selected
            .and_then(|m| snapshot.disks.iter().find(|d| d.mount_point == m))
            .or_else(|| ranked.first().copied());
        let Some(disk) = active else {
            let summary = Summary {
                title: ux.disk_label.to_owned(),
                subject: None,
                usage: None,
                value: usage_value(None, ux.metric_unavailable, metrics),
                trend: None,
                line: ux.no_disks.to_owned(),
            };
            let details = if data.open(section) {
                self.monitor_disk_io(data, cx).into_iter().collect()
            } else {
                Vec::new()
            };
            return self.monitor_section(data, section, summary, Vec::new(), details, cx);
        };
        let open = data.open(section);
        let series = data.trends.then(|| state.selected_disk_series());
        let summary = Summary {
            title: ux.disk_label.to_owned(),
            subject: (!open).then(|| disk.mount_point.clone()),
            usage: Some(disk.usage_percent),
            value: usage_value(Some(disk.usage_percent), ux.metric_unavailable, metrics),
            trend: usage_trend(series.as_ref(), Some(disk.usage_percent), color, metrics),
            line: format!(
                "{} · {} / {} · {}",
                disk.mount_point,
                format_bytes(disk.used_bytes),
                format_bytes(disk.total_bytes),
                copy::fill(
                    ux.disk_available,
                    &[("free", &format_bytes(disk.available_bytes))],
                )
            ),
        };

        let low = disk.usage_percent >= MONITOR_LOW_DISK_PERCENT;
        let mut files = self.monitor_open_mount(data, &disk.mount_point, cx);
        let mut notes = Vec::new();
        if low {
            notes.push(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::WARNING))
                    .debug_selector(|| "monitor.disk.low".to_owned())
                    .child(icons::icon(
                        Icon::AlertTriangle,
                        metrics.small_icon_size(),
                        theme::swatch(palette::WARNING),
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(copy::fill(
                        ux.disk_low,
                        &[("free", &format_bytes(disk.available_bytes))],
                    )))
                    .children(files.take()),
            );
        }
        let other_low = ranked.iter().filter(|d| {
            d.mount_point != disk.mount_point && d.usage_percent >= MONITOR_LOW_DISK_PERCENT
        });
        let count = other_low.clone().count();
        if let Some(fullest) = other_low.max_by(|a, b| a.usage_percent.total_cmp(&b.usage_percent))
        {
            let mount = fullest.mount_point.clone();
            let usage = format_percent(Some(fullest.usage_percent), ux.metric_unavailable);
            let hint = copy::fill(ux.disk_jump, &[("mount", &mount), ("usage", &usage)]);
            notes.push(
                div().flex().child(
                    self.monitor_stop(div().id("monitor.disk.other_high"))
                        .flex()
                        .items_center()
                        .h(metrics.hit_target())
                        .gap(metrics.space(spacing::NARROW))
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
                        .child(icons::icon(
                            Icon::AlertTriangle,
                            metrics.small_icon_size(),
                            theme::swatch(palette::WARNING),
                        ))
                        .child(copy::fill(
                            ux.disk_other_high,
                            &[("count", &count.to_string())],
                        ))
                        .child(icons::icon(
                            Icon::ArrowRight,
                            metrics.small_icon_size(),
                            theme::swatch(palette::WARNING),
                        )),
                ),
            );
        }

        let mut details = Vec::new();
        if open {
            details.extend(series.and_then(|series| {
                self.monitor_interactive_percent_chart(
                    session_id,
                    section,
                    series,
                    color,
                    state.chart_hover,
                    data.chart_height(),
                    ux,
                    metrics,
                    cx,
                )
            }));
            let picking = state.open_dropdown == Some(MonitorDropdown::DiskMount);
            let mut controls = div()
                .ml(-metrics.space(spacing::TIGHT))
                .flex()
                .flex_wrap()
                .items_center()
                .min_w_0()
                .gap(metrics.space(spacing::NARROW));
            let several = ranked.len() > 1;
            if several {
                controls = controls.child(
                    self.monitor_disk_selector(
                        session_id,
                        &snapshot.disks,
                        selected,
                        picking,
                        metrics,
                        cx,
                    )
                    .min_w_0()
                    .max_w_full()
                    .when(picking, |picker| picker.w_full()),
                );
            }
            if several || files.is_some() {
                details.push(controls.children(files.map(|button| div().ml_auto().child(button))));
            }
            details.extend(self.monitor_disk_io(data, cx));
        }
        self.monitor_section(data, section, summary, notes, details, cx)
    }

    /// The way from a mount point to its files, on a host whose files can be browsed.
    fn monitor_open_mount(
        &self,
        data: &ResourceData<'_>,
        mount: &str,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (metrics, session_id) = (data.metrics, data.session_id);
        let reachable = data.connected
            && data.kind == MonitorSourceKind::Ssh
            && self.allows(session_id, shellune_core::Capability::Files)
            && self.files.can_browse(session_id);
        reachable.then(|| {
            let wb = workbench_ux_for(self.workspace.locale());
            let mount = mount.to_owned();
            self.monitor_stop(
                components::icon_label_button_sized(
                    Icon::FolderOpen,
                    wb.monitor_open_in_sftp,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("monitor.disk.open_sftp"),
            )
            .debug_selector(|| "monitor.disk.open_sftp".to_owned())
            .tooltip(components::tooltip(format!(
                "{} · {mount}",
                wb.monitor_open_in_sftp
            )))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.open_files_at_remote_path(session_id, &mount, cx);
            }))
        })
    }

    /// Block-device throughput among the disk's details: the device picker, the read and
    /// write chart, and the reason when the counters are unavailable (R8, R9).
    fn monitor_disk_io(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Option<Div> {
        let ResourceData {
            session_id,
            state,
            metrics,
            ux,
            trends,
            ..
        } = *data;
        let disk_io = &state.latest_disk_io;
        if matches!(disk_io, MonitorModuleStatus::NotProbed) {
            return None;
        }
        let chart_hover = state.chart_hover;
        let trend_height = data.chart_height();
        let selected = state.selected_disk_io_device.as_deref();
        let open = state.open_dropdown == Some(MonitorDropdown::DiskIoDevice);
        let series = trends.then(|| state.selected_disk_io_series());
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .debug_selector(|| "monitor.card.disk_io".to_owned());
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
                card = card.child(io_heading(wb.monitor_disk_io_label, header_value, metrics));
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
                    .child(io_heading(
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
                card = card.child(io_heading(
                    wb.monitor_disk_io_label,
                    ux.metric_unavailable.to_owned(),
                    metrics,
                ));
            }
        }
        Some(card)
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

    fn monitor_net_section(&self, data: &ResourceData<'_>, cx: &mut Context<Self>) -> Div {
        let ResourceData {
            session_id,
            state,
            snapshot,
            metrics,
            ux,
            ..
        } = *data;
        let section = MonitorChartKind::Network;
        let colors = (
            theme::swatch(palette::ACCENT),
            theme::swatch(palette::POSITIVE),
        );
        let Some(net) = state.active_interface(&snapshot.net) else {
            let summary = Summary {
                title: ux.network_label.to_owned(),
                subject: None,
                usage: None,
                value: usage_value(None, ux.metric_unavailable, metrics),
                trend: None,
                line: ux.no_interfaces.to_owned(),
            };
            return self.monitor_section(data, section, summary, Vec::new(), Vec::new(), cx);
        };
        let series = data.trends.then(|| state.selected_net_series());
        let rate = |arrow: &'static str, rate: Option<f64>, color: gpui::Rgba| {
            div()
                .flex()
                .justify_end()
                .gap(metrics.space(spacing::HAIRLINE))
                .whitespace_nowrap()
                .child(div().text_color(color).child(arrow))
                .child(rate_text(rate, ux.metric_unavailable))
        };
        let summary = Summary {
            title: ux.network_label.to_owned(),
            subject: None,
            usage: None,
            value: div()
                .flex()
                .flex_col()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(rate("↓", net.rx_bytes_per_sec, colors.0))
                .child(rate("↑", net.tx_bytes_per_sec, colors.1)),
            trend: series
                .as_ref()
                .and_then(|series| charts::rate_sparkline(series, colors)),
            line: format!(
                "{} · {} {} {} · {} {}",
                net.name,
                ux.net_total,
                ux.net_rx,
                format_bytes(net.rx_bytes_total),
                ux.net_tx,
                format_bytes(net.tx_bytes_total)
            ),
        };

        let mut details = Vec::new();
        if data.open(section) {
            details.extend(series.and_then(|(rx, tx)| {
                self.monitor_interactive_rate_chart(
                    session_id,
                    section,
                    (ux.net_rx, rx, colors.0),
                    (ux.net_tx, tx, colors.1),
                    state.chart_hover,
                    data.chart_height(),
                    ux,
                    metrics,
                    cx,
                )
            }));
            if snapshot.net.len() > 1 {
                let picking = state.open_dropdown == Some(MonitorDropdown::NetIface);
                details.push(
                    div()
                        .flex()
                        .min_w_0()
                        .ml(-metrics.space(spacing::TIGHT))
                        .child(
                            self.monitor_net_selector(
                                session_id,
                                &snapshot.net,
                                state.selected_net_iface.as_deref(),
                                picking,
                                metrics,
                                cx,
                            )
                            .min_w_0()
                            .when(picking, |picker| picker.w_full()),
                        ),
                );
            }
        }
        self.monitor_section(data, section, summary, Vec::new(), details, cx)
    }
}

/// `sections` one under another, or two to a row when there is room (R8).
fn monitor_columns(sections: Vec<Div>, two_columns: bool, metrics: Metrics) -> Vec<Div> {
    if !two_columns {
        return sections;
    }
    let mut rows = Vec::with_capacity(sections.len().div_ceil(2));
    let mut sections = sections.into_iter();
    while let Some(left) = sections.next() {
        let right = sections.next().unwrap_or_else(div);
        rows.push(
            div()
                .flex()
                .w_full()
                .min_w_0()
                .gap(metrics.roomy(spacing::WIDE, spacing::SPACIOUS))
                .child(left.flex_1())
                .child(right.flex_1()),
        );
    }
    rows
}

/// A disclosure without an edge: it stands among a section's own lines.
fn quiet_disclosure(open: bool, title: impl Into<SharedString>, metrics: Metrics) -> Div {
    components::disclosure(open, title, "", metrics)
        .border_0()
        .min_h(metrics.hit_target())
        .px(px(0.0))
}

/// The current usage, amber from [`MONITOR_WARNING_USAGE_PERCENT`] and red from
/// [`MONITOR_HIGH_USAGE_PERCENT`].
fn usage_value(percent: Option<f32>, missing: &str, metrics: Metrics) -> Div {
    let value = div().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD);
    match percent.filter(|p| p.is_finite()) {
        Some(percent) => value
            .text_size(metrics.title_size())
            .text_color(usage_fill(percent, theme::swatch(palette::TEXT_PRIMARY)))
            .child(format_percent(Some(percent), missing)),
        None => value
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(missing.to_owned()),
    }
}

/// The small trend, or the usage as a bar until there are two samples to join.
fn usage_trend(
    series: Option<&TrendSeriesF32>,
    usage: Option<f32>,
    color: gpui::Rgba,
    metrics: Metrics,
) -> Option<AnyElement> {
    series
        .and_then(|series| charts::percent_sparkline(series, color))
        .or_else(|| {
            usage.map(|usage| monitor_progress_bar(usage, color, metrics).into_any_element())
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

/// The heading of the throughput block: its name, and how busy the device is.
fn io_heading(label: &str, value: String, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.space(spacing::NARROW))
        .text_size(metrics.caption_size())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(label.to_owned())
        .child(value)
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
    let mut card = div()
        .flex()
        .flex_col()
        .gap(metrics.space(spacing::HAIRLINE))
        .px(metrics.space(spacing::TIGHT))
        .debug_selector(|| "monitor.host.details".to_owned());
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
    let pairs: [(&str, String); 5] = [
        (
            ux.hostname_label,
            host.hostname.clone().unwrap_or_else(missing),
        ),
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
