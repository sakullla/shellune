//! Target, live sampling state, section tabs, and polling controls.

use super::*;
use crate::app::workbench::RightDockLayout;

const INLINE_STATUS_MIN_WIDTH: f32 = 600.0;
const TARGET_AND_STATUS_MIN_WIDTH: f32 = 152.0;
const ENGLISH_TABS_MIN_WIDTH: f32 = 390.0;

impl ShelluneView {
    /// In a narrow dock the sampling status sits next to the refresh controls.
    /// Larger surfaces can show it in the title bar, leaving a single row for tabs.
    pub(super) fn monitor_panel_header(
        &self,
        target: Option<(SessionId, MonitorSourceKind)>,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let shared = copy::shared_for(locale);
        // In a shared column the dock switcher takes the leading title slot.
        // Keep the host visible beside the sampling status in that layout.
        let integrated = !fullscreen
            && matches!(
                self.right_dock_layout(),
                RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull
            )
            && self.effective_right_dock_tools().len() > 1;
        let inline = self.monitor_surface_width(metrics) >= metrics.scale(INLINE_STATUS_MIN_WIDTH)
            && !integrated
            && connected
            && target.is_some_and(|(id, _)| {
                self.monitor
                    .get(id)
                    .is_some_and(|state| !state.polling_stopped)
            });
        let mut status = target.and_then(|(id, _)| {
            self.monitor
                .get(id)
                .map(|state| status_line(state, connected, inline, locale, metrics))
        });

        // The full screen is a page, and its title is the page's.
        let mut title_row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .when(!fullscreen, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "monitor.header.title".to_owned())
                        .child(ux.panel_title),
                )
            });
        if let Some((session_id, kind)) = target {
            let label = self.monitor_target_label(session_id, kind);
            let target_label = div()
                .id("monitor.header.target")
                .debug_selector(|| "monitor.header.target".to_owned())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(if inline {
                    metrics.label_size()
                } else {
                    metrics.caption_size()
                })
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(format!("{}: {label}", ux.target_label)))
                .child(label);
            if integrated {
                status = Some(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(metrics.scale(TARGET_AND_STATUS_MIN_WIDTH))
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(target_label)
                        .children(status.take()),
                );
            } else {
                title_row = title_row.child(target_label);
            }
        }

        if inline {
            title_row = title_row.children(status.take());
        }

        let head = if fullscreen {
            let dock = self
                .monitor_stop(
                    components::icon_only_button(Icon::SplitRight, metrics)
                        .flex_none()
                        .mr(-components::icon_button_inset(metrics))
                        .id("monitor.fullscreen.dock"),
                )
                .debug_selector(|| "monitor.fullscreen.dock".to_owned())
                .tooltip(components::tooltip(shared.dock_side_panel))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.dock_fullscreen_to_side_panel(SessionSidePanel::Monitor, window, cx);
                }));
            components::page_header(
                ux.panel_title,
                Some(title_row.into_any_element()),
                Some(dock.into_any_element()),
                metrics,
            )
        } else {
            self.side_panel_header_row(
                SessionSidePanel::Monitor,
                title_row.into_any_element(),
                None,
                cx,
            )
        };

        let mut header = div()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(|| "monitor.header".to_owned())
            .child(head);

        if let Some((session_id, kind)) = target
            && let Some(state) = self.monitor.get(session_id)
        {
            let tabs = self.monitor_sub_tab_bar(state, status.is_some(), metrics, cx);
            let controls =
                self.monitor_controls(session_id, kind, state, connected, inline, metrics, cx);
            // The tabs keep their whole names; where all does not fit in one row, what
            // is left goes to a second one (R7).
            header = header.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .px(if fullscreen {
                        metrics.space(components::PAGE_MARGIN)
                    } else {
                        metrics.scale(spacing::SNUG)
                    })
                    .when(status.is_some(), |row| {
                        row.pb(metrics.space(spacing::HAIRLINE))
                            .gap_y(metrics.space(spacing::HAIRLINE))
                    })
                    .when(!fullscreen, |row| {
                        row.border_b_1()
                            .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    })
                    .debug_selector(|| "monitor.tab_row".to_owned())
                    .child(tabs)
                    .children(status)
                    .child(controls),
            );
        }
        header
    }

    fn monitor_sub_tab_bar(
        &self,
        state: &SessionMonitorState,
        stacked: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let active_tab = state.active_tab;
        let compact = stacked
            && locale == copy::Locale::English
            && self.monitor_surface_width(metrics) < metrics.scale(ENGLISH_TABS_MIN_WIDTH);
        let mut tabs = div()
            .flex()
            .items_center()
            .when(!compact, |tabs| tabs.gap(metrics.space(spacing::HAIRLINE)))
            // A row of its own wraps where the panel is too narrow for the names. Beside the
            // controls the tabs are as wide as their names, where rounding would wrap the
            // last one, so they stay on one line and the controls move down instead.
            .map(|bar| {
                if stacked {
                    bar.flex_wrap().min_w_0().w_full()
                } else {
                    bar.flex_none()
                }
            })
            .debug_selector(|| "monitor.tabs".to_owned());

        for tab in self.monitor_prefs.enabled_tabs() {
            let active = tab == active_tab;
            let label = match tab {
                MonitorTab::Resources => ux.tab_resources,
                MonitorTab::Processes => ux.tab_processes,
                MonitorTab::Ports => wb.monitor_tab_ports,
                MonitorTab::Containers => ux.tab_containers,
                MonitorTab::Services => wb.monitor_tab_services,
            };
            let sel = format!("monitor.tab.{}", tab.id());
            let mut btn = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .flex_none()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .justify_center()
                .px(metrics.scale(
                    if compact && matches!(tab, MonitorTab::Services | MonitorTab::Ports) {
                        spacing::HALF
                    } else if stacked {
                        spacing::TIGHT
                    } else {
                        spacing::SNUG
                    },
                ))
                .h(metrics.control_height())
                .border_b_2()
                .border_color(gpui::transparent_black())
                .text_size(if stacked {
                    metrics.caption_size()
                } else {
                    metrics.label_size()
                })
                .cursor_pointer()
                .child(label);
            if active {
                btn = btn
                    .border_color(theme::swatch(palette::ACCENT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                btn = btn
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_select_tab(tab, cx);
                    }));
            }
            tabs = tabs.child(btn);
        }

        tabs
    }

    /// The one group that says how the monitor samples: the time range and interval in
    /// one menu, pause, a single refresh, and the assistant (R7, ADR-8).
    #[allow(clippy::too_many_arguments)]
    fn monitor_controls(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        state: &SessionMonitorState,
        connected: bool,
        inline: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let paused = state.paused;
        let in_flight = state.in_flight;
        let resources = state.active_tab == MonitorTab::Resources;
        let every = copy::fill(
            ux.settings_interval_unit,
            &[("secs", &self.monitor_prefs.interval_secs().to_string())],
        );
        let (label, hint) = if resources {
            (
                format!("{} · {every}", self.monitor_window_label(state.time_window)),
                format!("{} · {}", ux.time_range, ux.settings_interval_label),
            )
        } else {
            (every, ux.settings_interval_label.to_owned())
        };
        let timing = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.interval",
                label,
                state.open_dropdown == Some(MonitorDropdown::Interval),
                metrics,
            ))
            .tooltip(components::tooltip(hint))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::Interval, cx);
            }));

        let pause_btn =
            components::icon_only_button(if paused { Icon::Play } else { Icon::Pause }, metrics)
                .id("monitor.pause")
                .debug_selector(|| "monitor.pause".to_owned())
                .tooltip(components::tooltip(if !connected {
                    ux.disconnected_title
                } else if paused {
                    ux.resume
                } else {
                    ux.pause
                }))
                .when(!connected, |b| b.opacity(0.45).cursor_default())
                .when(connected, |b| {
                    self.monitor_stop(b)
                        .on_click(cx.listener(|view, _, _, cx| view.monitor_toggle_pause(cx)))
                });

        let refresh_btn = components::icon_only_button(Icon::Refresh, metrics)
            .id("monitor.refresh")
            .debug_selector(|| "monitor.refresh".to_owned())
            .tooltip(components::tooltip(if !connected {
                ux.disconnected_title
            } else if in_flight {
                ux.loading
            } else if paused {
                ux.refresh_once
            } else {
                ux.refresh_now
            }))
            .when(!connected || in_flight, |b| {
                b.opacity(0.45).cursor_default()
            })
            .when(connected && !in_flight, |b| {
                self.monitor_stop(b)
                    .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx)))
            });

        let offered = self.ai_enabled
            && self.monitor_prefs.resources_enabled()
            && state.latest_resource.is_some();
        let diagnose = offered.then(|| {
            let hint = if !self.monitor_prefs.processes_enabled() {
                ux.diagnose_metrics_only_hint
            } else if state.can_rank_processes(now_unix_ms(), &self.monitor_prefs) {
                ux.diagnose_with_ai_hint
            } else {
                ux.diagnose_metrics_hint
            };
            let action = if inline {
                components::icon_label_button_sized(
                    Icon::Sparkle,
                    ux.diagnose_with_ai,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
            } else {
                components::icon_only_button(Icon::Sparkle, metrics)
            };
            self.monitor_stop(action.flex_none().id("monitor.diagnose_ai"))
                .debug_selector(|| "monitor.diagnose_ai".to_owned())
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.monitor_diagnose_host_with_ai(session_id, kind, cx);
                }))
        });

        div()
            .debug_selector(|| "monitor.tab_controls".to_owned())
            .flex()
            .flex_none()
            .ml_auto()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(timing)
            .child(pause_btn)
            .child(refresh_btn)
            .children(diagnose)
            .when(inline, |row| {
                row.mr(-components::button_inset(
                    components::ButtonSize::Compact,
                    metrics,
                ))
            })
    }

    fn monitor_window_label(&self, window: MonitorTimeWindow) -> &'static str {
        let wb = workbench_ux_for(self.workspace.locale());
        match window {
            MonitorTimeWindow::OneMinute => wb.monitor_window_1m,
            MonitorTimeWindow::FiveMinutes => wb.monitor_window_5m,
            MonitorTimeWindow::FifteenMinutes => wb.monitor_window_15m,
        }
    }

    /// What the timing control opens: how far back the trends go, how often a sample is
    /// taken, and whether the bar under the terminal goes on watching.
    pub(super) fn monitor_timing_menu(
        &self,
        session_id: SessionId,
        state: &SessionMonitorState,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        // In a panel narrower than a group of choices, the group takes the whole line and
        // wraps inside it, instead of running past the panel's edge.
        let room = self.monitor_surface_width(metrics) - metrics.space(spacing::SNUG) * 2.0;
        let group = |label: &'static str, names: Vec<String>, choices: Vec<Stateful<Div>>| {
            let gap = metrics.space(spacing::HALF);
            let reserved = names
                .iter()
                .map(|name| {
                    components::segment_reserved_width(name, metrics).max(metrics.hit_target())
                        + gap
                })
                .fold(gap * 2.0, |sum, width| sum + width);
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(label),
                )
                .child(
                    monitor_choices(metrics)
                        .when(reserved > room, |track| {
                            track.flex_shrink().w_full().min_w_0().flex_wrap()
                        })
                        .children(choices),
                )
        };
        let range = (state.active_tab == MonitorTab::Resources).then(|| {
            let choices = MonitorTimeWindow::ALL.into_iter().map(|window| {
                self.monitor_stop(monitor_choice(
                    format!("monitor.window.{}", window.label()),
                    self.monitor_window_label(window),
                    window == state.time_window,
                    metrics,
                ))
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.time_window = window;
                    st.chart_hover = None;
                    st.open_dropdown = None;
                    cx.notify();
                }))
            });
            let names = MonitorTimeWindow::ALL
                .map(|window| self.monitor_window_label(window).to_owned())
                .to_vec();
            group(ux.time_range, names, choices.collect())
        });
        let current = self.monitor_prefs.interval_secs();
        let intervals = MONITOR_INTERVAL_PRESETS.iter().map(|&secs| {
            self.monitor_stop(
                monitor_choice(
                    format!("monitor.interval.option.{secs}"),
                    secs.to_string(),
                    secs == current,
                    metrics,
                )
                .min_w(metrics.hit_target()),
            )
            .tooltip(components::tooltip(copy::fill(
                ux.settings_interval_unit,
                &[("secs", &secs.to_string())],
            )))
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(state) = view.monitor.get_mut(session_id) {
                    state.open_dropdown = None;
                }
                view.set_monitor_interval_secs(secs, cx);
            }))
        });
        let names = MONITOR_INTERVAL_PRESETS.iter().map(|secs| secs.to_string());
        let intervals = group(ux.interval_seconds, names.collect(), intervals.collect());
        let watching = self.monitor_prefs.status_pill_enabled();
        let watch = self
            .monitor_stop(
                components::icon_label_button_sized(
                    if watching { Icon::Check } else { Icon::EyeOff },
                    wb.monitor_pill_toggle_label,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("monitor.pill.toggle"),
            )
            .debug_selector(|| "monitor.pill.toggle".to_owned())
            .tooltip(components::tooltip(wb.monitor_pill_toggle_hint))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.set_monitor_status_pill_enabled(!watching, cx);
            }));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.space(spacing::NARROW))
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "monitor.interval.menu".to_owned())
            .children(range)
            .child(intervals)
            .child(div().flex().ml(-metrics.space(spacing::TIGHT)).child(watch))
    }
}

fn status_line(
    state: &SessionMonitorState,
    connected: bool,
    inline: bool,
    locale: copy::Locale,
    metrics: Metrics,
) -> Div {
    let ux = monitor_ux_for(locale);
    let (tone, status) = monitor_status(state, connected, ux);
    let sampled = state.sampled_at_ms(state.active_tab);
    let stale = ((!connected || state.polling_stopped) && sampled.is_some())
        || state.sample_predates_connection(state.active_tab);
    let dot = match tone {
        Tone::Positive => palette::POSITIVE,
        Tone::Warning => palette::WARNING,
        Tone::Danger => palette::DANGER,
        _ => palette::TEXT_MUTED,
    };
    let mut line = div()
        .flex()
        .flex_none()
        .items_center()
        .when(!inline, |line| {
            components::with_slack(line.flex_wrap().max_w_full())
        })
        .gap(metrics.space(spacing::NARROW))
        .mr(metrics.space(spacing::TIGHT))
        .text_size(metrics.caption_size())
        .debug_selector(|| "monitor.header.sampling".to_owned())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .child(
                    div()
                        .flex_none()
                        .size(metrics.scale(STATUS_DOT_SIZE))
                        .rounded_full()
                        .bg(theme::swatch(dot)),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "monitor.header.status".to_owned())
                        .child(status),
                ),
        );
    if let Some(at) = sampled {
        let age = format_age(now_unix_ms(), at, locale);
        let updated = if inline {
            copy::fill(ux.updated_ago, &[("age", &age)])
        } else {
            age
        };
        line = line.child(
            div()
                .id("monitor.header.updated")
                .flex_none()
                .whitespace_nowrap()
                .tooltip(components::tooltip(format!(
                    "{} UTC",
                    format_sample_clock(at)
                )))
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "monitor.header.updated".to_owned())
                .child(updated),
        );
    }
    line.when(stale, |row| {
        row.child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_color(theme::swatch(palette::WARNING))
                .debug_selector(|| "monitor.stale".to_owned())
                .child(ux.stale_badge),
        )
    })
}

fn monitor_status(
    state: &SessionMonitorState,
    connected: bool,
    ux: &MonitorUxStrings,
) -> (Tone, String) {
    let stopped = |reason: &str| copy::fill(ux.status_stopped, &[("reason", reason)]);
    if !connected {
        return (Tone::Danger, stopped(ux.reason_disconnected));
    }
    if state.paused {
        return (Tone::Neutral, ux.status_paused.to_owned());
    }
    if state.polling_stopped {
        let reason = match state.last_error.as_ref() {
            Some(MonitorFailure::Unsupported(_)) => ux.reason_unsupported,
            Some(MonitorFailure::EngineNotFound(_)) => ux.reason_engine_missing,
            Some(MonitorFailure::DaemonUnavailable { .. }) => ux.reason_daemon,
            Some(MonitorFailure::PermissionDenied { .. }) => ux.reason_permission,
            Some(MonitorFailure::Transient(_)) => ux.reason_errors,
            None => {
                if (state.active_tab == MonitorTab::Ports && state.ports.is_unavailable())
                    || (state.active_tab == MonitorTab::Services && state.services.is_unavailable())
                {
                    ux.reason_unsupported
                } else {
                    ux.reason_errors
                }
            }
        };
        return (Tone::Warning, stopped(reason));
    }
    if state.consecutive_failures > 0 {
        return (Tone::Warning, ux.status_retrying.to_owned());
    }
    if state.sampled_at_ms(state.active_tab).is_none()
        || state.sample_predates_connection(state.active_tab)
    {
        return (Tone::Neutral, ux.status_waiting.to_owned());
    }
    (Tone::Positive, ux.status_live.to_owned())
}
