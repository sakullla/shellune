//! Process table, tree, selection details and per-process actions.

use super::menu::MonitorRow;
use super::*;
use gpui::MouseButton;

const COMMAND_EXTRA_WIDTH: f32 = 96.0;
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

        let mut root = table::page("monitor.processes", metrics);

        let width = self.monitor_surface_width(metrics);
        let search = self.monitor_process_filter_field.as_ref().map(|field| {
            div()
                .debug_selector(|| "monitor.processes.filter".to_owned())
                .child(field.clone())
                .into_any_element()
        });
        let problem = self
            .monitor_problem(session_id, kind, connected, metrics, cx)
            .map(|problem| table::margin(metrics).child(problem));

        let Some(st) = state else {
            return root
                .child(table::toolbar(search, Vec::new(), width, metrics))
                .children(problem)
                .child(table::margin(metrics).child(monitor_placeholders(6, metrics)));
        };

        let list_data = st.process_list();
        let total = st.processes.len();
        let shown = list_data.matched;
        let capped = list_data.before_cap > MAX_PROCESS_ROWS;
        let (running_count, zombie_count) = st.process_state_counts();
        let filtered = st.process_filter_active();
        let mut counts = Vec::new();
        if capped {
            // A selection pinned past the cap is drawn too, so it is counted too.
            let drawn = list_data.rows.len();
            counts.push(copy::fill(
                ux.process_cap,
                &[
                    ("shown", &drawn.to_string()),
                    ("total", &list_data.before_cap.to_string()),
                ],
            ));
        } else if filtered {
            counts.push(copy::fill(
                ux.process_count,
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            ));
        }
        if filtered && running_count > 0 {
            counts.push(copy::fill(
                ux.process_running_count,
                &[("count", &running_count.to_string())],
            ));
        }
        if zombie_count > 0 {
            counts.push(copy::fill(
                ux.process_zombie_count,
                &[("count", &zombie_count.to_string())],
            ));
        }

        let active_preset = st.process_filter_preset;
        let view_mode = st.process_view_mode;
        let wb = workbench_ux_for(self.workspace.locale());
        let mut preset_chips =
            monitor_choices(metrics).debug_selector(|| "monitor.processes.preset".to_owned());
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

        let mut mode_chips =
            monitor_choices(metrics).debug_selector(|| "monitor.processes.view_mode".to_owned());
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
        // The total says nothing by itself; what a filter or the cap leaves out and a
        // zombie do.
        root = root
            .child(table::toolbar(
                search,
                vec![
                    preset_chips.into_any_element(),
                    mode_chips.into_any_element(),
                ],
                width,
                metrics,
            ))
            .children(problem)
            .children(st.process_notice.as_ref().map(|(tone, msg)| {
                table::margin(metrics).child(monitor_notice_strip(*tone, msg, metrics))
            }))
            .children((!counts.is_empty()).then(|| {
                table::margin(metrics)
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
                    .child(counts.join(" · "))
            }));

        let heading =
            self.monitor_process_header(session_id, sort_key, sort_desc, columns, metrics, cx);

        let mut list = table::rows(
            "monitor.processes.list",
            st.processes_scroll.handle(fullscreen),
        );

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
                let reset = st.process_filter_active().then(|| {
                    self.monitor_stop(
                        components::compact_button(ux.process_reset, Variant::Secondary, metrics)
                            .id("monitor.processes.clear_filters"),
                    )
                    .debug_selector(|| "monitor.processes.clear_filters".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.process_filter.clear();
                        st.process_filter_preset = ProcessFilterPreset::All;
                        st.open_dropdown = None;
                        st.processes_scroll.handle(fullscreen).scroll_to_item(0);
                        view.monitor_sync_filter_fields(cx);
                        cx.notify();
                    }))
                    .into_any_element()
                });
                list = list.child(monitor_empty_table(ux.process_empty, reset, metrics));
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
            let details = selected.then(|| {
                self.monitor_process_details(
                    session_id,
                    kind,
                    proc,
                    can_act,
                    actions_open,
                    metrics,
                    cx,
                )
            });
            list = list.child(table::slot(row, details, metrics));
        }

        root.child(table::frame(metrics).child(table::card(metrics).child(heading).child(list)))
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
            let mut cell = table::cell(width, metrics)
                .when(active, |cell| {
                    cell.font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                })
                .when(width.is_none() && key.is_none(), |cell| {
                    cell.flex_basis(metrics.scale(COMMAND_EXTRA_WIDTH))
                })
                .child(format!("{label}{arrow}"));
            if right {
                cell = cell.text_right();
            }
            if width == Some(table::COL_WORD_WIDTH) {
                cell = cell.pl(metrics.space(spacing::NARROW));
            }
            // Over the figures, which stand inside their bars.
            if matches!(key, Some(ProcessSortKey::Cpu | ProcessSortKey::Mem)) {
                cell = cell.pr(metrics.space(spacing::NARROW));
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
        let share_width = columns.share_width();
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
            cells.push(column(
                None,
                ux.process_state,
                Some(table::COL_WORD_WIDTH),
                false,
            ));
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
            Some(share_width),
            true,
        ));
        cells.push(column(
            Some(ProcessSortKey::Mem),
            ux.sort_mem,
            Some(share_width),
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
        table::heading(metrics)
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
        let ancestor_only = tree_row.is_some_and(|r| !r.is_direct_match);
        let name_color = if ancestor_only {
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

        let mut row = table::row(is_selected, metrics)
            .id(SharedString::from(format!("monitor.process.{pid}")))
            .debug_selector(move || format!("monitor.process.{pid}"))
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
            .on_mouse_down(
                MouseButton::Right,
                self.monitor_row_menu_listener(session_id, MonitorRow::Process(pid), cx),
            )
            .child(table::figure(Some(pid.to_string()), COL_PID_WIDTH, metrics))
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
            row = row.child(table::text(&proc.user, Some(COL_USER_WIDTH), metrics));
        }
        if wide {
            row = row
                .child(process_state(&proc.state, ux, metrics))
                .child(table::figure(
                    proc.elapsed.clone(),
                    COL_ELAPSED_WIDTH,
                    metrics,
                ));
        }
        let share_width = columns.share_width();
        row = row
            .child(table::share(
                proc.cpu_percent,
                palette::CHART_CPU,
                share_width,
                metrics,
            ))
            .child(table::share(
                proc.mem_percent,
                palette::CHART_MEMORY,
                share_width,
                metrics,
            ));
        if columns != ProcessColumns::Narrow {
            let rss = proc
                .rss_kib
                .map(|kib| format_bytes(kib.saturating_mul(1024)));
            row = row.child(table::figure(rss, COL_RSS_WIDTH, metrics));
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
        let placeholder = table::MISSING;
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
        let facts = table::facts("monitor.process.fact", pairs, metrics)
            .debug_selector(|| "monitor.process.details".to_owned());

        let command_line = proc.command_line.clone();
        let cmd_for_copy = command_line.clone();
        let pid_key = format!("monitor.pid.{session_id:?}.{pid}");
        let cmd_key = format!("monitor.cmd.{session_id:?}.{pid}");
        let copy_pid = self
            .monitor_stop(
                components::compact_button(
                    if self.is_copied_feedback(&pid_key) {
                        ux.copied
                    } else {
                        ux.copy_pid
                    },
                    Variant::Soft,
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
            }));
        let copy_command = self
            .monitor_stop(
                components::compact_button(
                    if self.is_copied_feedback(&cmd_key) {
                        ux.copied
                    } else {
                        ux.copy_command
                    },
                    Variant::Soft,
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
            }));
        let mut ordinary = vec![copy_pid.into_any_element(), copy_command.into_any_element()];
        if self.ai_enabled {
            let proc_for_ai = proc.clone();
            ordinary.push(
                self.monitor_stop(
                    components::icon_label_button_sized(
                        Icon::Sparkle,
                        ux.ask_ai,
                        Variant::Soft,
                        components::ButtonSize::Compact,
                        metrics,
                    )
                    .id(SharedString::from(format!("monitor.process.ask_ai.{pid}"))),
                )
                .debug_selector(|| "monitor.process.ask_ai".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_ask_ai_about_process(session_id, kind, &proc_for_ai, cx);
                }))
                .into_any_element(),
            );
        }

        let available = process_actions_for(kind);
        let mut menu = None;
        let dangerous = if let [only] = available {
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
            button.into_any_element()
        } else {
            let trigger = monitor_dropdown_trigger(
                "monitor.process.actions",
                ux.send_signal.to_owned(),
                actions_open,
                metrics,
            )
            .bg(theme::swatch(palette::DANGER_TINT))
            .text_color(theme::swatch(palette::DANGER));
            // The menu opens even while actions are unavailable, so the platform's signals
            // stay discoverable; its rows only act on a live session (R2).
            let trigger = self
                .monitor_stop(trigger)
                .when(!can_act, |trigger| trigger.opacity(0.6))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_toggle_dropdown(session_id, MonitorDropdown::ProcessActions, cx);
                }));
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
            trigger.into_any_element()
        };

        table::details(metrics)
            .child(facts)
            .child(
                div()
                    .id(("monitor.process.cmdline", pid as usize))
                    .max_h(metrics.scale(COMMAND_LINE_MAX_HEIGHT))
                    .overflow_scroll()
                    .whitespace_normal()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.process.cmdline".to_owned())
                    .child(command_line),
            )
            .child(table::commands(ordinary, vec![dangerous], metrics))
            .children(menu)
    }
}

/// The state of a process in a word: the first letter `ps` gives, whatever follows it.
fn process_state(state: &str, ux: &MonitorUxStrings, metrics: Metrics) -> Div {
    let (word, tone) = match state.trim().chars().next() {
        Some('R') => (ux.process_filter_running, Tone::Positive),
        Some('S') => (ux.state_sleeping, Tone::Neutral),
        Some('I') => (ux.state_idle, Tone::Neutral),
        Some('D' | 'U') => (ux.state_io_wait, Tone::Warning),
        Some('T' | 't') => (ux.state_stopped, Tone::Warning),
        Some('Z') => (ux.state_zombie, Tone::Danger),
        _ => return table::text(state, Some(table::COL_WORD_WIDTH), metrics),
    };
    table::state(word, tone, metrics)
}
