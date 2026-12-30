//! Target, live sampling state, section tabs, and polling controls.

use super::*;
use crate::app::workbench::RightDockLayout;

/// The page from which the status and the controls stand beside its title. A narrower one
/// keeps the status there and has the controls beside the tabs.
const PAGE_CONTROLS_MIN_WIDTH: f32 = 860.0;

/// The longest an age under a minute gets, so that the layout does not follow the clock.
const LONGEST_FRESH_AGE_MS: u64 = 59_000;

/// How the controls of the sampling are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Controls {
    /// Beside a page's title: the range and the interval, and the assistant by name.
    Named,
    /// Icons, with the interval alone.
    Icons,
    /// Icons, with the status on the menu of the interval.
    Merged,
    /// That menu alone, holding everything else.
    Folded,
}

/// The state of the sampling in words.
struct SamplingStatus {
    tone: Tone,
    /// The whole of it.
    full: String,
    /// A few words, for the panel; the notice under the header says the rest.
    short: &'static str,
}

impl ShelluneView {
    /// The title with the state of the sampling and its controls, and the tabs under it: two
    /// rows on the page and beside a terminal (R4).
    pub(super) fn monitor_panel_header(
        &self,
        target: Option<(SessionId, MonitorSourceKind)>,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(|| "monitor.header".to_owned());
        if fullscreen {
            self.monitor_page_head(header, target, connected, metrics, cx)
        } else {
            self.monitor_side_head(header, target, connected, metrics, cx)
        }
    }

    fn monitor_page_head(
        &self,
        header: Div,
        target: Option<(SessionId, MonitorSourceKind)>,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let state = target.and_then(|(id, _)| self.monitor.get(id));
        let wide = self.monitor_surface_width(metrics) >= metrics.scale(PAGE_CONTROLS_MIN_WIDTH);
        let name = target.map(|(id, kind)| {
            let label = self.monitor_target_label(id, kind);
            div()
                .id("monitor.header.target")
                .debug_selector(|| "monitor.header.target".to_owned())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(format!("{}: {label}", ux.target_label)))
                .child(label)
        });
        let status = state.map(|state| status_line(state, connected, locale, metrics));
        let mut controls = target.zip(state).map(|((id, kind), state)| {
            let form = if wide {
                Controls::Named
            } else {
                Controls::Icons
            };
            self.monitor_controls(id, kind, state, connected, form, metrics, cx)
        });
        let dock = self
            .monitor_stop(
                components::icon_only_button(Icon::SplitRight, metrics)
                    .flex_none()
                    .mr(-components::icon_button_inset(metrics))
                    .id("monitor.fullscreen.dock"),
            )
            .debug_selector(|| "monitor.fullscreen.dock".to_owned())
            .tooltip(components::tooltip(
                copy::shared_for(locale).dock_side_panel,
            ))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.dock_fullscreen_to_side_panel(SessionSidePanel::Monitor, window, cx);
            }));
        // The name gives way, so the status and the controls end at the page's margin.
        let beside = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .children(name)
            .children(status)
            .children(wide.then(|| controls.take()).flatten());
        let page_margin = self.page_margin();
        header
            .child(
                components::page_header(
                    ux.panel_title,
                    Some(beside.into_any_element()),
                    Some(dock.into_any_element()),
                    metrics,
                )
                .px(page_margin),
            )
            .children(state.map(|state| {
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .px(page_margin)
                    .pb(metrics.space(spacing::SNUG))
                    .debug_selector(|| "monitor.tab_row".to_owned())
                    .child(self.monitor_sub_tab_bar(state, None, metrics, cx))
                    .children(controls)
            }))
    }

    fn monitor_side_head(
        &self,
        header: Div,
        target: Option<(SessionId, MonitorSourceKind)>,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let watched = target.and_then(|(id, kind)| Some((id, kind, self.monitor.get(id)?)));
        // In a shared column the dock's own tabs take the place of the title, so what the
        // title would carry moves into the menu.
        let integrated = self.monitor_dock_integrated();
        let form = self.monitor_side_controls(metrics);
        let mut title = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.header.title".to_owned())
                    .child(ux.panel_title),
            );
        if let Some((id, kind, state)) = watched
            && form == Controls::Icons
        {
            title = title.child(self.monitor_short_status(id, kind, state, connected, metrics));
        }
        let controls = watched.map(|(id, kind, state)| {
            self.monitor_controls(id, kind, state, connected, form, metrics, cx)
                .when(integrated, |controls| controls.flex_1().justify_end())
                .into_any_element()
        });
        let room = self.monitor_surface_width(metrics) - metrics.space(spacing::SNUG) * 2.0;
        header
            .child(
                self.side_panel_header_row(
                    SessionSidePanel::Monitor,
                    title.into_any_element(),
                    controls,
                    cx,
                )
                .border_b_0(),
            )
            .children(watched.map(|(_, _, state)| {
                div()
                    .flex()
                    .flex_none()
                    .px(metrics.space(spacing::SNUG))
                    .pb(metrics.space(spacing::NARROW))
                    .debug_selector(|| "monitor.tab_row".to_owned())
                    .child(self.monitor_sub_tab_bar(state, Some(room), metrics, cx))
            }))
    }

    /// The fullest form of the controls that fits in the panel's one row with the title and
    /// the last sample's age.
    fn monitor_side_controls(&self, metrics: Metrics) -> Controls {
        if self.monitor_dock_integrated() {
            return Controls::Folded;
        }
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let caption = metrics.caption_size();
        let age = format_age(LONGEST_FRESH_AGE_MS, 0, locale);
        let interval = self.monitor_interval_label(ux);
        // The interval, pause, refresh and the assistant; then expand and close.
        let icons = metrics.hit_target() * 5.0;
        let merged = words_width(ux.panel_title, metrics.label_size())
            + metrics.scale(STATUS_DOT_SIZE)
            + words_width(&age, caption)
            + metrics.small_icon_size()
            + icons
            // The panel's margins, the gaps around the status and inside the interval, and
            // those between the controls.
            + metrics.space(spacing::SNUG) * 2.0
            + metrics.space(spacing::TIGHT) * 2.0
            + metrics.space(spacing::NARROW) * 3.0
            + metrics.space(spacing::HALF) * 3.0
            + metrics.space(spacing::HAIRLINE) * 3.0;
        let width = self.monitor_surface_width(metrics);
        if merged + words_width(&interval, caption) + metrics.space(spacing::TIGHT) <= width {
            Controls::Icons
        } else if merged <= width {
            Controls::Merged
        } else {
            Controls::Folded
        }
    }

    fn monitor_interval_label(&self, ux: &MonitorUxStrings) -> String {
        copy::fill(
            ux.settings_interval_unit,
            &[("secs", &self.monitor_prefs.interval_secs().to_string())],
        )
    }

    /// The mark of the sampling's state and the age of the last sample, or a few words where
    /// it is not live. The tooltip says the whole of it with the target's name.
    fn monitor_short_status(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        state: &SessionMonitorState,
        connected: bool,
        metrics: Metrics,
    ) -> Stateful<Div> {
        let ux = monitor_ux_for(self.workspace.locale());
        let status = monitor_status(state, connected, ux);
        let (words, fresh) = self.monitor_short_words(state, &status);
        div()
            .id("monitor.header.sampling")
            .debug_selector(|| "monitor.header.sampling".to_owned())
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .tooltip(components::tooltip(format!(
                "{} · {}",
                self.monitor_target_label(session_id, kind),
                status.full
            )))
            .child(sampling_dot(status.tone, metrics))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .debug_selector(move || short_status_selector(fresh))
                    .child(words),
            )
    }

    /// What the panel says of the sampling, and whether that is the age of the last sample.
    fn monitor_short_words(
        &self,
        state: &SessionMonitorState,
        status: &SamplingStatus,
    ) -> (String, bool) {
        match state.sampled_at_ms(state.active_tab) {
            Some(at) if status.tone == Tone::Positive => {
                (format_age(now_unix_ms(), at, self.workspace.locale()), true)
            }
            _ => (status.short.to_owned(), false),
        }
    }

    /// The five views of the monitor. In a panel `room` wide they fill its row, and wrap
    /// where even the small names do not fit.
    fn monitor_sub_tab_bar(
        &self,
        state: &SessionMonitorState,
        room: Option<Pixels>,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let active_tab = state.active_tab;
        let tabs: Vec<_> = self
            .monitor_prefs
            .enabled_tabs()
            .into_iter()
            .map(|tab| {
                let label = match tab {
                    MonitorTab::Resources => ux.tab_resources,
                    MonitorTab::Processes => ux.tab_processes,
                    MonitorTab::Ports => wb.monitor_tab_ports,
                    MonitorTab::Containers => ux.tab_containers,
                    MonitorTab::Services => wb.monitor_tab_services,
                };
                (tab, label)
            })
            .collect();
        let needed = |size: Pixels| {
            let each = metrics.space(spacing::HAIRLINE) * 2.0
                + metrics.space(spacing::HALF)
                + px(components::HAIRLINE_WIDTH) * 2.0;
            tabs.iter().fold(
                metrics.space(spacing::HALF) + px(components::HAIRLINE_WIDTH) * 2.0,
                |sum, (_, label)| sum + words_width(label, size) + each,
            )
        };
        let size = if room.is_none_or(|room| needed(metrics.label_size()) <= room) {
            metrics.label_size()
        } else {
            metrics.caption_size()
        };
        let track = match room {
            None => components::page_tabs(metrics),
            Some(room) if needed(size) <= room => components::page_tabs(metrics).w_full(),
            Some(_) => components::segmented_lines(metrics),
        };
        track
            .debug_selector(|| "monitor.tabs".to_owned())
            .children(tabs.into_iter().map(|(tab, label)| {
                let active = tab == active_tab;
                let selector = format!("monitor.tab.{}", tab.id());
                self.monitor_stop(
                    components::page_tab(label, active, metrics)
                        .text_size(size)
                        .when(room.is_some(), |tab| {
                            tab.flex_grow().px(metrics.space(spacing::HAIRLINE))
                        })
                        .when(room.is_none(), |tab| tab.px(metrics.space(spacing::SNUG)))
                        .id(SharedString::from(selector.clone())),
                )
                .debug_selector(move || selector.clone())
                .when(!active, |button| {
                    button.on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_select_tab(tab, cx);
                    }))
                })
            }))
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
        form: Controls,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let resources = state.active_tab == MonitorTab::Resources;
        let every = self.monitor_interval_label(ux);
        let hint = if resources {
            format!("{} · {}", ux.time_range, ux.settings_interval_label)
        } else {
            ux.settings_interval_label.to_owned()
        };
        let status = monitor_status(state, connected, ux);
        let (label, hint) = match form {
            Controls::Named if resources => (
                format!("{} · {every}", self.monitor_window_label(state.time_window)),
                hint,
            ),
            Controls::Named | Controls::Icons => (every, hint),
            Controls::Merged | Controls::Folded => (
                self.monitor_short_words(state, &status).0,
                format!(
                    "{} · {}\n{hint}",
                    self.monitor_target_label(session_id, kind),
                    status.full
                ),
            ),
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

        let row = div()
            .debug_selector(|| "monitor.tab_controls".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF));
        let merged = matches!(form, Controls::Merged | Controls::Folded);
        let row = if merged {
            let (_, fresh) = self.monitor_short_words(state, &status);
            row.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .debug_selector(move || short_status_selector(fresh))
                    .child(sampling_dot(status.tone, metrics))
                    .child(timing),
            )
        } else {
            row.child(timing)
        };
        if form == Controls::Folded {
            return row;
        }
        row.children(self.monitor_sampling_buttons(
            session_id,
            kind,
            state,
            connected,
            form == Controls::Named,
            metrics,
            cx,
        ))
    }

    /// Pause, one refresh, and the assistant while there is something to ask it about.
    #[allow(clippy::too_many_arguments)]
    fn monitor_sampling_buttons(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        state: &SessionMonitorState,
        connected: bool,
        named: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let ux = monitor_ux_for(self.workspace.locale());
        let paused = state.paused;
        let in_flight = state.in_flight;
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
            let action = if named {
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

        let mut buttons = vec![pause_btn, refresh_btn];
        buttons.extend(diagnose);
        buttons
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
        kind: MonitorSourceKind,
        state: &SessionMonitorState,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let group = |label: &'static str, names: Vec<String>, choices: Vec<Stateful<Div>>| {
            self.monitor_menu_group(label, &names, monitor_choices(metrics), choices, metrics)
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
        let folded = self.workspace.destination() != Destination::Monitor
            && self.monitor_side_controls(metrics) == Controls::Folded;
        let buttons = folded.then(|| {
            div()
                .flex()
                .flex_none()
                .gap(metrics.space(spacing::HALF))
                .children(self.monitor_sampling_buttons(
                    session_id, kind, state, connected, false, metrics, cx,
                ))
        });
        monitor_menu_card("monitor.interval.menu", metrics)
            .children(range)
            .child(intervals)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .ml(-metrics.space(spacing::TIGHT))
                    .child(watch)
                    .children(buttons),
            )
    }

    /// One group of a [`monitor_menu_card`]: what is chosen, and the choices at the end of its
    /// line. In a panel narrower than the choices they take the whole line and wrap inside
    /// it, instead of running past the panel's edge.
    pub(super) fn monitor_menu_group(
        &self,
        label: &'static str,
        names: &[String],
        track: Div,
        choices: Vec<Stateful<Div>>,
        metrics: Metrics,
    ) -> Div {
        // The panel's margins, then the card's padding and edges.
        let room = self.monitor_surface_width(metrics)
            - metrics.space(spacing::SNUG) * 4.0
            - px(components::HAIRLINE_WIDTH) * 2.0;
        let gap = metrics.space(spacing::HALF);
        let reserved = names
            .iter()
            .map(|name| {
                components::segment_reserved_width(name, metrics).max(metrics.hit_target()) + gap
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
                track
                    .when(reserved > room, |track| {
                        track.flex_shrink().w_full().min_w_0().flex_wrap()
                    })
                    .children(choices),
            )
    }

    /// Whether the dock's own tabs stand where the panel's title would.
    fn monitor_dock_integrated(&self) -> bool {
        matches!(
            self.right_dock_layout(),
            RightDockLayout::SingleTabbed | RightDockLayout::NarrowFull
        ) && self.effective_right_dock_tools().len() > 1
    }
}

/// The card a menu of the header or of a toolbar opens in, in the flow of the panel.
pub(super) fn monitor_menu_card(selector: &'static str, metrics: Metrics) -> Div {
    components::soft_surface(metrics)
        .flex_none()
        .gap(metrics.space(spacing::TIGHT))
        .p(metrics.space(spacing::SNUG))
        .debug_selector(move || selector.to_owned())
}

/// About how wide `text` is drawn at `size`: a full em for a wide glyph, and what the letters
/// of an interface font take on average for the others.
fn words_width(text: &str, size: Pixels) -> Pixels {
    const LETTER_EM: f32 = 0.56;
    let ems: f32 = text
        .chars()
        .map(|ch| if ch.is_ascii() { LETTER_EM } else { 1.0 })
        .sum();
    size * ems
}

fn short_status_selector(fresh: bool) -> String {
    if fresh {
        "monitor.header.updated".to_owned()
    } else {
        "monitor.header.status".to_owned()
    }
}

fn sampling_dot(tone: Tone, metrics: Metrics) -> Div {
    components::status_dot(tone, metrics)
}

/// The state of the sampling on a page: its mark, its word and the age of the last sample.
fn status_line(
    state: &SessionMonitorState,
    connected: bool,
    locale: copy::Locale,
    metrics: Metrics,
) -> Div {
    let ux = monitor_ux_for(locale);
    let status = monitor_status(state, connected, ux);
    let sampled = state.sampled_at_ms(state.active_tab);
    let stale = ((!connected || state.polling_stopped) && sampled.is_some())
        || state.sample_predates_connection(state.active_tab);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::NARROW))
        .whitespace_nowrap()
        .text_size(metrics.caption_size())
        .debug_selector(|| "monitor.header.sampling".to_owned())
        .child(sampling_dot(status.tone, metrics))
        .child(
            div()
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "monitor.header.status".to_owned())
                .child(status.full),
        )
        .children(sampled.map(|at| {
            components::tabular(div())
                .id("monitor.header.updated")
                .tooltip(components::tooltip(format!(
                    "{} UTC",
                    format_sample_clock(at)
                )))
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "monitor.header.updated".to_owned())
                .child(format_age(now_unix_ms(), at, locale))
        }))
        .when(stale, |row| {
            row.child(
                div()
                    .text_color(theme::swatch(palette::WARNING))
                    .debug_selector(|| "monitor.stale".to_owned())
                    .child(ux.stale_badge),
            )
        })
}

fn monitor_status(
    state: &SessionMonitorState,
    connected: bool,
    ux: &'static MonitorUxStrings,
) -> SamplingStatus {
    let stopped = |tone: Tone, reason: &'static str, short: &'static str| SamplingStatus {
        tone,
        full: copy::fill(ux.status_stopped, &[("reason", reason)]),
        short,
    };
    let plain = |tone: Tone, words: &'static str| SamplingStatus {
        tone,
        full: words.to_owned(),
        short: words,
    };
    if !connected {
        return stopped(Tone::Danger, ux.reason_disconnected, ux.status_offline);
    }
    if state.paused {
        return plain(Tone::Neutral, ux.status_paused);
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
        return stopped(Tone::Warning, reason, ux.state_stopped);
    }
    if state.consecutive_failures > 0 {
        return plain(Tone::Warning, ux.status_retrying);
    }
    if state.sampled_at_ms(state.active_tab).is_none()
        || state.sample_predates_connection(state.active_tab)
    {
        return plain(Tone::Neutral, ux.status_waiting);
    }
    plain(Tone::Positive, ux.status_live)
}
