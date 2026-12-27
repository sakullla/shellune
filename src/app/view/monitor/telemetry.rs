//! The bar under a terminal says nothing about usage until the processor or the memory
//! is high, and then names only what is high (R2). Whether the session is sampled is
//! decided elsewhere and does not depend on what is drawn here.

use super::*;

/// A usage worth a word on the bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app::view) enum HighReading {
    Cpu(f32),
    Memory(f32),
}

impl ShelluneView {
    /// What is at the monitor's highest level in the current sample of `session_id`.
    ///
    /// Empty while the monitor itself is open, sampling is off, paused, failing or
    /// stale, or the sample has no such value: the bar never reports the monitor's own
    /// state, the panel does.
    pub(in crate::app::view) fn monitor_high_readings(
        &self,
        session_id: SessionId,
    ) -> Vec<HighReading> {
        if !self.monitor_telemetry_pill_active() || self.bar_session() != Some(session_id) {
            return Vec::new();
        }
        let tab = MonitorTab::Resources;
        let Some(state) = self.monitor.get(session_id).filter(|state| {
            !state.paused
                && !state.polling_stopped
                && state.last_error.is_none()
                && !state.sample_predates_connection(tab)
                && state.has_recent_sample(tab, now_unix_ms(), &self.monitor_prefs)
        }) else {
            return Vec::new();
        };
        let Some(snapshot) = state.latest_resource.as_ref() else {
            return Vec::new();
        };
        let high = |value: &f32| value.is_finite() && *value >= MONITOR_HIGH_USAGE_PERCENT;
        let cpu = snapshot.cpu_percent.filter(high).map(HighReading::Cpu);
        let memory = snapshot
            .memory
            .map(|memory| memory.usage_percent)
            .filter(high)
            .map(HighReading::Memory);
        cpu.into_iter().chain(memory).collect()
    }

    /// The high `readings` as one control that opens the monitor.
    pub(in crate::app::view) fn monitor_high_usage(
        &self,
        session_id: SessionId,
        readings: &[HighReading],
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if readings.is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let items = readings.iter().map(|reading| {
            let (label, value, selector) = match *reading {
                HighReading::Cpu(value) => ("CPU", value, "terminal.bar.cpu"),
                HighReading::Memory(value) => (wb.monitor_pill_mem, value, "terminal.bar.memory"),
            };
            div()
                .debug_selector(move || selector.to_owned())
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HALF))
                .child(label)
                .child(
                    div()
                        .font_family(crate::app::terminal::monospace_family())
                        .child(format_percent(Some(value), "")),
                )
        });
        Some(
            div()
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
                .text_color(theme::swatch(palette::DANGER))
                .cursor_pointer()
                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                .tooltip(components::tooltip(wb.monitor_pill_tooltip))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.bar_session() == Some(session_id) {
                        view.open_monitor_panel(cx);
                    }
                }))
                .children(items),
        )
    }
}
