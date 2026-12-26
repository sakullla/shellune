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

impl ShelluneView {
    /// Interactive `0..=100%` chart with Y-axis scale labels, `Now / Peak / Avg` summary,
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
                wb.monitor_stat_now,
                format_percent(series.last()?.1, ux.metric_unavailable),
                metrics,
            ))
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

    /// Interactive dual-series byte-rate chart with Y-axis unit scale, `Now / Peak / Avg`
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
        let grid_color = theme::faded(theme::swatch(palette::BORDER), 0.7);
        let crosshair_color = theme::faded(theme::swatch(palette::TEXT_SECONDARY), 0.75);
        let point_count = positions.len();
        let view_weak = cx.entity().downgrade();

        let plot = div()
            .flex_1()
            .min_w_0()
            .h(metrics.scale(height))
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

                        for frac in [0.0_f32, 0.5_f32, 1.0_f32] {
                            let y = bounds.origin.y + px(pad + inner_h * frac);
                            let mut grid = PathBuilder::stroke(px(MONITOR_SPARKLINE_GRID_STROKE));
                            grid.move_to(point(bounds.origin.x + px(pad), y));
                            grid.line_to(point(bounds.origin.x + px(w - pad), y));
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, grid_color);
                            }
                        }

                        for (points, color) in &series {
                            let area_color = theme::faded(*color, 0.10);
                            let mut segment: Vec<gpui::Point<Pixels>> = Vec::new();
                            let flush =
                                |segment: &mut Vec<gpui::Point<Pixels>>, window: &mut Window| {
                                    if segment.len() >= 2 {
                                        let mut area = PathBuilder::fill();
                                        area.move_to(point(segment[0].x, baseline_y));
                                        for pt in segment.iter() {
                                            area.line_to(*pt);
                                        }
                                        if let Some(last) = segment.last() {
                                            area.line_to(point(last.x, baseline_y));
                                        }
                                        area.close();
                                        if let Ok(path) = area.build() {
                                            window.paint_path(path, area_color);
                                        }

                                        let mut builder =
                                            PathBuilder::stroke(px(MONITOR_SPARKLINE_LINE_STROKE));
                                        builder.move_to(segment[0]);
                                        for pt in segment.iter().skip(1) {
                                            builder.line_to(*pt);
                                        }
                                        if let Ok(path) = builder.build() {
                                            window.paint_path(path, *color);
                                        }
                                    } else if segment.len() == 1 {
                                        let pt = segment[0];
                                        let mut builder =
                                            PathBuilder::stroke(px(MONITOR_SPARKLINE_DOT_STROKE));
                                        builder.move_to(point(
                                            pt.x - px(MONITOR_SPARKLINE_DOT_HALF),
                                            pt.y,
                                        ));
                                        builder.line_to(point(
                                            pt.x + px(MONITOR_SPARKLINE_DOT_HALF),
                                            pt.y,
                                        ));
                                        if let Ok(path) = builder.build() {
                                            window.paint_path(path, *color);
                                        }
                                    }
                                    segment.clear();
                                };

                            for (idx, value) in points.iter().enumerate() {
                                match value {
                                    Some(norm) => {
                                        let x =
                                            bounds.origin.x + px(pad + positions[idx] * inner_w);
                                        let y = bounds.origin.y
                                            + px(pad + inner_h * (1.0 - norm.clamp(0.0, 1.0)));
                                        segment.push(point(x, y));
                                    }
                                    None => {
                                        // Explicit gap: break polyline instead of drawing 0.
                                        flush(&mut segment, window);
                                    }
                                }
                            }
                            flush(&mut segment, window);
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
                .size_full(),
            );

        let show_mid_tick = height >= MONITOR_SPARKLINE_HEIGHT;
        let mut yaxis_col = div()
            .flex()
            .flex_col()
            .flex_none()
            .justify_between()
            .h(metrics.scale(height))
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

        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(move || format!("monitor.chart.{kind_id}"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(plot)
                    .child(yaxis_col),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_axis_and_hit_testing_agree_for_irregular_samples_and_gaps() {
        let samples = [(10, Some(2)), (15, None), (35, Some(3)), (110, Some(1))];
        let points = sample_positions(&samples);
        assert_eq!(points, [0., 0.05, 0.25, 1.]);
        assert_eq!(nearest_sample(&points, 0.06), Some(1));
        assert_eq!(nearest_sample(&points, 0.55), Some(2));
        assert_eq!(nearest_sample(&points, 0.7), Some(3));
    }

    #[test]
    fn time_axis_handles_single_points_and_backwards_clock_changes() {
        assert_eq!(nearest_sample(&[], 0.25), None);
        assert_eq!(sample_positions(&[(9, ())]), [1.0]);
        assert_eq!(sample_positions(&[(9, ()), (9, ())]), [0., 1.]);
        assert_eq!(
            sample_positions(&[(9, ()), (5, ()), (12, ())]),
            [0., 0.5, 1.]
        );
    }
}
