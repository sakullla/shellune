//! Interactive resource plots and timestamped hover readouts.

use super::*;

/// Inner padding of interactive trend chart canvases (R8).
const CHART_PAD: f32 = 4.0;

/// Stroke width for interactive chart hover crosshair (R8).
const CHART_CROSSHAIR_STROKE: f32 = 1.0;

/// Stroke width for hovered sample dot highlight (R8).
const CHART_HOVER_DOT_STROKE: f32 = 4.5;

/// Half-width for hovered sample dot stroke (R8).
const CHART_HOVER_DOT_HALF: f32 = 1.5;

const MONITOR_SPARKLINE_GRID_STROKE: f32 = 1.0;
const MONITOR_SPARKLINE_LINE_STROKE: f32 = 1.75;
const MONITOR_SPARKLINE_DOT_STROKE: f32 = 2.5;
const MONITOR_SPARKLINE_DOT_HALF: f32 = 1.0;

/// Normalize elapsed time across the samples actually available in the chosen window.
/// Clock corrections and duplicate-only samples fall back to acquisition order.
fn sample_positions<T>(series: &[(u64, T)]) -> Vec<f32> {
    let Some((start, _)) = series.first() else {
        return Vec::new();
    };
    if series.len() == 1 {
        return vec![1.0];
    }
    let span = series[series.len() - 1].0.saturating_sub(*start);
    if span == 0 || !series.is_sorted_by_key(|(time, _)| *time) {
        return (0..series.len())
            .map(|idx| idx as f32 / (series.len() - 1) as f32)
            .collect();
    }
    series
        .iter()
        .map(|(time, _)| (time - start) as f32 / span as f32)
        .collect()
}

/// Use the very same coordinates for picking, crosshairs, and drawing each line.
fn nearest_sample(positions: &[f32], x: f32) -> Option<usize> {
    let last = positions.len().checked_sub(1)?;
    let index = positions.partition_point(|v| *v <= x);
    Some(if index > last {
        last
    } else if index == 0 || positions[index] - x < x - positions[index - 1] {
        index
    } else {
        index - 1
    })
}

fn chart_stat(label: &str, value: String, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::HAIRLINE))
        .whitespace_nowrap()
        .child(
            div()
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .font_weight(FontWeight::MEDIUM)
                .child(value),
        )
}

fn chart_summary(metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .min_w_0()
        .min_h(metrics.scale(spacing::WIDE))
        .gap(metrics.space(spacing::HAIRLINE))
}

/// How strongly the area under a line is filled: at the top of the plot and at its floor.
const AREA_WASH: (f32, f32) = (0.26, 0.04);

/// The direction of the area's wash, in degrees: from the top down.
const AREA_WASH_ANGLE: f32 = 180.0;

/// The three faint lines of a plot: its top, its middle and its floor.
fn paint_grid(bounds: Bounds<Pixels>, inset: f32, window: &mut Window) {
    let color = theme::faded(theme::swatch(palette::BORDER), 0.7);
    let width = f32::from(bounds.size.width);
    let height = (f32::from(bounds.size.height) - CHART_PAD * 2.0).max(1.0);
    for frac in [0.0_f32, 0.5_f32, 1.0_f32] {
        let y = bounds.origin.y + px(CHART_PAD + height * frac);
        let mut grid = PathBuilder::stroke(px(MONITOR_SPARKLINE_GRID_STROKE));
        grid.move_to(point(bounds.origin.x + px(inset), y));
        grid.line_to(point(bounds.origin.x + px(width - inset), y));
        if let Ok(path) = grid.build() {
            window.paint_path(path, color);
        }
    }
}

/// Draws one normalized series and the light area under it, `inset` from either side. A
/// missing sample breaks the line instead of drawing a zero.
fn paint_series(
    bounds: Bounds<Pixels>,
    inset: f32,
    positions: &[f32],
    points: &[Option<f32>],
    color: gpui::Rgba,
    window: &mut Window,
) {
    let inner_w = (f32::from(bounds.size.width) - inset * 2.0).max(1.0);
    let inner_h = (f32::from(bounds.size.height) - CHART_PAD * 2.0).max(1.0);
    let baseline = bounds.origin.y + px(CHART_PAD + inner_h);
    let drawn: Vec<Option<gpui::Point<Pixels>>> = positions
        .iter()
        .zip(points)
        .map(|(x, value)| {
            value.map(|value| {
                point(
                    bounds.origin.x + px(inset + x * inner_w),
                    baseline - px(inner_h * value.clamp(0.0, 1.0)),
                )
            })
        })
        .collect();
    for segment in drawn.split(Option::is_none) {
        let segment: Vec<_> = segment.iter().flatten().copied().collect();
        let (Some(first), Some(last)) = (segment.first(), segment.last()) else {
            continue;
        };
        if segment.len() == 1 {
            let mut dot = PathBuilder::stroke(px(MONITOR_SPARKLINE_DOT_STROKE));
            dot.move_to(point(first.x - px(MONITOR_SPARKLINE_DOT_HALF), first.y));
            dot.line_to(point(first.x + px(MONITOR_SPARKLINE_DOT_HALF), first.y));
            if let Ok(path) = dot.build() {
                window.paint_path(path, color);
            }
            continue;
        }
        let mut area = PathBuilder::fill();
        area.move_to(point(first.x, baseline));
        let mut line = PathBuilder::stroke(px(MONITOR_SPARKLINE_LINE_STROKE));
        line.move_to(*first);
        for at in &segment {
            area.line_to(*at);
            line.line_to(*at);
        }
        area.line_to(point(last.x, baseline));
        area.close();
        if let Ok(path) = area.build() {
            window.paint_path(
                path,
                gpui::linear_gradient(
                    AREA_WASH_ANGLE,
                    gpui::linear_color_stop(theme::faded(color, AREA_WASH.0), 0.0),
                    gpui::linear_color_stop(theme::faded(color, AREA_WASH.1), 1.0),
                ),
            );
        }
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
    }
}

/// The trend of a folded card, from edge to edge of its content: the same lines as the full
/// chart, without its scale and its readout. Nothing until there are two samples.
fn sparkline(positions: Vec<f32>, series: Vec<(Vec<Option<f32>>, gpui::Rgba)>) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            paint_grid(bounds, 0.0, window);
            for (points, color) in &series {
                paint_series(bounds, 0.0, &positions, points, *color, window);
            }
        },
    )
    .size_full()
    .into_any_element()
}

pub(super) fn percent_sparkline(series: &TrendSeriesF32, color: gpui::Rgba) -> Option<AnyElement> {
    let points: Vec<_> = series
        .iter()
        .map(|(_, value)| value.filter(|v| v.is_finite()).map(|v| v / 100.0))
        .collect();
    (points.iter().flatten().count() > 1)
        .then(|| sparkline(sample_positions(series), vec![(points, color)]))
}

pub(super) fn rate_sparkline(
    (first, second): &(TrendSeriesF64, TrendSeriesF64),
    colors: (gpui::Rgba, gpui::Rgba),
) -> Option<AnyElement> {
    let valid = |value: &Option<f64>| value.filter(|v| v.is_finite() && *v >= 0.0);
    let top = first
        .iter()
        .chain(second)
        .filter_map(|(_, value)| valid(value))
        .fold(1024.0_f64, f64::max);
    let points = |series: &TrendSeriesF64| -> Vec<Option<f32>> {
        series
            .iter()
            .map(|(_, value)| valid(value).map(|v| (v / top) as f32))
            .collect()
    };
    let lines = vec![(points(first), colors.0), (points(second), colors.1)];
    lines
        .iter()
        .any(|(line, _)| line.iter().flatten().count() > 1)
        .then(|| sparkline(sample_positions(first), lines))
}

impl ShelluneView {
    /// Interactive `0..=100%` chart with Y-axis scale labels, `Avg / Peak` summary,
    /// `None` gap breaks, and mouse-hover crosshair + timestamp/value tooltip (R8).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn monitor_interactive_percent_chart(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        series: TrendSeriesF32,
        color: gpui::Rgba,
        chart_hover: Option<(MonitorChartKind, usize)>,
        height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !series.iter().any(|(_, v)| v.is_some_and(f32::is_finite)) {
            return None;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        let stats = compute_trend_stats_f32(&series);
        let hovered_idx = chart_hover
            .filter(|(k, _)| *k == kind)
            .map(|(_, idx)| idx.min(series.len().saturating_sub(1)));
        let tooltip_line = hovered_idx.and_then(|idx| {
            let (ts_ms, val) = series.get(idx)?;
            let clock = format_sample_clock(*ts_ms);
            let time_text = format!("{clock} UTC");
            let val_text = format_percent(*val, ux.metric_unavailable);
            Some(chart_summary(metrics).child(time_text).child(val_text))
        });
        let normalized: Vec<Option<f32>> = series
            .iter()
            .map(|(_, v)| {
                v.filter(|v| v.is_finite())
                    .map(|p| (p / 100.0).clamp(0.0, 1.0))
            })
            .collect();
        let stats_line = chart_summary(metrics)
            .child(chart_stat(
                wb.monitor_stat_avg,
                format_percent(stats.average, ux.metric_unavailable),
                metrics,
            ))
            .child(chart_stat(
                wb.monitor_stat_peak,
                format_percent(stats.peak, ux.metric_unavailable),
                metrics,
            ));
        Some(self.monitor_interactive_chart_frame(
            session_id,
            kind,
            sample_positions(&series),
            vec![(normalized, color)],
            ("100%".to_owned(), "50%".to_owned(), "0%".to_owned()),
            hovered_idx,
            tooltip_line,
            stats_line,
            height,
            metrics,
            cx,
        ))
    }

    /// Interactive dual-series byte-rate chart with Y-axis unit scale, `Avg / Peak`
    /// summary, `None` gap breaks, and mouse-hover crosshair + tooltip (R8).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn monitor_interactive_rate_chart(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        primary: (&str, TrendSeriesF64, gpui::Rgba),
        secondary: (&str, TrendSeriesF64, gpui::Rgba),
        chart_hover: Option<(MonitorChartKind, usize)>,
        height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (label_a, mut series_a, color_a) = primary;
        let (label_b, mut series_b, color_b) = secondary;
        for (_, rate) in series_a.iter_mut().chain(series_b.iter_mut()) {
            *rate = rate.filter(|v| v.is_finite() && *v >= 0.0);
        }
        let has_data = series_a
            .iter()
            .chain(series_b.iter())
            .any(|(_, v)| v.is_some());
        if !has_data {
            return None;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        let max_rate = series_a
            .iter()
            .chain(series_b.iter())
            .filter_map(|(_, v)| *v)
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(1024.0_f64, f64::max);
        let len = series_a.len().max(series_b.len());
        let hovered_idx = chart_hover
            .filter(|(k, _)| *k == kind)
            .map(|(_, idx)| idx.min(len.saturating_sub(1)));
        let tooltip_line = hovered_idx.and_then(|idx| {
            let ts_ms = series_a
                .get(idx)
                .or_else(|| series_b.get(idx))
                .map(|(ts, _)| *ts)?;
            let val_a = series_a.get(idx).and_then(|(_, v)| *v);
            let val_b = series_b.get(idx).and_then(|(_, v)| *v);
            let clock = format_sample_clock(ts_ms);
            let time_text = format!("{clock} UTC");
            Some(
                div()
                    .flex()
                    .flex_col()
                    .child(chart_summary(metrics).child(time_text).child(chart_stat(
                        label_a,
                        rate_text(val_a, ux.metric_unavailable),
                        metrics,
                    )))
                    .child(chart_summary(metrics).justify_end().child(chart_stat(
                        label_b,
                        rate_text(val_b, ux.metric_unavailable),
                        metrics,
                    ))),
            )
        });
        let stats_row = |label: &str, series: &TrendSeriesF64, color: gpui::Rgba| {
            let stats = compute_trend_stats_f64(series);
            chart_summary(metrics)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(
                            div()
                                .size(metrics.scale(STATUS_DOT_SIZE))
                                .rounded_full()
                                .bg(color),
                        )
                        .child(label.to_owned()),
                )
                .child(chart_stat(
                    wb.monitor_stat_avg,
                    rate_text(stats.average, ux.metric_unavailable),
                    metrics,
                ))
                .child(chart_stat(
                    wb.monitor_stat_peak,
                    rate_text(stats.peak, ux.metric_unavailable),
                    metrics,
                ))
        };
        let stats_line = div()
            .flex()
            .flex_col()
            .child(stats_row(label_a, &series_a, color_a))
            .child(stats_row(label_b, &series_b, color_b));
        let norm_a: Vec<Option<f32>> = series_a
            .iter()
            .map(|(_, v)| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
            .collect();
        let norm_b: Vec<Option<f32>> = series_b
            .iter()
            .map(|(_, v)| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
            .collect();
        let y_top = format_rate(Some(max_rate));
        let y_mid = format_rate(Some(max_rate * 0.5));
        let y_bot = format_rate(Some(0.0));
        Some(self.monitor_interactive_chart_frame(
            session_id,
            kind,
            sample_positions(if series_a.len() >= series_b.len() {
                &series_a
            } else {
                &series_b
            }),
            vec![(norm_a, color_a), (norm_b, color_b)],
            (y_top, y_mid, y_bot),
            hovered_idx,
            tooltip_line,
            stats_line,
            height,
            metrics,
            cx,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_interactive_chart_frame(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        positions: Vec<f32>,
        series: Vec<(Vec<Option<f32>>, gpui::Rgba)>,
        yaxis: (String, String, String),
        hovered_idx: Option<usize>,
        tooltip_line: Option<Div>,
        stats_line: Div,
        height: f32,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind_id = kind.id();
        let crosshair_color = theme::faded(theme::swatch(palette::TEXT_SECONDARY), 0.75);
        let point_count = positions.len();
        let view_weak = cx.entity().downgrade();

        let plot = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h(metrics.scale(height))
            .debug_selector(move || format!("monitor.chart.{kind_id}.canvas"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                        let clip = window.content_mask().bounds;
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if w <= 4.0 || h <= 4.0 {
                            return;
                        }
                        let pad = CHART_PAD;
                        let inner_w = (w - pad * 2.0).max(1.0);
                        let inner_h = (h - pad * 2.0).max(1.0);
                        let baseline_y = bounds.origin.y + px(pad + inner_h);

                        paint_grid(bounds, pad, window);
                        for (points, color) in &series {
                            paint_series(bounds, pad, &positions, points, *color, window);
                        }

                        // Hover vertical crosshair + active point markers.
                        if let Some(idx) = hovered_idx
                            && point_count > 0
                        {
                            let cx_pos = bounds.origin.x
                                + px(pad + positions[idx.min(point_count - 1)] * inner_w);
                            let mut rule = PathBuilder::stroke(px(CHART_CROSSHAIR_STROKE));
                            rule.move_to(point(cx_pos, bounds.origin.y + px(pad)));
                            rule.line_to(point(cx_pos, baseline_y));
                            if let Ok(path) = rule.build() {
                                window.paint_path(path, crosshair_color);
                            }
                            for (points, color) in &series {
                                if let Some(Some(norm)) = points.get(idx) {
                                    let py = bounds.origin.y
                                        + px(pad + inner_h * (1.0 - norm.clamp(0.0, 1.0)));
                                    let mut dot = PathBuilder::stroke(px(CHART_HOVER_DOT_STROKE));
                                    dot.move_to(point(cx_pos - px(CHART_HOVER_DOT_HALF), py));
                                    dot.line_to(point(cx_pos + px(CHART_HOVER_DOT_HALF), py));
                                    if let Ok(path) = dot.build() {
                                        window.paint_path(path, *color);
                                    }
                                }
                            }
                        }

                        // Interactive mouse hover tracker (notifies only on sample index change).
                        let view_move = view_weak.clone();
                        window.on_mouse_event(
                            move |event: &MouseMoveEvent, phase, _window, app| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let inside = bounds.contains(&event.position)
                                    && clip.contains(&event.position);
                                let next_idx = if inside && point_count > 0 {
                                    let rel_x = ((f32::from(event.position.x)
                                        - f32::from(bounds.origin.x)
                                        - pad)
                                        / inner_w)
                                        .clamp(0.0, 1.0);
                                    nearest_sample(&positions, rel_x)
                                } else {
                                    None
                                };
                                let _ = view_move.update(app, |view, cx| {
                                    let Some(st) = view.monitor.get_mut(session_id) else {
                                        return;
                                    };
                                    let desired = next_idx.map(|i| (kind, i));
                                    match (st.chart_hover, desired) {
                                        (cur, Some(next)) if cur != Some(next) => {
                                            st.chart_hover = Some(next);
                                            cx.notify();
                                        }
                                        (Some((k, _)), None) if k == kind => {
                                            st.chart_hover = None;
                                            cx.notify();
                                        }
                                        _ => {}
                                    }
                                });
                            },
                        );
                    },
                )
                .absolute()
                .size_full(),
            );

        let show_mid_tick = height >= MONITOR_SPARKLINE_HEIGHT;
        let mut yaxis_col = div()
            .flex()
            .flex_col()
            .flex_none()
            .justify_between()
            .pl(metrics.scale(spacing::HAIRLINE))
            .text_right()
            .whitespace_nowrap()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis"))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.top"))
                    .child(yaxis.0),
            );
        if show_mid_tick {
            yaxis_col = yaxis_col.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.mid"))
                    .child(yaxis.1),
            );
        }
        yaxis_col = yaxis_col.child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.bottom"))
                .child(yaxis.2),
        );

        // The normal statistics reserve exactly the same space throughout a hover.
        let footer = div()
            .relative()
            .flex_none()
            .w_full()
            .min_w_0()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(
                stats_line
                    .when(tooltip_line.is_some(), |row| row.opacity(0.0))
                    .debug_selector(move || format!("monitor.chart.{kind_id}.stats")),
            )
            .when_some(tooltip_line, |slot, tip| {
                slot.child(
                    tip.absolute()
                        .inset_0()
                        .px(metrics.space(spacing::NARROW))
                        .rounded(metrics.radius_small())
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                        .debug_selector(move || format!("monitor.chart.{kind_id}.tooltip")),
                )
            });

        // In a card with room left the plot grows into it.
        div()
            .flex()
            .flex_col()
            .flex_grow()
            .flex_shrink_0()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(move || format!("monitor.chart.{kind_id}"))
            .child(
                div()
                    .flex()
                    .flex_grow()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(plot)
                    .child(yaxis_col),
            )
            .child(footer)
    }
}
