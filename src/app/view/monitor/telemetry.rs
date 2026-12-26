//! A session summary is only live while that session is connected and the
//! monitor is sampling it. The monitor button remains available without data.

use super::*;

impl ShelluneView {
    pub(in crate::app::view) fn monitor_telemetry_pill(
        &self,
        session_id: SessionId,
        logical_w: f32,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.monitor_telemetry_pill_active() || self.bar_session() != Some(session_id) {
            return None;
        }
        let state = self.monitor.get(session_id)?;
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let ux = monitor_ux_for(locale);
        let tab = MonitorTab::Resources;
        let now = now_unix_ms();
        let status = if state.paused {
            Some((ux.status_paused, "terminal.bar.paused"))
        } else if state.polling_stopped {
            Some((ux.refresh_failed, "terminal.bar.stopped"))
        } else if state.last_error.is_some() {
            Some((ux.status_retrying, "terminal.bar.retrying"))
        } else if state.sample_predates_connection(tab) {
            return None;
        } else if state.latest_resource.is_some()
            && !state.has_recent_sample(tab, now, &self.monitor_prefs)
        {
            Some((ux.stale_badge, "terminal.bar.stale"))
        } else {
            None
        };
        let mut pill = div()
            .id("terminal.bar.telemetry_pill")
            .debug_selector(|| "terminal.bar.telemetry_pill".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .h(metrics.hit_target())
            .px(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::SNUG))
            .rounded(metrics.radius_medium())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .cursor_pointer()
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.bar_session() == Some(session_id) {
                    view.open_monitor_panel(cx);
                }
            }));
        let mut tip = wb.monitor_pill_tooltip.to_owned();
        if let Some((label, selector)) = status {
            tip.push_str(&format!("\n{label}"));
            if let Some(at) = state.sampled_at_ms(tab)
                && !state.sample_predates_connection(tab)
            {
                let age = format_age(now, at, locale);
                tip.push_str(" · ");
                tip.push_str(&copy::fill(ux.updated_ago, &[("age", &age)]));
            }
            return Some(
                pill.tooltip(components::tooltip(tip)).child(
                    div()
                        .debug_selector(move || selector.to_owned())
                        .text_color(theme::swatch(if state.paused {
                            palette::TEXT_MUTED
                        } else {
                            palette::WARNING
                        }))
                        .child(label),
                ),
            );
        }
        let snapshot = state.latest_resource.as_ref()?;
        let cpu = snapshot.cpu_percent.filter(|v| v.is_finite());
        let mem = snapshot
            .memory
            .map(|m| m.usage_percent)
            .filter(|v| v.is_finite());
        let net = state.active_interface(&snapshot.net);
        let rate = |v: Option<f64>| v.filter(|v| v.is_finite() && *v >= 0.);
        let rx = rate(net.and_then(|n| n.rx_bytes_per_sec));
        let tx = rate(net.and_then(|n| n.tx_bytes_per_sec));
        let show_net = logical_w >= TELEMETRY_PILL_WIDE_MIN_WIDTH && (rx.is_some() || tx.is_some());
        if cpu.is_none() && mem.is_none() && !show_net {
            return None;
        }
        for (label, description, value, selector) in [
            ("CPU", wb.monitor_pill_cpu, cpu, "terminal.bar.cpu"),
            (
                wb.monitor_pill_mem,
                wb.monitor_pill_mem,
                mem,
                "terminal.bar.memory",
            ),
        ] {
            let Some(value) = value else { continue };
            let text = format_percent(Some(value), "");
            tip.push_str(&format!("\n{description}  {text}"));
            let color = match usage_tone(value) {
                Tone::Danger => palette::DANGER,
                Tone::Warning => palette::WARNING,
                _ => palette::TEXT_SECONDARY,
            };
            pill = pill.child(
                div()
                    .debug_selector(move || selector.to_owned())
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(label),
                    )
                    .child(
                        div()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_color(theme::swatch(color))
                            .child(text),
                    ),
            );
        }
        if let Some(iface) = net
            && (rx.is_some() || tx.is_some())
        {
            let values = [("↓", rx), ("↑", tx)]
                .into_iter()
                .filter_map(|(arrow, rate)| {
                    rate.map(|v| format!("{arrow}{}", format_rate(Some(v))))
                })
                .collect::<Vec<_>>()
                .join("  ");
            tip.push_str(&format!(
                "\n{} · {}  {values}",
                wb.monitor_pill_net, iface.name
            ));
            if show_net {
                pill = pill.child(
                    div()
                        .debug_selector(|| "terminal.bar.telemetry_pill.net".to_owned())
                        .font_family(crate::app::terminal::monospace_family())
                        .child(values),
                );
            }
        }
        Some(pill.tooltip(components::tooltip(tip)))
    }
}
