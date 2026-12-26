//! Process table, tree, selection details and per-process actions.

use super::*;

const PROCESS_TOOLBAR_WIDTH: f32 = 700.0;
const COMMAND_EXTRA_WIDTH: f32 = 96.0;
const PROCESS_FACT_MAX_WIDTH: f32 = 154.0;
const COMMAND_LINE_MAX_HEIGHT: f32 = 112.0;

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Processes Tab (R2)
    // -----------------------------------------------------------------------

    pub(super) fn monitor_processes_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let sort_key = state.map(|s| s.process_sort_key).unwrap_or_default();
        let sort_desc = state.is_none_or(|s| s.process_sort_desc);
        let columns = self.monitor_process_columns(metrics);

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.processes".to_owned());

        let wide = self.monitor_surface_width(metrics) >= metrics.scale(PROCESS_TOOLBAR_WIDTH);
        let mut toolbar = div()
            .flex()
            .flex_none()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .when(wide, |row| row.items_center())
            .when(!wide, |row| row.flex_col());
        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            toolbar = toolbar.child(
                div()
                    .min_w_0()
                    .when(wide, |field| field.flex_1())
                    .debug_selector(|| "monitor.processes.filter".to_owned())
                    .child(field.clone()),
            );
        }

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(6, metrics));
        };
        if let Some((tone, msg)) = st.process_notice.as_ref() {
            root = root.child(monitor_notice_strip(*tone, msg, metrics));
        }

        let list_data = st.process_list();
        let total = st.processes.len();
        let shown = list_data.matched;
        let capped = list_data.before_cap > MAX_PROCESS_ROWS;
        let (running_count, zombie_count) = st.process_state_counts();
        let mut count_line = if capped {
            // A selection pinned past the cap is drawn too, so it is counted too.
            let drawn = list_data.rows.len();
            copy::fill(
                ux.process_cap,
                &[
                    ("shown", &drawn.to_string()),
                    ("total", &list_data.before_cap.to_string()),
                ],
            )
        } else if shown == total && !st.process_filter_active() {
            copy::fill(ux.process_total, &[("count", &total.to_string())])
        } else {
            copy::fill(
                ux.process_count,
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            )
        };
        if running_count > 0 {
            count_line.push_str(" · ");
            count_line.push_str(&copy::fill(
                ux.process_running_count,
                &[("count", &running_count.to_string())],
            ));
        }
        if zombie_count > 0 {
            count_line.push_str(" · ");
            count_line.push_str(&copy::fill(
                ux.process_zombie_count,
                &[("count", &zombie_count.to_string())],
            ));
        }

        let active_preset = st.process_filter_preset;
        let view_mode = st.process_view_mode;
        let wb = workbench_ux_for(self.workspace.locale());
        let mut preset_row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.processes.presets".to_owned());
        let mut preset_chips = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for preset in ProcessFilterPreset::ALL {
            let label = match preset {
                ProcessFilterPreset::All => ux.process_filter_all,
                ProcessFilterPreset::Running => ux.process_filter_running,
                ProcessFilterPreset::HighCpu => ux.process_filter_high_cpu,
            };
            let active = preset == active_preset;
            let sel = format!("monitor.processes.preset.{}", preset.id());
            let chip = self
                .monitor_stop(monitor_choice(sel, label, active, metrics))
                .when(preset == ProcessFilterPreset::HighCpu, |chip| {
                    chip.tooltip(components::tooltip(ux.process_filter_high_hint))
                })
                .when(!active, |chip| {
                    chip.on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.process_filter_preset = preset;
                        st.open_dropdown = None;
                        st.processes_scroll.handle(fullscreen).scroll_to_item(0);
                        cx.notify();
                    }))
                });
            preset_chips = preset_chips.child(chip);
        }

        let mut mode_chips = div()
            .flex()
            .flex_none()
            .ml_auto()
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::CANVAS))
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.processes.view_mode".to_owned());
        for mode in [ProcessViewMode::Table, ProcessViewMode::Tree] {
            let label = match mode {
                ProcessViewMode::Table => wb.monitor_process_view_table,
                ProcessViewMode::Tree => wb.monitor_process_view_tree,
            };
            let active = mode == view_mode;
            let sel = format!("monitor.processes.view.{}", mode.id());
            let chip = self
                .monitor_stop(monitor_choice(sel, label, active, metrics))
                .when(!active, |chip| {
                    chip.on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.process_view_mode = mode;
                        st.open_dropdown = None;
                        st.processes_scroll.handle(fullscreen).scroll_to_item(0);
                        cx.notify();
                    }))
                });
            mode_chips = mode_chips.child(chip);
        }
        preset_row = preset_row.child(preset_chips).child(mode_chips);

        root = root.child(toolbar.child(preset_row)).child(
            div()
                .flex_none()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(move || {
                    if capped {
                        "monitor.processes.cap".to_owned()
                    } else {
                        "monitor.processes.count".to_owned()
                    }
                })
                .child(count_line),
        );

        root = root.child(
            self.monitor_process_header(session_id, sort_key, sort_desc, columns, metrics, cx),
        );

        let mut list = div()
            .id("monitor.processes.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.processes_scroll.handle(fullscreen))
            .debug_selector(|| "monitor.processes.list".to_owned());

        let selected_pid = st.selected_pid;
        let actions_open = st.open_dropdown == Some(MonitorDropdown::ProcessActions);
        let can_act = connected
            && !st.process_action_busy
            && !st.sample_predates_connection(MonitorTab::Processes);

        if list_data.rows.is_empty() {
            if st.sampled_at_ms(MonitorTab::Processes).is_none()
                && st.last_error.is_none()
                && connected
            {
                list = list.child(monitor_waiting(st, 6, ux, metrics));
            } else if st.sampled_at_ms(MonitorTab::Processes).is_some() {
                list = list.child(monitor_empty_row(ux.process_empty, metrics));
                if st.process_filter_active() {
                    list = list.child(
                        div().flex().child(
                            self.monitor_stop(
                                components::compact_button(
                                    ux.process_reset,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id("monitor.processes.clear_filters"),
                            )
                            .debug_selector(|| "monitor.processes.clear_filters".to_owned())
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                    st.process_filter.clear();
                                    st.process_filter_preset = ProcessFilterPreset::All;
                                    st.open_dropdown = None;
                                    st.processes_scroll.handle(fullscreen).scroll_to_item(0);
                                    view.monitor_sync_filter_fields(cx);
                                    cx.notify();
                                },
                            )),
                        ),
                    );
                }
            }
        }
        for (tree, proc) in &list_data.rows {
            let selected = selected_pid == Some(proc.pid);
            let collapsed =
                !st.process_filter_active() && st.collapsed_tree_pids.contains(&proc.pid);
            let row = self.monitor_process_row(
                session_id,
                proc,
                tree.as_ref(),
                collapsed,
                selected,
                columns,
                metrics,
                cx,
            );
            // A selected row and its expanded details occupy one scroll slot. The
            // keyboard and the list therefore agree on the index of every process.
            if selected {
                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .min_w_0()
                        .child(row)
                        .child(self.monitor_process_details(
                            session_id,
                            kind,
                            proc,
                            can_act,
                            actions_open,
                            metrics,
                            cx,
                        )),
                );
            } else {
                list = list.child(row);
            }
        }

        root.child(list)
    }

    fn monitor_process_header(
        &self,
        session_id: SessionId,
        sort_key: ProcessSortKey,
        sort_desc: bool,
        columns: ProcessColumns,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let column = |key: Option<ProcessSortKey>,
                      label: &'static str,
                      width: Option<f32>,
                      right: bool|
         -> AnyElement {
            let active = key == Some(sort_key);
            let arrow = if active {
                if sort_desc { " ↓" } else { " ↑" }
            } else {
                ""
            };
            let mut cell = div()
                .truncate()
                .text_size(metrics.caption_size())
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(theme::swatch(if active {
                    palette::ACCENT_ON_TINT
                } else {
                    palette::TEXT_SECONDARY
                }))
                .child(format!("{label}{arrow}"));
            cell = match width {
                Some(w) => cell.flex_none().w(metrics.scale(w)),
                None => cell.flex_1().min_w_0().when(key.is_none(), |cell| {
                    cell.flex_basis(metrics.scale(COMMAND_EXTRA_WIDTH))
                }),
            };
            if right {
                cell = cell.text_right();
            }
            match key {
                Some(key) => {
                    let sel = format!("monitor.processes.sort.{}", key.id());
                    self.monitor_stop(cell.id(SharedString::from(sel.clone())))
                        .debug_selector(move || sel.clone())
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let fullscreen = view.monitor_fullscreen_drawn();
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.toggle_process_sort(key);
                            st.processes_scroll.handle(fullscreen).scroll_to_item(0);
                            cx.notify();
                        }))
                        .into_any_element()
                }
                None => cell
                    .debug_selector(move || format!("monitor.processes.column.{label}"))
                    .into_any_element(),
            }
        };
        let mut cells = vec![
            column(
                Some(ProcessSortKey::Pid),
                ux.sort_pid,
                Some(COL_PID_WIDTH),
                true,
            ),
            column(Some(ProcessSortKey::Name), ux.sort_name, None, false),
        ];
        let wide = columns == ProcessColumns::Wide;
        if wide {
            cells.push(column(None, ux.process_cmdline, None, false));
        }
        if columns != ProcessColumns::Narrow {
            cells.push(column(
                Some(ProcessSortKey::User),
                ux.sort_user,
                Some(COL_USER_WIDTH),
                false,
            ));
        }
        if wide {
            cells.push(column(None, ux.process_state, Some(COL_STATE_WIDTH), false));
            cells.push(column(
                None,
                ux.process_elapsed,
                Some(COL_ELAPSED_WIDTH),
                true,
            ));
        }
        cells.push(column(
            Some(ProcessSortKey::Cpu),
            SORT_CPU,
            Some(COL_PCT_WIDTH),
            true,
        ));
        cells.push(column(
            Some(ProcessSortKey::Mem),
            ux.sort_mem,
            Some(COL_PCT_WIDTH),
            true,
        ));
        if columns != ProcessColumns::Narrow {
            cells.push(column(
                Some(ProcessSortKey::Rss),
                ux.sort_rss,
                Some(COL_RSS_WIDTH),
                true,
            ));
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .min_h(metrics.hit_target())
            .rounded(metrics.radius_small())
            .bg(theme::swatch(palette::SURFACE_HOVER))
            .debug_selector(|| "monitor.processes.header".to_owned())
            .children(cells)
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_process_row(
        &self,
        session_id: SessionId,
        proc: &ProcessEntry,
        tree_row: Option<&ProcessTreeRow>,
        tree_collapsed: bool,
        is_selected: bool,
        columns: ProcessColumns,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ux = monitor_ux_for(self.workspace.locale());
        let pid = proc.pid;
        let number = |text: String, width: f32| {
            div()
                .flex_none()
                .w(metrics.scale(width))
                .truncate()
                .text_right()
                .font_family(crate::app::terminal::monospace_family())
                .child(text)
        };
        let user = if proc.user.trim().is_empty() {
            ux.metric_unavailable.to_owned()
        } else {
            proc.user.clone()
        };
        let rss = proc.rss_kib.map_or_else(
            || ux.metric_unavailable.to_owned(),
            |kib| format_bytes(kib.saturating_mul(1024)),
        );
        let ancestor_only = tree_row.is_some_and(|r| !r.is_direct_match);
        let name_color = if is_selected {
            palette::ACCENT_ON_TINT
        } else if ancestor_only {
            palette::TEXT_MUTED
        } else {
            palette::TEXT_PRIMARY
        };
        let mut name_cell = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE));
        if let Some(tr) = tree_row {
            let max_indent = if columns == ProcessColumns::Narrow {
                1
            } else {
                5
            };
            let indent_steps = tr.depth.min(max_indent) as f32;
            if indent_steps > 0.0 {
                name_cell = name_cell.pl(metrics.scale(TREE_INDENT_STEP) * indent_steps);
            }
            if tr.has_children
                && self
                    .monitor
                    .get(session_id)
                    .is_some_and(SessionMonitorState::process_filter_active)
            {
                // Searching forces matching descendants open. Keep the stored collapse
                // choices for when the filter is cleared.
                name_cell = name_cell.child(icons::icon(
                    Icon::ChevronDown,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                ));
            } else if tr.has_children {
                let toggle_icon = if tree_collapsed {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                };
                name_cell = name_cell.child(
                    div()
                        .id(SharedString::from(format!(
                            "monitor.process.tree.toggle.{pid}"
                        )))
                        .debug_selector(move || format!("monitor.process.tree.toggle.{pid}"))
                        .flex_none()
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.toggle_tree_node(pid);
                            cx.notify();
                        }))
                        .child(icons::icon(
                            toggle_icon,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )),
                );
            }
        }
        name_cell = name_cell.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(if ancestor_only {
                    FontWeight::NORMAL
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(theme::swatch(name_color))
                .child(proc.command.clone()),
        );

        let mut row = div()
            .id(SharedString::from(format!("monitor.process.{pid}")))
            .debug_selector(move || format!("monitor.process.{pid}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .min_h(metrics.control_height())
            .rounded(metrics.radius_small())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .cursor_pointer()
            .when(is_selected, |row| {
                row.bg(theme::swatch(palette::ACCENT_TINT))
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            })
            .when(!is_selected, |row| {
                row.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                st.selected_pid = if st.selected_pid == Some(pid) {
                    None
                } else {
                    Some(pid)
                };
                if st.open_dropdown == Some(MonitorDropdown::ProcessActions) {
                    st.open_dropdown = None;
                }
                cx.notify();
            }))
            .child(number(pid.to_string(), COL_PID_WIDTH))
            .child(name_cell);
        let wide = columns == ProcessColumns::Wide;
        if wide {
            row = row.child(
                div()
                    .debug_selector(move || format!("monitor.process.{pid}.command"))
                    .flex_1()
                    .flex_basis(metrics.scale(COMMAND_EXTRA_WIDTH))
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .child(proc.command_line.clone()),
            );
        }
        if columns != ProcessColumns::Narrow {
            row = row.child(
                div()
                    .flex_none()
                    .w(metrics.scale(COL_USER_WIDTH))
                    .truncate()
                    .child(user),
            );
        }
        if wide {
            let state = if proc.state.trim().is_empty() {
                ux.metric_unavailable.to_owned()
            } else {
                proc.state.clone()
            };
            let elapsed = proc
                .elapsed
                .clone()
                .unwrap_or_else(|| ux.metric_unavailable.to_owned());
            row = row
                .child(
                    div()
                        .flex_none()
                        .w(metrics.scale(COL_STATE_WIDTH))
                        .truncate()
                        .child(state),
                )
                .child(number(elapsed, COL_ELAPSED_WIDTH));
        }
        let meter = |value: Option<f32>, color: theme::Token| {
            let pct = value.filter(|n| n.is_finite() && *n >= 0.0);
            div()
                .flex_none()
                .relative()
                .w(metrics.scale(COL_PCT_WIDTH))
                .pb(metrics.space(spacing::HALF))
                .when_some(pct.filter(|p| *p >= 5.0), |meter, percent| {
                    meter.child(
                        div()
                            .absolute()
                            .right_0()
                            .bottom_0()
                            .h(metrics.scale(spacing::HALF))
                            .rounded_full()
                            .w(gpui::relative((percent / 100.0).min(1.0)))
                            .bg(theme::faded(theme::swatch(color), 0.75)),
                    )
                })
                .child(
                    number(format_percent(pct, ux.metric_unavailable), COL_PCT_WIDTH)
                        .relative()
                        .when(pct.is_none(), |text| {
                            text.text_color(theme::swatch(palette::TEXT_MUTED))
                        }),
                )
        };
        row = row
            .child(meter(proc.cpu_percent, palette::ACCENT))
            .child(meter(proc.mem_percent, palette::POSITIVE));
        if columns != ProcessColumns::Narrow {
            row = row.child(number(rss, COL_RSS_WIDTH));
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_process_details(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        proc: &ProcessEntry,
        can_act: bool,
        actions_open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let pid = proc.pid;
        let placeholder = ux.metric_unavailable;
        let text_or = |value: &str| {
            if value.trim().is_empty() {
                placeholder.to_owned()
            } else {
                value.to_owned()
            }
        };
        let pairs = [
            (
                ux.process_ppid,
                proc.ppid
                    .map_or_else(|| placeholder.to_owned(), |p| p.to_string()),
            ),
            (ux.process_user, text_or(&proc.user)),
            (ux.process_state, text_or(&proc.state)),
            (
                ux.process_elapsed,
                proc.elapsed
                    .clone()
                    .unwrap_or_else(|| placeholder.to_owned()),
            ),
            (
                ux.process_rss,
                proc.rss_kib.map_or_else(
                    || placeholder.to_owned(),
                    |kib| format_bytes(kib.saturating_mul(1024)),
                ),
            ),
        ];
        let mut grid = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .gap_x(metrics.space(spacing::BASE))
            .gap_y(metrics.space(spacing::HAIRLINE))
            .text_size(metrics.caption_size())
            .debug_selector(|| "monitor.process.details".to_owned());
        for (index, (key, value)) in pairs.into_iter().enumerate() {
            grid = grid.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(key),
                    )
                    .child(
                        div()
                            .id(("monitor.process.fact", index))
                            .flex_none()
                            .max_w(metrics.scale(PROCESS_FACT_MAX_WIDTH))
                            .truncate()
                            .tooltip(components::tooltip(value.clone()))
                            .debug_selector(move || format!("monitor.process.fact.{index}"))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(value),
                    ),
            );
        }

        let command_line = proc.command_line.clone();
        let cmd_for_copy = command_line.clone();
        let pid_key = format!("monitor.pid.{session_id:?}.{pid}");
        let cmd_key = format!("monitor.cmd.{session_id:?}.{pid}");
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                self.monitor_stop(
                    components::compact_button(
                        if self.is_copied_feedback(&pid_key) {
                            ux.copied
                        } else {
                            ux.copy_pid
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .id(SharedString::from(format!(
                        "monitor.process.copy_pid.{pid}"
                    ))),
                )
                .debug_selector(|| "monitor.process.copy_pid".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(pid.to_string()));
                    view.mark_copied_feedback(pid_key.clone(), cx);
                })),
            )
            .child(
                self.monitor_stop(
                    components::compact_button(
                        if self.is_copied_feedback(&cmd_key) {
                            ux.copied
                        } else {
                            ux.copy_command
                        },
                        Variant::Ghost,
                        metrics,
                    )
                    .id(SharedString::from(format!(
                        "monitor.process.copy_cmd.{pid}"
                    ))),
                )
                .debug_selector(|| "monitor.process.copy_cmd".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd_for_copy.clone()));
                    view.mark_copied_feedback(cmd_key.clone(), cx);
                })),
            )
            .when(self.ai_enabled, |row| {
                let proc_for_ai = proc.clone();
                row.child(
                    self.monitor_stop(
                        components::icon_label_button_sized(
                            Icon::Sparkle,
                            ux.ask_ai,
                            Variant::Ghost,
                            components::ButtonSize::Compact,
                            metrics,
                        )
                        .id(SharedString::from(format!("monitor.process.ask_ai.{pid}"))),
                    )
                    .debug_selector(|| "monitor.process.ask_ai".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_ask_ai_about_process(session_id, kind, &proc_for_ai, cx);
                    })),
                )
            });

        let available = process_actions_for(kind);
        let mut menu = None;
        if let [only] = available {
            // A platform with a single action (Windows: End process) shows it directly.
            let action = *only;
            let selector = process_action_selector(action);
            let entry = proc.clone();
            let debug = selector.clone();
            let button = components::compact_button(
                process_action_label(action, ux),
                Variant::Danger,
                metrics,
            )
            .id(SharedString::from(format!("{selector}.{pid}")))
            .debug_selector(move || debug.clone());
            let button = if can_act {
                self.monitor_stop(button)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_request_process_action(session_id, &entry, action, cx);
                    }))
            } else {
                button.opacity(0.45).cursor_default()
            };
            actions = actions.child(button);
        } else {
            let trigger = monitor_dropdown_trigger(
                "monitor.process.actions",
                ux.send_signal.to_owned(),
                actions_open,
                metrics,
            );
            // The menu opens even while actions are unavailable, so the platform's signals
            // stay discoverable; its rows only act on a live session (R2).
            let trigger = self
                .monitor_stop(trigger)
                .when(!can_act, |trigger| trigger.opacity(0.6))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_toggle_dropdown(session_id, MonitorDropdown::ProcessActions, cx);
                }));
            actions = actions.child(trigger);
            if actions_open {
                let items = available
                    .iter()
                    .map(|&action| {
                        let entry = proc.clone();
                        let on_pick: MenuPick = Box::new(move |view, cx| {
                            view.monitor_request_process_action(session_id, &entry, action, cx);
                        });
                        (
                            process_action_label(action, ux),
                            process_action_selector(action),
                            false,
                            on_pick,
                        )
                    })
                    .collect();
                menu = Some(self.monitor_dropdown_menu(
                    "monitor.process.actions.menu",
                    items,
                    metrics,
                    cx,
                ));
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::TIGHT))
            .mb(metrics.space(spacing::HAIRLINE))
            .p(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .border_l_2()
            .border_color(theme::swatch(palette::ACCENT))
            .bg(theme::swatch(palette::CANVAS))
            .child(grid)
            .child(
                div()
                    .id(("monitor.process.cmdline", pid as usize))
                    .max_h(metrics.scale(COMMAND_LINE_MAX_HEIGHT))
                    .overflow_scroll()
                    .whitespace_normal()
                    .p(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(palette::SURFACE))
                    .text_size(metrics.caption_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.process.cmdline".to_owned())
                    .child(command_line),
            )
            .child(actions)
            .children(menu)
    }
}
