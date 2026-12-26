//! Optional modules and the individual settings exposed by the monitor.

use super::*;

impl ShelluneView {
    /// Independent feature switches on AI Assistant settings (Runbooks & Built-in AI Assistant).
    pub(super) fn settings_modules_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let metrics = self.metrics();
        const MODULE_MIN_WIDTH: f32 = 220.0;
        let module_row =
            |id: &'static str, label: &'static str, hint: &'static str, control: Div| {
                div()
                    .id(SharedString::from(format!("settings.module.row.{id}")))
                    .debug_selector(move || format!("settings.row.{id}"))
                    .flex()
                    .flex_1()
                    .min_w(metrics.scale(MODULE_MIN_WIDTH))
                    .max_w_full()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .tooltip(components::tooltip(hint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(label),
                    )
                    .child(control.flex_none())
            };
        let rows = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::LOOSE))
            .child(module_row(
                "module-notes",
                strings.module_notes_label,
                strings.module_notes_hint,
                div().child(self.switch_control(
                    "settings.module.notes",
                    self.notes_enabled(),
                    cx,
                    |view, on, cx| view.set_notes_enabled(on, cx),
                )),
            ))
            .child(module_row(
                "module-ai",
                strings.module_ai_label,
                strings.module_ai_hint,
                div().child(self.switch_control(
                    "settings.module.ai",
                    self.ai_enabled(),
                    cx,
                    |view, on, cx| {
                        view.set_ai_enabled(on, cx);
                        if view.settings_item_hidden(view.settings_nav.current()) {
                            view.settings_select_item(Category::Workspace, 0, cx);
                        }
                    },
                )),
            ));
        self.settings_surface_card("modules")
            .py(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE))
            .child(rows)
            .child(self.settings_hint_line(
                "settings.intro.modules".to_owned(),
                strings.settings_modules_hint,
            ))
    }

    /// Dedicated System Monitor settings page (Connections -> System monitor, R9):
    /// master switch, all 5 sub-module toggles (Resources, Processes, Ports, Containers,
    /// Services), polling refresh interval, and bottom-bar live telemetry status pill.
    pub(super) fn settings_monitor_page(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let monitor_strings = copy::monitor_ux::monitor_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let metrics = self.metrics();

        const MODULE_NAME_WIDTH: f32 = 108.0;
        // The descriptions stay readable while all switches share one right edge.
        let module_row =
            |id: &'static str, label: &'static str, hint: &'static str, control: Div| {
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::HAIRLINE))
                    .debug_selector(move || format!("settings.row.{id}"))
                    .map(|row| self.settings_search_row(row, id))
                    .child(
                        div()
                            .w(metrics.scale(MODULE_NAME_WIDTH))
                            .flex_none()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(label),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            self.settings_hint_line(format!("settings.row.{id}.hint"), hint),
                        ),
                    )
                    .child(control.flex_none())
            };

        let mut rows = vec![self.settings_row(
            "module-monitor",
            monitor_strings.settings_module_label,
            monitor_strings.settings_module_hint,
            div().child(self.switch_control(
                "settings.module.monitor",
                self.monitor_prefs.is_enabled(),
                cx,
                |view, on, cx| view.set_monitor_enabled(on, cx),
            )),
        )];

        if self.monitor_prefs.is_enabled() {
            let sub_tabs_strip = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .py(metrics.space(spacing::HAIRLINE))
                .debug_selector(|| "settings.module.monitor.sub".to_owned())
                .child(module_row(
                    "module-monitor-resources",
                    monitor_strings.settings_resources_label,
                    monitor_strings.settings_resources_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.resources",
                        self.monitor_prefs.resources_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_resources_enabled(on, cx),
                    )),
                ))
                .child(module_row(
                    "module-monitor-processes",
                    monitor_strings.settings_processes_label,
                    monitor_strings.settings_processes_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.processes",
                        self.monitor_prefs.processes_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_processes_enabled(on, cx),
                    )),
                ))
                .child(module_row(
                    "module-monitor-ports",
                    monitor_strings.settings_ports_label,
                    monitor_strings.settings_ports_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.ports",
                        self.monitor_prefs.ports_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_ports_enabled(on, cx),
                    )),
                ))
                .child(module_row(
                    "module-monitor-containers",
                    monitor_strings.settings_containers_label,
                    monitor_strings.settings_containers_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.containers",
                        self.monitor_prefs.containers_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_containers_enabled(on, cx),
                    )),
                ))
                .child(module_row(
                    "module-monitor-services",
                    monitor_strings.settings_services_label,
                    monitor_strings.settings_services_hint,
                    div().child(self.switch_control(
                        "settings.module.monitor.services",
                        self.monitor_prefs.services_enabled(),
                        cx,
                        |view, on, cx| view.set_monitor_services_enabled(on, cx),
                    )),
                ));
            rows.push(sub_tabs_strip);

            let interval_secs = self.monitor_prefs.interval_secs();
            let can_dec = interval_secs > shellune_storage::MIN_MONITOR_INTERVAL_SECS;
            let can_inc = interval_secs < shellune_storage::MAX_MONITOR_INTERVAL_SECS;
            let interval_text = copy::fill(
                monitor_strings.settings_interval_unit,
                &[("secs", &interval_secs.to_string())],
            );
            let interval_control = div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    components::compact_button("−", components::Variant::Secondary, metrics)
                        .id("settings.module.monitor.interval.less")
                        .debug_selector(|| "settings.module.monitor.interval.less".to_owned())
                        .tooltip(components::tooltip(monitor_strings.settings_interval_less))
                        .when(!can_dec, |b| b.opacity(0.45).cursor_default())
                        .when(can_dec, |b| {
                            b.on_click(cx.listener(move |view, _, _, cx| {
                                view.set_monitor_interval_secs(interval_secs.saturating_sub(1), cx);
                            }))
                        }),
                )
                .child(
                    div()
                        .min_w(metrics.scale(MONITOR_INTERVAL_VALUE_MIN_WIDTH))
                        .flex()
                        .justify_center()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "settings.module.monitor.interval.value".to_owned())
                        .child(interval_text),
                )
                .child(
                    components::compact_button("+", components::Variant::Secondary, metrics)
                        .id("settings.module.monitor.interval.more")
                        .when_some(
                            self.settings_target_focus("settings.module.monitor.interval.more"),
                            |button, focus| {
                                button
                                    .track_focus(&focus)
                                    .focus(super::super::files_focus_ring)
                                    .on_key_down(cx.listener(
                                        |view, event: &KeyDownEvent, _, cx| {
                                            if event.keystroke.modifiers.modified() {
                                                return;
                                            }
                                            let interval = view.monitor_prefs.interval_secs();
                                            let next = match event.keystroke.key.as_str() {
                                                "left" | "down" => interval.saturating_sub(1),
                                                "right" | "up" => interval.saturating_add(1),
                                                _ => return,
                                            };
                                            view.set_monitor_interval_secs(next, cx);
                                            cx.stop_propagation();
                                        },
                                    ))
                            },
                        )
                        .debug_selector(|| "settings.module.monitor.interval.more".to_owned())
                        .tooltip(components::tooltip(monitor_strings.settings_interval_more))
                        .when(!can_inc, |b| b.opacity(0.45).cursor_default())
                        .when(can_inc, |b| {
                            b.on_click(cx.listener(move |view, _, _, cx| {
                                view.set_monitor_interval_secs(interval_secs.saturating_add(1), cx);
                            }))
                        }),
                );

            rows.push(self.settings_row(
                "module-monitor-interval",
                monitor_strings.settings_interval_label,
                monitor_strings.settings_interval_hint,
                interval_control,
            ));

            rows.push(self.settings_row(
                "module-monitor-status-pill",
                wb.monitor_pill_toggle_label,
                wb.monitor_pill_toggle_hint,
                div().child(self.switch_control(
                    "settings.module.monitor.status_pill",
                    self.monitor_prefs.status_pill_enabled(),
                    cx,
                    |view, on, cx| view.set_monitor_status_pill_enabled(on, cx),
                )),
            ));
        }

        self.settings_card("monitor", rows)
    }
}
