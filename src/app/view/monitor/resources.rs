//! The four resource cards and the host's facts (R1, R2, ADR-8).
//!
//! Each card says its value, the figure behind it and the trend without being asked, with
//! what needs attention beside its name, and opens into the scale of the chart and the rest
//! of the details.

use super::*;
use crate::app::monitor::changed_card_height;

use shellune_ssh::monitor::ResourceSnapshot;

/// The same word in every language, so it is not in the copy.
const CPU_TITLE: &str = "CPU";
/// The line of a card's value, before scaling, whatever stands in it.
const READING_HEIGHT: f32 = 30.0;
/// The height of the trend in a panel and on a page: the least, and the most it grows to
/// where the window has room left.
const PANEL_TREND_HEIGHTS: (f32, f32) = (36.0, 120.0);
const PAGE_TREND_HEIGHTS: (f32, f32) = (64.0, 320.0);
/// The names of the host's facts where they stand one under another.
const FACT_NAME_WIDTH: f32 = 92.0;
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

    /// What stands in for a trend that has no two points to join, in its place: the usage as
    /// a bar where there is one, and why there is no line.
    fn no_trend(&self, bar: Option<Div>) -> AnyElement {
        let sampling = self.connected && self.state.should_poll() && !self.trends;
        let words = if sampling {
            self.ux.trend_collecting
        } else {
            self.ux.trend_missing
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .justify_center()
            .gap(self.metrics.space(spacing::NARROW))
            .border_y_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "monitor.trend.missing".to_owned())
            .children(bar)
            .child(monitor_detail_line(words.to_owned(), self.metrics))
            .into_any_element()
    }

    /// The trend of a usage, or its bar.
    fn usage_trend(
        &self,
        series: Option<&TrendSeriesF32>,
        usage: Option<f32>,
        color: gpui::Rgba,
    ) -> AnyElement {
        series
            .and_then(|series| charts::percent_sparkline(series, color))
            .unwrap_or_else(|| {
                self.no_trend(usage.map(|usage| monitor_progress_bar(usage, color, self.metrics)))
            })
    }
}

/// What a card says of itself, folded or not, but for `line`.
struct Summary {
    title: &'static str,
    /// Which of several things the value is of.
    subject: Option<String>,
    /// The usage the card is about, for those that have one.
    usage: Option<f32>,
    value: Div,
    /// The figure behind the value, on its line.
    brief: Option<String>,
    /// What the figure leaves out, under the pointer.
    hint: Option<String>,
    trend: AnyElement,
    /// The figures the folded card does not say, once it is open. Empty when there are none.
    line: String,
    /// What is wrong, beside the name.
    alerts: Vec<AnyElement>,
}

/// The line of a usage: its own hue until it is high.
fn trend_color(usage: Option<f32>, hue: theme::Token) -> gpui::Rgba {
    theme::swatch(if is_high(usage) { palette::DANGER } else { hue })
}

fn is_high(usage: Option<f32>) -> bool {
    usage.is_some_and(|usage| usage >= MONITOR_HIGH_USAGE_PERCENT)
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

        let gap = if fullscreen {
            metrics.roomy(spacing::SNUG, spacing::BASE)
        } else {
            metrics.space(spacing::TIGHT)
        };
        // The column is at least as tall as the room, so the cards share what is left of it.
        let mut board = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_h_full()
            .min_w_0()
            .gap(gap)
            .debug_selector(|| "monitor.sections".to_owned());
        let problem = self.monitor_problem(session_id, kind, connected, metrics, cx);
        let has_problem = problem.is_some();
        board = board.children(problem);
        let (above, below) = (
            metrics.space(spacing::HAIRLINE),
            if fullscreen {
                metrics.roomy(spacing::SNUG, spacing::LOOSE)
            } else {
                metrics.space(spacing::SNUG)
            },
        );
        let padding = above + below;
        let content = div()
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
            .px(metrics.space(spacing::SNUG))
            .pt(above)
            .pb(below)
            .debug_selector(|| "monitor.resources".to_owned());

        let Some((st, snap)) = state.and_then(|st| Some((st, st.latest_resource.as_ref()?))) else {
            let waiting = state.is_none_or(|st| connected && st.last_error.is_none());
            let paused = state.is_some_and(|st| st.paused && !st.in_flight);
            return content.child(board.when(waiting, |board| {
                if paused {
                    return board.child(
                        components::card(metrics)
                            .child(monitor_empty_row(ux.paused_empty, metrics))
                            .debug_selector(|| "monitor.paused.empty".to_owned()),
                    );
                }
                let cards =
                    [CPU_TITLE, ux.memory_label, ux.disk_label, ux.network_label].map(|title| {
                        let card = resource_card(fullscreen, metrics)
                            .child(components::card_heading(title, None, None, metrics))
                            .child(monitor_placeholders(2, metrics));
                        (card, false)
                    });
                board.child(card_grid(cards.into(), two_columns, gap, None))
            }));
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
        let limits = CardLimits::new(fullscreen, metrics);
        let cards = vec![
            (
                self.monitor_cpu_section(&data, cx),
                data.open(MonitorChartKind::Cpu),
            ),
            (
                self.monitor_memory_section(&data, cx),
                data.open(MonitorChartKind::Memory),
            ),
            (
                self.monitor_disk_section(&data, cx),
                data.open(MonitorChartKind::Disk),
            ),
            (
                self.monitor_net_section(&data, cx),
                data.open(MonitorChartKind::Network),
            ),
        ];
        let load_not_applicable =
            kind == MonitorSourceKind::Local && !ProcessPlatform::current().has_load_average();
        let locale = self.workspace.locale();
        let stacked = two_columns && cards.iter().any(|(_, open)| *open);
        let folded_height = st.folded_card_height.clone();
        let area = if stacked {
            card_stacks(cards, gap, limits.clamp(folded_height.get()))
        } else {
            card_grid(cards, two_columns, gap, Some(limits.most))
        };
        if two_columns {
            // How tall a folded card is when all of them are, which the stacks go by: half of
            // what the problem above the cards and the host below them leave of the view.
            let view = st.resources_scroll.handle(fullscreen).clone();
            let area_index = usize::from(has_problem);
            board = board.on_children_prepainted(move |children, window, cx| {
                let others = children
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != area_index)
                    .fold(padding, |sum, (_, child)| sum + child.size.height + gap);
                let height = limits.clamp((view.bounds().size.height - others - gap) / 2.0);
                let kept = folded_height.get();
                if let Some(height) = changed_card_height(kept, height, window.scale_factor()) {
                    folded_height.set(height);
                    if stacked {
                        window.defer(cx, |window, _| window.refresh());
                    }
                }
            });
        }
        content.child(board.child(area).child(monitor_host_card(
            &snap.host,
            load_not_applicable,
            fullscreen,
            two_columns,
            locale,
            metrics,
        )))
    }

    /// One card: its name is the button that opens the details, `notes` stay in view either
    /// way. `chart` is the whole chart, which takes the place of the trend once it is open.
    #[allow(clippy::too_many_arguments)]
    fn monitor_section(
        &self,
        data: &ResourceData<'_>,
        section: MonitorChartKind,
        summary: Summary,
        chart: Option<Div>,
        notes: Vec<Div>,
        details: Vec<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let (metrics, ux, session_id) = (data.metrics, data.ux, data.session_id);
        let open = data.open(section);
        let id = section.id();
        let mut end = Vec::new();
        // High usage is said in a word, not only in colour (R1). A disk says it is full.
        if is_high(summary.usage) && section != MonitorChartKind::Disk {
            end.push(
                monitor_state_label(ux.high_usage, Tone::Danger, metrics)
                    .debug_selector(move || format!("monitor.section.{id}.high"))
                    .into_any_element(),
            );
        }
        end.extend(summary.alerts);
        end.push(
            icons::icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            )
            .into_any_element(),
        );
        let end = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .children(end)
            .into_any_element();
        let out = metrics.space(spacing::NARROW);
        let head = self
            .monitor_stop(
                section_heading(id, summary.title, summary.subject, end, metrics)
                    .id(SharedString::from(format!("monitor.section.{id}"))),
            )
            .debug_selector(move || format!("monitor.section.{id}"))
            .w_auto()
            // The fill under the pointer reaches past the words, which keep the card's edge.
            .mx(-out)
            .px(out)
            .h(px(theme::HIT_TARGET).max(metrics.scale(theme::HIT_TARGET)))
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
            }));
        let reading = div()
            .flex()
            .flex_none()
            .items_baseline()
            .justify_between()
            .min_w_0()
            .h(metrics.scale(READING_HEIGHT))
            .line_height(metrics.scale(READING_HEIGHT))
            .gap(metrics.space(spacing::SNUG))
            .child(
                summary
                    .value
                    .debug_selector(move || format!("monitor.section.{id}.value")),
            )
            .children(summary.brief.map(|brief| {
                components::tabular(div())
                    .id(SharedString::from(format!("monitor.section.{id}.brief")))
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("monitor.section.{id}.brief"))
                    .when_some(summary.hint, |brief, hint| {
                        brief.tooltip(components::tooltip(hint))
                    })
                    .child(brief)
            }));
        let (least, most) = trend_heights(data.fullscreen);
        let trend = match chart {
            Some(chart) => chart.max_h(metrics.scale(PAGE_TREND_HEIGHTS.1)),
            // The trend and what stands in for it take the same room, so a card keeps its
            // height when the second sample arrives.
            None => div()
                .relative()
                .flex_grow()
                .flex_shrink_0()
                .w_full()
                .min_h(metrics.scale(least))
                .max_h(metrics.scale(most))
                .debug_selector(move || format!("monitor.section.{id}.trend"))
                .child(div().absolute().inset_0().child(summary.trend)),
        };
        let figures = (open && !summary.line.is_empty()).then(|| {
            reading_detail(summary.line, metrics)
                .debug_selector(move || format!("monitor.{id}.detail"))
        });
        let body = |children: Vec<Div>, name: &'static str| {
            (!children.is_empty()).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(move || format!("monitor.section.{id}.{name}"))
                    .children(children)
            })
        };
        resource_card(data.fullscreen, metrics)
            .debug_selector(move || format!("monitor.card.{id}"))
            .child(head)
            .child(reading)
            .child(trend)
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
        let color = trend_color(snapshot.cpu_percent, palette::CHART_CPU);
        let series = data.trends.then(|| state.cpu_series());
        let missing = if state.cpu_is_warming() {
            ux.cpu_warming
        } else {
            ux.metric_unavailable
        };
        let figures = |load_label: &str| {
            let cores = snapshot
                .host
                .cpu_cores
                .map(|cores| copy::fill(ux.cores_unit, &[("count", &cores.to_string())]));
            let load = snapshot.host.load_avg.map(|[one, five, fifteen]| {
                format!("{load_label} {one:.2} / {five:.2} / {fifteen:.2}")
            });
            let figures: Vec<_> = cores.into_iter().chain(load).collect();
            figures.join(" · ")
        };
        let brief = figures(ux.load_short);
        let summary = Summary {
            title: CPU_TITLE,
            subject: None,
            usage: snapshot.cpu_percent,
            value: usage_value(snapshot.cpu_percent, missing, metrics),
            hint: snapshot.host.load_avg.map(|_| figures(ux.load_label)),
            brief: (!brief.is_empty()).then_some(brief),
            trend: data.usage_trend(series.as_ref(), snapshot.cpu_percent, color),
            line: String::new(),
            alerts: Vec::new(),
        };

        let mut details = Vec::new();
        let mut chart = None;
        if data.open(MonitorChartKind::Cpu) {
            chart = series.and_then(|series| {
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
            });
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
            chart,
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
            // The page's margins, the gap between two cards and the cards' own padding.
            let margin = metrics.space(spacing::SNUG) * 2.0;
            let padding = metrics.space(spacing::BASE) * 2.0;
            let width = self.monitor_surface_width(metrics) - margin;
            let room = if data.two_columns {
                (width - metrics.space(spacing::BASE)) / 2.0 - padding
            } else {
                width - padding
            };
            let cols = ((room / metrics.scale(CORE_MIN_WIDTH)).floor() as usize).clamp(1, 8);
            let mut grid = div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "monitor.cpu.cores.grid".to_owned());
            for chunk in cores.chunks(cols) {
                let mut row = div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::BASE));
                for core in chunk {
                    let core_idx = core.core_index;
                    let pct_text = format_percent(core.usage_percent, ux.metric_unavailable);
                    let pct = core.usage_percent.unwrap_or(0.0).clamp(0.0, 100.0);
                    row =
                        row.child(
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
                                        .child(
                                            div()
                                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                                .child(core.label.clone()),
                                        )
                                        .child(
                                            components::tabular(div())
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
                                        .child(div().h_full().w(gpui::relative(pct / 100.0)).bg(
                                            usage_fill(pct, theme::swatch(palette::CHART_CPU)),
                                        )),
                                ),
                        );
                }
                // A short last row keeps the columns of the others.
                let missing = cols.min(cores.len()) - chunk.len();
                grid = grid.child(row.children((0..missing).map(|_| div().flex_1())));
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
        let series = data.trends.then(|| state.memory_series());
        let usage = snapshot.memory.map(|m| m.usage_percent);
        let color = trend_color(usage, palette::CHART_MEMORY);
        let line = snapshot.memory.map_or_else(String::new, |m| {
            let mut line = copy::fill(
                ux.memory_available,
                &[("avail", &format_bytes(m.available_bytes))],
            );
            if let Some(cached) = m.cached_bytes {
                line.push_str(" · ");
                line.push_str(&copy::fill(
                    ux.memory_cached,
                    &[("cache", &format_bytes(cached))],
                ));
            }
            line
        });
        let trend = series
            .as_ref()
            .and_then(|series| charts::percent_sparkline(series, color))
            .unwrap_or_else(|| {
                data.no_trend(
                    snapshot
                        .memory
                        .map(|memory| monitor_memory_progress_bar(memory, metrics)),
                )
            });
        let summary = Summary {
            title: ux.memory_label,
            subject: None,
            usage,
            value: usage_value(usage, ux.metric_unavailable, metrics),
            brief: snapshot
                .memory
                .map(|m| used_of_total(m.used_bytes, m.total_bytes)),
            hint: None,
            trend,
            line,
            alerts: Vec::new(),
        };

        let mut details = Vec::new();
        let mut chart = None;
        if data.open(MonitorChartKind::Memory) {
            chart = series.and_then(|series| {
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
            chart,
            Vec::new(),
            details,
            cx,
        )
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
        let selected = state.selected_disk_mount.as_deref();
        let ranked = ranked_disks(&snapshot.disks);
        let active = selected
            .and_then(|m| snapshot.disks.iter().find(|d| d.mount_point == m))
            .or_else(|| ranked.first().copied());
        let Some(disk) = active else {
            let summary = Summary {
                title: ux.disk_label,
                subject: None,
                usage: None,
                value: usage_value(None, ux.metric_unavailable, metrics),
                brief: Some(ux.no_disks.to_owned()),
                hint: None,
                trend: data.no_trend(None),
                line: String::new(),
                alerts: Vec::new(),
            };
            let details = if data.open(section) {
                self.monitor_disk_io(data, cx).into_iter().collect()
            } else {
                Vec::new()
            };
            return self.monitor_section(data, section, summary, None, Vec::new(), details, cx);
        };
        let open = data.open(section);
        let color = trend_color(Some(disk.usage_percent), palette::CHART_DISK);
        let series = data.trends.then(|| state.selected_disk_series());
        let mut alerts = Vec::new();
        let low = disk.usage_percent >= MONITOR_LOW_DISK_PERCENT;
        if low {
            alerts.push(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .whitespace_nowrap()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::WARNING))
                    .debug_selector(|| "monitor.disk.low".to_owned())
                    .child(icons::icon(
                        Icon::AlertTriangle,
                        metrics.small_icon_size(),
                        theme::swatch(palette::WARNING),
                    ))
                    .child(copy::fill(
                        ux.disk_low,
                        &[("free", &format_bytes(disk.available_bytes))],
                    ))
                    .into_any_element(),
            );
        }
        let mut notes = Vec::new();
        if let Some(others) = self.monitor_other_low_disks(data, &ranked, &disk.mount_point, cx) {
            alerts.push(others.into_any_element());
        }
        // In a panel the warnings have a line of their own, and the name of the mount point
        // the room beside the title.
        if !data.two_columns && !alerts.is_empty() {
            notes.push(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(metrics.space(spacing::TIGHT))
                    .children(std::mem::take(&mut alerts)),
            );
        }
        let files = self.monitor_open_mount(data, &disk.mount_point, cx);
        let summary = Summary {
            title: ux.disk_label,
            subject: Some(disk.mount_point.clone()),
            usage: Some(disk.usage_percent),
            value: usage_value(Some(disk.usage_percent), ux.metric_unavailable, metrics),
            brief: Some(used_of_total(disk.used_bytes, disk.total_bytes)),
            // A long path is cut beside the name.
            hint: Some(disk.mount_point.clone()),
            trend: data.usage_trend(series.as_ref(), Some(disk.usage_percent), color),
            // The whole path, which is cut beside the name. The warning about a full disk says
            // what is left.
            line: if low {
                disk.mount_point.clone()
            } else {
                format!(
                    "{} · {}",
                    disk.mount_point,
                    copy::fill(
                        ux.disk_available,
                        &[("free", &format_bytes(disk.available_bytes))],
                    )
                )
            },
            alerts,
        };

        let mut chart = None;
        let mut details = Vec::new();
        if open {
            chart = series.and_then(|series| {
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
            });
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
        self.monitor_section(data, section, summary, chart, notes, details, cx)
    }

    /// Names how many mounts other than `shown` are low on space, and shows the fullest.
    fn monitor_other_low_disks(
        &self,
        data: &ResourceData<'_>,
        ranked: &[&DiskMountUsage],
        shown: &str,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (metrics, ux, session_id) = (data.metrics, data.ux, data.session_id);
        let low = |disk: &DiskMountUsage| disk.usage_percent >= MONITOR_LOW_DISK_PERCENT;
        let others: Vec<_> = ranked
            .iter()
            .filter(|disk| disk.mount_point != shown && low(disk))
            .collect();
        let fullest = others
            .iter()
            .max_by(|a, b| a.usage_percent.total_cmp(&b.usage_percent))?;
        // Beside the warning about the mount that is shown, "one more" says enough.
        let words = if data.two_columns && ranked.iter().any(|d| d.mount_point == shown && low(d)) {
            ux.disk_other_short
        } else {
            ux.disk_other_high
        };
        let mount = fullest.mount_point.clone();
        let usage = format_percent(Some(fullest.usage_percent), ux.metric_unavailable);
        let hint = copy::fill(ux.disk_jump, &[("mount", &mount), ("usage", &usage)]);
        Some(
            self.monitor_stop(div().id("monitor.disk.other_high"))
                .flex()
                .flex_none()
                .items_center()
                .h(px(theme::HIT_TARGET))
                .px(metrics.space(spacing::NARROW))
                .gap(metrics.space(spacing::HAIRLINE))
                .rounded(metrics.radius_small())
                .whitespace_nowrap()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::WARNING))
                .bg(theme::swatch(palette::WARNING_TINT))
                .debug_selector(|| "monitor.disk.other_high".to_owned())
                .cursor_pointer()
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(move |view, _, _, cx| {
                    // It stands on the card's own button.
                    cx.stop_propagation();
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
                .child(copy::fill(words, &[("count", &others.len().to_string())]))
                .child(icons::icon(
                    Icon::ArrowRight,
                    metrics.small_icon_size(),
                    theme::swatch(palette::WARNING),
                )),
        )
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
                                theme::swatch(palette::CHART_DOWN),
                                metrics,
                            ))
                            .child(monitor_legend_kv_row(
                                wb.monitor_disk_io_write,
                                rate_text(rate.write_bytes_per_sec, ux.metric_unavailable),
                                theme::swatch(palette::CHART_UP),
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
                                theme::swatch(palette::CHART_DOWN),
                            ),
                            (
                                wb.monitor_disk_io_write,
                                write_series,
                                theme::swatch(palette::CHART_UP),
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
            theme::swatch(palette::CHART_DOWN),
            theme::swatch(palette::CHART_UP),
        );
        let Some(net) = state.active_interface(&snapshot.net) else {
            let summary = Summary {
                title: ux.network_label,
                subject: None,
                usage: None,
                value: usage_value(None, ux.metric_unavailable, metrics),
                brief: Some(ux.no_interfaces.to_owned()),
                hint: None,
                trend: data.no_trend(None),
                line: String::new(),
                alerts: Vec::new(),
            };
            return self.monitor_section(data, section, summary, None, Vec::new(), Vec::new(), cx);
        };
        let series = data.trends.then(|| state.selected_net_series());
        let rate = |arrow: &'static str, rate: Option<f64>, color: gpui::Rgba| {
            let figure = match rate.filter(|rate| rate.is_finite() && *rate >= 0.0) {
                Some(rate) => {
                    let text = format_rate(Some(rate));
                    let (value, unit) = text.split_once(' ').unwrap_or((&text, ""));
                    components::big_number(
                        value.to_owned(),
                        Some(unit.to_owned().into()),
                        palette::TEXT_PRIMARY,
                        metrics,
                    )
                }
                None => missing_value(ux.metric_unavailable, metrics),
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .text_size(metrics.title_size())
                        .font_weight(metrics.title_weight())
                        .text_color(color)
                        .child(arrow),
                )
                .child(figure)
        };
        let summary = Summary {
            title: ux.network_label,
            subject: Some(net.name.clone()),
            usage: None,
            value: div()
                .flex()
                .flex_1()
                .min_w_0()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .child(rate("↓", net.rx_bytes_per_sec, colors.0))
                .child(rate("↑", net.tx_bytes_per_sec, colors.1)),
            brief: None,
            hint: None,
            trend: series
                .as_ref()
                .and_then(|series| charts::rate_sparkline(series, colors))
                .unwrap_or_else(|| data.no_trend(None)),
            alerts: Vec::new(),
            line: format!(
                "{} {} {} · {} {}",
                ux.net_total,
                ux.net_rx,
                format_bytes(net.rx_bytes_total),
                ux.net_tx,
                format_bytes(net.tx_bytes_total)
            ),
        };

        let mut details = Vec::new();
        let mut chart = None;
        if data.open(section) {
            chart = series.and_then(|(rx, tx)| {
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
            });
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
        self.monitor_section(data, section, summary, chart, Vec::new(), details, cx)
    }
}

/// One card of the page, or a closer one in the panel.
fn resource_card(fullscreen: bool, metrics: Metrics) -> Div {
    components::card(metrics)
        .gap(card_gap(metrics))
        .p(card_padding(fullscreen, metrics))
}

fn card_padding(fullscreen: bool, metrics: Metrics) -> Pixels {
    metrics.space(if fullscreen {
        spacing::BASE
    } else {
        spacing::SNUG
    })
}

/// Between the lines of a card.
fn card_gap(metrics: Metrics) -> Pixels {
    metrics.space(spacing::HAIRLINE)
}

/// The least and the most height of a trend.
const fn trend_heights(fullscreen: bool) -> (f32, f32) {
    if fullscreen {
        PAGE_TREND_HEIGHTS
    } else {
        PANEL_TREND_HEIGHTS
    }
}

/// The first line of a card that opens: its title, what the value is of, and `end`. Where a
/// path has no room, its last part stays and what leads to it is cut.
fn section_heading(
    id: &'static str,
    title: &'static str,
    subject: Option<String>,
    end: AnyElement,
    metrics: Metrics,
) -> Div {
    let subject = subject.map(|subject| {
        // A drive such as `C:\` ends in its separator and is one part.
        let split = subject
            .rfind(['/', '\\'])
            .filter(|&at| at + 1 < subject.len())
            .unwrap_or(0);
        let (lead, last) = subject.split_at(split);
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(move || format!("monitor.section.{id}.subject"))
            .when(!lead.is_empty(), |line| {
                line.child(
                    div()
                        .flex_initial()
                        .min_w_0()
                        .truncate()
                        .child(lead.to_owned()),
                )
            })
            .child(
                div()
                    .flex_none()
                    .max_w_full()
                    .truncate()
                    .debug_selector(move || format!("monitor.section.{id}.subject.last"))
                    .child(last.to_owned()),
            )
    });
    let title = components::card_heading(title, None, None, metrics);
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_w_0()
        .child(match subject {
            Some(_) => title.w_auto(),
            None => title.w_auto().flex_1(),
        })
        .children(subject)
        .child(
            div()
                .flex()
                .flex_none()
                .pl(metrics.space(spacing::TIGHT))
                .child(end),
        )
}

/// How tall a folded card is at least and at most: its name, its value and the trend.
#[derive(Clone, Copy)]
struct CardLimits {
    least: Pixels,
    most: Pixels,
}

impl CardLimits {
    fn new(fullscreen: bool, metrics: Metrics) -> Self {
        let (least, most) = trend_heights(fullscreen);
        let height = |trend: f32| {
            card_padding(fullscreen, metrics) * 2.0
                + px(components::HAIRLINE_WIDTH) * 2.0
                + metrics.scale(theme::HIT_TARGET + READING_HEIGHT + trend)
                + card_gap(metrics) * 2.0
        };
        Self {
            least: height(least),
            most: height(most),
        }
    }

    fn clamp(self, height: Pixels) -> Pixels {
        height.max(self.least).min(self.most)
    }
}

/// The place of a card among the stops of Tab. It goes by the order of the cards, CPU, memory,
/// disk, network, whichever way they are laid out, so that opening one does not change it.
fn card_place(index: usize) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .tab_index(index as isize)
        .tab_group()
}

/// `cards`, each with whether it is open, one under another, or two to a row when there is
/// room (R1). The rows share the height that is left, and one without an open card stops at
/// `most`.
fn card_grid(cards: Vec<(Div, bool)>, two_columns: bool, gap: Pixels, most: Option<Pixels>) -> Div {
    let columns = if two_columns { 2 } else { 1 };
    let rows = cards.len().div_ceil(columns);
    let all_folded = cards.iter().all(|(_, open)| !open);
    let mut area = card_column(gap)
        .flex_grow()
        .flex_shrink_0()
        .when_some(most.filter(|_| all_folded), |area, most| {
            area.max_h(most * rows as f32 + gap * (rows - 1) as f32)
        });
    let mut cards = cards.into_iter().enumerate().peekable();
    while cards.peek().is_some() {
        let row: Vec<_> = cards.by_ref().take(columns).collect();
        let folded = row.iter().all(|(_, (_, open))| !open);
        area = area.child(
            div()
                .flex()
                .flex_grow()
                .flex_shrink_0()
                .w_full()
                .min_w_0()
                .gap(gap)
                .when_some(most.filter(|_| folded), |row, most| row.max_h(most))
                .children(row.into_iter().map(|(index, (card, _))| {
                    card_place(index)
                        .flex_1()
                        .child(card.flex_grow().flex_shrink_0())
                })),
        );
    }
    area
}

/// The same places once a card is open: each column stacks its own cards, so that nothing is
/// left empty beside the details of another. A folded card keeps the `folded` height it has in
/// the grid.
fn card_stacks(cards: Vec<(Div, bool)>, gap: Pixels, folded: Pixels) -> Div {
    let mut columns = [card_column(gap).flex_1(), card_column(gap).flex_1()];
    for (index, (card, _)) in cards.into_iter().enumerate() {
        let column = &mut columns[index % 2];
        column.extend([card_place(index)
            .flex_none()
            .child(card.flex_none().min_h(folded))
            .into_any_element()]);
    }
    div()
        .flex()
        .flex_none()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(gap)
        .children(columns)
}

fn card_column(gap: Pixels) -> Div {
    div().flex().flex_col().min_w_0().gap(gap)
}

fn used_of_total(used: u64, total: u64) -> String {
    format!("{} / {}", format_bytes(used), format_bytes(total))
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
fn usage_value(percent: Option<f32>, missing: &'static str, metrics: Metrics) -> Div {
    match percent.filter(|p| p.is_finite()) {
        Some(percent) => {
            let ink = match usage_tone(percent) {
                Tone::Danger => palette::DANGER,
                Tone::Warning => palette::WARNING,
                _ => palette::TEXT_PRIMARY,
            };
            components::big_number(format!("{percent:.1}"), Some("%".into()), ink, metrics)
        }
        None => missing_value(missing, metrics),
    }
}

/// The word in the place of a value that was not reported.
fn missing_value(word: &'static str, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .text_size(metrics.label_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(word)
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
    let fill = trend_color(Some(memory.usage_percent), palette::CHART_MEMORY);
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

/// The host's facts: side by side on a page, one under another in a panel (R2). The load
/// average is labelled 1/5/15 and, where the platform has none (Windows), says "Not
/// applicable" instead of 0.
fn monitor_host_card(
    host: &HostSystemInfo,
    load_not_applicable: bool,
    fullscreen: bool,
    side_by_side: bool,
    locale: copy::Locale,
    metrics: Metrics,
) -> Div {
    let ux = monitor_ux_for(locale);
    let kernel = match (host.kernel.as_ref(), host.arch.as_ref()) {
        (Some(kernel), Some(arch)) => Some(format!("{kernel} ({arch})")),
        (kernel, arch) => kernel.or(arch).cloned(),
    };
    let load = if load_not_applicable {
        Some(ux.load_not_applicable.to_owned())
    } else {
        host.load_avg.map(|load| {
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
    let facts = [
        (ux.hostname_label, host.hostname.clone()),
        (ux.os_label, host.os_name.clone()),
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
            host.uptime_secs.map(|secs| format_uptime(secs, locale)),
        ),
        (ux.load_label, load),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (name, value))| {
        let missing = value.is_none();
        let value = value.unwrap_or_else(|| ux.metric_unavailable.to_owned());
        let name = div()
            .flex_none()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(name);
        let value = div()
            .id(("monitor.host.fact", index))
            .min_w_0()
            .truncate()
            .text_color(theme::swatch(if missing {
                palette::TEXT_MUTED
            } else {
                palette::TEXT_PRIMARY
            }))
            .tooltip(components::tooltip(value.clone()))
            .child(value);
        let fact = div()
            .flex()
            .min_w_0()
            .debug_selector(move || format!("monitor.host.fact.{index}"));
        if side_by_side {
            // As wide as its words, with an equal share of what is left.
            fact.flex_col()
                .flex_grow()
                .flex_shrink()
                .gap(metrics.space(spacing::HALF))
                .child(name)
                .child(value.text_size(metrics.label_size()))
        } else {
            fact.items_center()
                .gap(metrics.space(spacing::TIGHT))
                .child(name.w(metrics.scale(FACT_NAME_WIDTH)))
                .child(value.flex_1().text_size(metrics.caption_size()))
        }
    });
    resource_card(fullscreen, metrics)
        .flex_none()
        .gap(metrics.space(spacing::TIGHT))
        .debug_selector(|| "monitor.host".to_owned())
        .child(components::card_heading(ux.host_info, None, None, metrics))
        .child(
            div()
                .flex()
                .min_w_0()
                .debug_selector(|| "monitor.host.details".to_owned())
                .map(|list| {
                    if side_by_side {
                        list.gap(metrics.space(spacing::LOOSE))
                    } else {
                        list.flex_col().gap(metrics.space(spacing::HAIRLINE))
                    }
                })
                .children(facts),
        )
}
