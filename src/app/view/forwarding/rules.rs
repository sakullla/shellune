//! Project saved tunnels into the current host, state and text filters.
use super::*;
use std::collections::HashSet;

const RULE_HEIGHT: f32 = 81.0;
const FALLBACK_HEIGHT: f32 = 330.0;
const INLINE_HOSTS: usize = 3;

#[derive(Default)]
pub(in crate::app::view) struct Rules {
    pub(in crate::app::view) query: String,
    scroll: UniformListScrollHandle,
    cursor: Option<ForwardId>,
}

impl Rules {
    pub(super) fn leave_list(&mut self) {
        self.cursor = None;
    }

    pub(in crate::app::view) fn reset(&mut self) {
        self.cursor = None;
        self.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
    }
}

#[derive(Clone, Copy)]
struct Visible {
    position: usize,
    id: ForwardId,
}

#[derive(Default)]
struct Matches {
    rows: Vec<Visible>,
    counts: [usize; ForwardStatusFilter::ALL.len()],
    hosts: Vec<HostId>,
}

impl ShelluneView {
    fn matching_forwards(&self) -> Matches {
        let mut result = Matches::default();
        let mut seen = HashSet::new();
        let terms: Vec<_> = self.forward_rules.query.split_whitespace().collect();
        let active = self.forwards.status_filter();
        for (position, rule) in self.forwards.book().rules().iter().enumerate() {
            if seen.insert(rule.host()) {
                result.hosts.push(rule.host());
            }
            if let ForwardScope::Host(id) = self.forwards.scope()
                && id != rule.host()
            {
                continue;
            }
            let phase = self.forwards.phase_for(rule.id());
            if !terms.is_empty() {
                let host = self.book.host(rule.host());
                let target = rule
                    .target()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "SOCKS".into());
                let text = format!(
                    "{}\n{}\n{}\n{}\n{}\n{}\n{}",
                    rule.label().unwrap_or(""),
                    host.map(HostConfig::name).unwrap_or(""),
                    host.map(ssh_address).unwrap_or_default(),
                    displayed_listen(rule, phase),
                    target,
                    kind_label(rule.kind(), self.strings()),
                    rule.kind().label()
                )
                .to_lowercase();
                if !terms.iter().all(|term| text.contains(term)) {
                    continue;
                }
            }
            for (i, filter) in ForwardStatusFilter::ALL.into_iter().enumerate() {
                if filter.matches(phase) {
                    result.counts[i] += 1;
                }
            }
            if active.matches(phase) {
                result.rows.push(Visible {
                    position,
                    id: rule.id(),
                });
            }
        }
        result
    }

    #[cfg(test)]
    pub fn forward_visible_count_for_test(&self, _: &App) -> usize {
        self.matching_forwards().rows.len()
    }

    pub(in crate::app::view) fn forward_list_active(&self) -> bool {
        !self.forwards.book().rules().is_empty()
            && self.forwards.editor().is_none()
            && self.forward_host_picker.is_none()
            && self.pending_exposure.is_none()
            && self.forward_confirm.is_none()
            && self.forward_stop_all_confirm.is_none()
    }

    fn rule_list(&self, rows: Vec<Visible>, cx: &mut Context<Self>) -> gpui::Div {
        let weak = cx.entity().downgrade();
        let scroll = self.forward_rules.scroll.clone();
        let items = gpui::uniform_list("forwards.rules", rows.len(), move |range, _, app| {
            weak.update(app, |view, cx| {
                range
                    .filter_map(|i| {
                        let saved = rows.get(i)?;
                        let rule = view
                            .forwards
                            .book()
                            .rules()
                            .get(saved.position)
                            .filter(|r| r.id() == saved.id)?;
                        Some(view.rule_row(i, rule, cx))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .track_scroll(scroll.clone())
        .size_full();
        let drawer = self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Forwards);
        div()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(drawer, |el| el.flex_1())
            .when(!drawer, |el| el.h(self.metrics().scale(FALLBACK_HEIGHT)))
            .debug_selector(|| "forwards.list".to_owned())
            .child(items)
            .child(crate::app::scrollbar::for_list(
                "forwards.list.scrollbar",
                &scroll,
            ))
    }

    /// The port-forwarding dialog's content: the form when one is open, the
    /// search/filter bar, batch controls, and one card per saved tunnel (with
    /// stop/delete/exposure confirmation rendered directly beneath its target row).
    pub(in crate::app::view) fn forward_rows(
        &self,
        list: gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let mut list = list;
        if let Some(error) = self.forwards.load_error() {
            list = list.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "forwards.load".to_owned())
                    .child(SharedString::from(error.to_owned())),
            );
        }
        // A file that could not be read holds saving back; the list offers to read
        // it again (R7).
        if let Some(banner) = self.data_guard_banner("forwards.guard", cx) {
            list = list.child(banner);
        }
        if let Some(error) = self.forwards.action_error() {
            list = list.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "forwards.action_error".to_owned())
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(error.to_owned())),
                    )
                    .child(
                        components::icon_button("×", metrics)
                            .id("forwards.action_error.dismiss")
                            .debug_selector(|| "forwards.action_error.dismiss".to_owned())
                            .on_click(cx.listener(|view, _event, _window, cx| {
                                view.forwards.clear_action_error();
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(editor) = self.forwards.editor().cloned() {
            return list.child(self.forward_form(&editor, cx));
        }

        let all_saved = self.forwards.book().rules();
        let no_hosts = self.book.hosts().is_empty();
        if all_saved.is_empty() && self.pending_exposure.is_none() {
            let action = if no_hosts {
                self.icon_text_button(
                    "forwards.add_host".into(),
                    Icon::Plus,
                    if self.workspace.locale() == copy::Locale::Chinese {
                        "新建 SSH 主机"
                    } else {
                        "Add SSH host"
                    },
                    Variant::Primary,
                    cx,
                    |view, cx| view.open_create_host(cx),
                )
            } else {
                self.icon_text_button(
                    "forwards.new".into(),
                    Icon::Plus,
                    ux.fwd_new,
                    Variant::Primary,
                    cx,
                    |view, cx| view.open_forward_editor(cx),
                )
            }
            .h(metrics.control_height());
            return list.child(
                components::empty_state(
                    Icon::Forward,
                    ux.fwd_empty_title,
                    Some(SharedString::from(if no_hosts {
                        ux.fwd_no_hosts
                    } else {
                        ux.fwd_empty_body
                    })),
                    Some(action.into_any_element()),
                    metrics,
                )
                .debug_selector(|| "forwards.empty".to_owned()),
            );
        }

        let matches = self.matching_forwards();
        let rows = matches.rows;
        let rule_hosts = matches.hosts;
        if self.forward_host_picker.is_some() {
            let selected = match self.forwards.scope() {
                ForwardScope::Host(id) => Some(id),
                ForwardScope::All => None,
            };
            return list
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .child(components::form_label(ux.fwd_filter_all_hosts, metrics))
                        .child(
                            components::compact_button(ux.fwd_cancel, Variant::Secondary, metrics)
                                .id("forwards.host_filter.cancel")
                                .debug_selector(|| "forwards.host_filter.cancel".to_owned())
                                .on_click(cx.listener(|v, _, window, cx| {
                                    v.close_forward_host_picker(window, cx)
                                })),
                        ),
                )
                .children(self.forward_host_picker_card(selected, cx));
        }
        if let Some(review) = self.pending_exposure.as_ref() {
            let rule = review.rule();
            let index = rows
                .iter()
                .position(|row| row.id == rule.id())
                .unwrap_or_default();
            return list
                .child(self.rule_row(index, rule, cx))
                .child(self.exposure_question(review, cx));
        }
        if let Some(request) = self.forward_confirm.as_ref() {
            let rule = &request.rule;
            let index = rows
                .iter()
                .position(|row| row.id == rule.id())
                .unwrap_or_default();
            return list
                .child(self.rule_row(index, rule, cx))
                .child(self.forward_question(rule.id(), request.action, cx));
        }

        if let Some(request) = self.forward_stop_all_confirm.as_ref() {
            let confirm_host = request.host;
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            let host_label = self
                .book
                .host(confirm_host)
                .map_or_else(|| "?".to_owned(), |host| self.saved_ssh_name(host));
            return list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::TIGHT))
                    .p(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(theme::swatch(palette::DANGER))
                    .bg(theme::swatch(palette::DANGER_TINT))
                    .debug_selector(|| "forwards.stop_all.confirm".to_owned())
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(copy::fill(
                                wb.fwd_stop_all_confirm_title,
                                &[
                                    ("host", &host_label),
                                    ("count", &request.count().to_string()),
                                ],
                            ))),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(wb.fwd_stop_all_confirm_body),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                components::compact_button(
                                    ux.fwd_cancel,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id("forwards.stop_all.no")
                                .debug_selector(|| "forwards.stop_all.no".to_owned())
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.forward_stop_all_confirm = None;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                components::compact_button(
                                    ux.fwd_stop_all,
                                    Variant::Danger,
                                    metrics,
                                )
                                .id("forwards.stop_all.yes")
                                .debug_selector(|| "forwards.stop_all.yes".to_owned())
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.stop_host_forwards(confirm_host, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }

        // Top toolbar: search input + New tunnel button.
        let mut toolbar = div()
            .flex_none()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(FORWARD_SEARCH_MIN_WIDTH))
                    .debug_selector(|| "forwards.search".to_owned())
                    .child(self.forward_search.clone()),
            );
        let dropped_count = self.forwards.dropped_rules().len();
        if dropped_count > 0
            && self.forward_rules.query.is_empty()
            && self.forwards.scope() == ForwardScope::All
        {
            toolbar = toolbar.child(
                self.icon_text_button(
                    SharedString::from("forwards.restart_dropped"),
                    Icon::Refresh,
                    copy::fill(
                        ux.fwd_restart_dropped,
                        &[("count", &dropped_count.to_string())],
                    ),
                    Variant::Secondary,
                    cx,
                    |view, cx| view.restart_dropped_forwards(cx),
                )
                .h(metrics.control_height()),
            );
        }
        if !no_hosts {
            toolbar = toolbar.child(
                self.icon_text_button(
                    SharedString::from("forwards.new"),
                    Icon::Plus,
                    ux.fwd_new,
                    Variant::Primary,
                    cx,
                    |view, cx| view.open_forward_editor(cx),
                )
                .h(metrics.control_height()),
            );
        }
        list = list.child(toolbar);

        // Status filter segments + host filter chips + per-host Start all / Stop all.
        let active_status = self.forwards.status_filter();
        let mut status_bar =
            components::segmented(metrics).debug_selector(|| "forwards.filters.status".to_owned());
        for (filter, count) in ForwardStatusFilter::ALL.into_iter().zip(matches.counts) {
            let (selector, label) = match filter {
                ForwardStatusFilter::All => ("forwards.filter.all", ux.fwd_filter_all),
                ForwardStatusFilter::Active => ("forwards.filter.active", ux.fwd_filter_active),
                ForwardStatusFilter::Inactive => {
                    ("forwards.filter.inactive", ux.fwd_filter_inactive)
                }
                ForwardStatusFilter::Failed => ("forwards.filter.failed", ux.fwd_filter_failed),
            };
            let selected = active_status == filter;
            status_bar = status_bar.child(
                components::segment(format!("{label} {count}"), selected, metrics)
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.forwards.set_status_filter(filter);
                        view.forward_rules.reset();
                        cx.notify();
                    })),
            );
        }

        let target_batch_host = match self.forwards.scope() {
            ForwardScope::Host(id) => Some(id),
            ForwardScope::All if rule_hosts.len() == 1 => rule_hosts.first().copied(),
            ForwardScope::All => None,
        };

        let mut filters_left = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(metrics.scale(spacing::TIGHT))
            .child(status_bar);

        // Host scope chips when rules span multiple hosts (or when scoped to one host).
        if rule_hosts.len() > 1 || matches!(self.forwards.scope(), ForwardScope::Host(_)) {
            let mut host_bar = components::segmented(metrics)
                .flex_wrap()
                .debug_selector(|| "forwards.filters.host".to_owned());
            let all_selected = self.forwards.scope() == ForwardScope::All;
            host_bar = host_bar.child(
                components::segment(ux.fwd_filter_all_hosts, all_selected, metrics)
                    .id("forwards.host_filter.all")
                    .debug_selector(|| "forwards.host_filter.all".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.forwards.set_scope(ForwardScope::All);
                        view.forward_rules.reset();
                        cx.notify();
                    })),
            );
            if rule_hosts.len() > INLINE_HOSTS {
                let title = match self.forwards.scope() {
                    ForwardScope::Host(id) => self
                        .book
                        .host(id)
                        .map(|host| self.saved_ssh_name(host))
                        .unwrap_or_else(|| "—".into()),
                    ForwardScope::All => {
                        if self.workspace.locale() == copy::Locale::Chinese {
                            format!("选择主机 ({})", rule_hosts.len())
                        } else {
                            format!("Choose host ({})", rule_hosts.len())
                        }
                    }
                };
                host_bar = host_bar.child(
                    components::segment(title, !all_selected, metrics)
                        .id("forwards.host_filter.choose")
                        .debug_selector(|| "forwards.host_filter.choose".to_owned())
                        .max_w(metrics.scale(FORWARD_HOST_NAME_MAX))
                        .overflow_hidden()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.toggle_forward_host_picker(window, cx)
                        })),
                );
            } else {
                for (h_index, host_id) in rule_hosts.iter().copied().enumerate() {
                    let name = self
                        .book
                        .host(host_id)
                        .map_or_else(|| "?".to_owned(), |host| self.saved_ssh_name(host));
                    let selected = self.forwards.scope() == ForwardScope::Host(host_id);
                    host_bar = host_bar.child(
                        components::segment(name, selected, metrics)
                            .id(SharedString::from(format!(
                                "forwards.host_filter.{h_index}"
                            )))
                            .debug_selector(move || format!("forwards.host_filter.{h_index}"))
                            .on_click(cx.listener(move |view, _event, _window, cx| {
                                view.forwards.set_scope(ForwardScope::Host(host_id));
                                view.forward_rules.reset();
                                cx.notify();
                            })),
                    );
                }
            }
            filters_left = filters_left.child(host_bar);
        }

        let mut filter_row = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(metrics.scale(spacing::TIGHT))
            .child(filters_left);

        if let Some(host_id) = target_batch_host
            && self.forward_rules.query.is_empty()
            && active_status == ForwardStatusFilter::All
        {
            let has_startable = !self.forwards.startable_ids_for_host(host_id).is_empty();
            let has_active = !self.forwards.active_ids_for_host(host_id).is_empty();
            if has_startable || has_active {
                let mut batch_actions = div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HALF));
                if has_startable {
                    batch_actions = batch_actions.child(
                        self.icon_text_button(
                            SharedString::from("forwards.host.start_all"),
                            Icon::Play,
                            ux.fwd_start_all,
                            Variant::Secondary,
                            cx,
                            move |view, cx| view.start_host_forwards(host_id, cx),
                        )
                        .h(metrics.compact_control_height()),
                    );
                }
                if has_active {
                    batch_actions = batch_actions.child(
                        self.icon_text_button(
                            SharedString::from("forwards.host.stop_all"),
                            Icon::Stop,
                            ux.fwd_stop_all,
                            Variant::Ghost,
                            cx,
                            move |view, cx| view.ask_stop_host_forwards(host_id, cx),
                        )
                        .h(metrics.compact_control_height()),
                    );
                }
                filter_row = filter_row.child(batch_actions);
            }
        }
        list = list.child(filter_row);
        if rows.is_empty() {
            let clear_action = Some(
                self.text_button(
                    SharedString::from("forwards.clear_filters"),
                    ux.fwd_clear_filters,
                    Variant::Secondary,
                    cx,
                    |view, cx| {
                        view.forward_search
                            .update(cx, |field, cx| field.set_text("", cx));
                        view.forwards.set_status_filter(ForwardStatusFilter::All);
                        view.forwards.set_scope(ForwardScope::All);
                        view.forward_rules.reset();
                        cx.notify();
                    },
                )
                .h(metrics.control_height())
                .into_any_element(),
            );
            return list.child(
                components::empty_state(
                    Icon::Search,
                    ux.fwd_filtered_empty_title,
                    Some(SharedString::from(ux.fwd_filtered_empty_body)),
                    clear_action,
                    metrics,
                )
                .debug_selector(|| "forwards.filtered_empty".to_owned()),
            );
        }

        list.child(self.rule_list(rows, cx))
    }
    fn rule_row(&self, index: usize, rule: &ForwardRule, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let row = self.forwards.row(rule);
        let id = row.rule.id();
        let host_name = self
            .book
            .host(row.rule.host())
            .map_or_else(|| "?".to_owned(), |host| self.saved_ssh_name(host));
        let kind = kind_label(row.rule.kind(), strings);
        let listen = displayed_listen(&row.rule, &row.phase);
        let target = row
            .rule
            .target()
            .map(ToString::to_string)
            .unwrap_or_else(|| "SOCKS".to_owned());
        let (status, tone, detail) = phase_text(&row.phase, row.attempt.as_ref(), strings);
        let active = row.phase.is_active();
        let listening = matches!(row.phase, ForwardPhase::Listening { .. });
        let fault = self.book.host(row.rule.host()).is_none().then(|| {
            copy::fill(
                ux.fwd_missing_host,
                &[
                    ("rule", &id.to_string()),
                    ("host", &row.rule.host().to_string()),
                ],
            )
        });
        let icon_tone = if fault.is_some() {
            Tone::Danger
        } else {
            match row.phase {
                ForwardPhase::Listening { .. } => Tone::Positive,
                ForwardPhase::Starting { .. } => Tone::Warning,
                ForwardPhase::Failed { .. } => Tone::Danger,
                ForwardPhase::Saved => Tone::Accent,
                ForwardPhase::Stopped => Tone::Neutral,
            }
        };
        // Which side each endpoint is on is part of what a tunnel is: a local
        // forward listens here and reaches through the server, a remote one is the
        // other way round. Naming the sides makes the same "8080 -> 5432" text mean
        // the right thing in both rows (R6).
        let mapping = match row.rule.kind() {
            ForwardKind::Local => format!(
                "{} {listen}  \u{2192}  {} {target}",
                ux.fwd_here, ux.fwd_there
            ),
            ForwardKind::Remote => format!(
                "{} {listen}  \u{2192}  {} {target}",
                ux.fwd_there, ux.fwd_here
            ),
            ForwardKind::Dynamic => format!("{} {listen} · SOCKS", ux.fwd_here),
        };
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let auto_start = row.rule.auto_start();
        let stats_text = listening.then(|| {
            let stats = row.stats.unwrap_or_default();
            let conns = copy::fill(
                ops.forward_stats_conns,
                &[("count", &stats.active_connections.to_string())],
            );
            let tx = format_forward_bytes(stats.tx_bytes);
            let rx = format_forward_bytes(stats.rx_bytes);
            let traffic = copy::fill(ops.forward_stats_traffic, &[("tx", &tx), ("rx", &rx)]);
            format!("{conns} · {traffic}")
        });
        let summary = format!("{kind} · {host_name}");
        let title = row.rule.label().unwrap_or(&summary).to_owned();
        let title_row = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(row.rule.label().is_some(), |el| {
                        el.debug_selector(move || format!("forwards.label.{index}"))
                    })
                    .child(SharedString::from(title)),
            )
            .when(row.rule.label().is_some(), |el| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .text_size(metrics.caption_size())
                        .child(SharedString::from(summary)),
                )
            })
            .child(
                components::chip(status, tone, metrics).when(listening, move |chip| {
                    chip.debug_selector(move || format!("forwards.listening.{index}"))
                }),
            )
            .when(auto_start, |el| {
                el.child(
                    components::chip(ops.forward_auto_start_badge, Tone::Accent, metrics)
                        .debug_selector(move || format!("forwards.auto_start_badge.{index}")),
                )
            });
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let (bound_host, bound_port) = match &row.phase {
            ForwardPhase::Listening { host, port, .. } => (host.as_str(), *port),
            _ => (row.rule.listen().host(), row.rule.listen().port().get()),
        };
        let local_browser_url = if row.rule.kind() == ForwardKind::Local && listening {
            crate::app::path_open::local_forward_browser_url(bound_host, bound_port)
        } else {
            None
        };
        let ssh_l_cmd = if row.rule.kind() == ForwardKind::Local && listening {
            ssh_local_forward_command(
                &row.rule,
                self.book.host(row.rule.host()),
                bound_host,
                bound_port,
            )
        } else {
            None
        };
        let mut row_actions = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .child(
                self.icon_text_button(
                    SharedString::from(format!("forwards.start.{index}")),
                    if active { Icon::Stop } else { Icon::Play },
                    if active {
                        strings.forward_stop
                    } else {
                        strings.forward_start
                    },
                    Variant::Secondary,
                    cx,
                    move |view, cx| {
                        if view.forwards.phase_for(id).is_active() != active {
                            return;
                        }
                        if active {
                            view.stop_forward(id, cx);
                        } else {
                            view.start_forward(id, cx);
                        }
                    },
                )
                .mr(metrics.space(spacing::HAIRLINE)),
            );
        if let Some(url) = local_browser_url {
            row_actions = row_actions.child(self.row_icon_button(
                SharedString::from(format!("forwards.open_browser.{index}")),
                Icon::Globe,
                wb.fwd_open_browser,
                false,
                cx,
                move |view, cx| view.open_local_forward_in_browser(&url, cx),
            ));
        }
        if let Some(cmd) = ssh_l_cmd {
            row_actions = row_actions.child(self.row_icon_button(
                SharedString::from(format!("forwards.copy_ssh.{index}")),
                Icon::Terminal,
                wb.fwd_copy_ssh_l,
                false,
                cx,
                move |view, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd.clone()));
                    let wb = copy::workbench_ux::workbench_ux_for(view.workspace.locale());
                    view.toast(Tone::Positive, wb.fwd_copied_ssh_l.to_owned(), None, cx);
                },
            ));
        }
        row_actions = row_actions
            .child(self.row_icon_button(
                SharedString::from(format!("forwards.edit.{index}")),
                Icon::Pencil,
                strings.forward_edit,
                false,
                cx,
                move |view, cx| view.edit_forward(id, cx),
            ))
            .child(self.row_icon_button(
                SharedString::from(format!("forwards.copy.{index}")),
                Icon::Copy,
                ux.fwd_more,
                false,
                cx,
                move |view, cx| view.copy_forward(id, cx),
            ))
            .child(self.row_icon_button(
                SharedString::from(format!("forwards.delete.{index}")),
                Icon::Trash,
                strings.forward_delete,
                true,
                cx,
                move |view, cx| view.ask_forward(id, ForwardConfirm::Delete, cx),
            ));

        let selected = self.forward_rules.cursor == Some(id);
        let hint = if self.workspace.locale() == copy::Locale::Chinese {
            "复制监听地址"
        } else {
            "Copy listening address"
        };
        let reason = fault.as_ref().or(detail.as_ref());
        let description = if let Some(reason) = reason {
            format!("{mapping}\n{reason}")
        } else {
            mapping.clone()
        };
        div()
            .flex()
            .items_center()
            .min_w_0()
            .w_full()
            .h(metrics.scale(RULE_HEIGHT))
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_medium())
            .border_1()
            .border_color(if selected {
                theme::swatch(palette::FOCUS_RING)
            } else {
                theme::clear()
            })
            .when(selected, |el| el.bg(theme::swatch(palette::ACCENT_TINT)))
            .debug_selector(move || format!("forwards.row.{index}"))
            .child(components::leading_icon(Icon::Forward, icon_tone, metrics))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(title_row)
                    .child(
                        div()
                            .id(SharedString::from(format!("forwards.mapping.{id}")))
                            .debug_selector(move || format!("forwards.mapping.{index}"))
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(metrics.space(spacing::NARROW))
                            .cursor_pointer()
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .hover(|s| s.text_color(theme::swatch(palette::ACCENT)))
                            .tooltip(components::tooltip(format!("{hint}\n{description}")))
                            .child(
                                div()
                                    .truncate()
                                    .min_w_0()
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_size(metrics.label_size())
                                    .child(SharedString::from(mapping)),
                            )
                            .child(icons::icon(
                                Icon::Copy,
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            ))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.copy_forward_address(id, cx);
                            })),
                    )
                    .when_some(reason, |el, text| {
                        el.child(
                            div()
                                .truncate()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(Tone::Danger.text())
                                .when(fault.is_some(), |d| {
                                    d.debug_selector(move || format!("forwards.fault.{index}"))
                                })
                                .child(SharedString::from(text.clone())),
                        )
                    })
                    .when(reason.is_none(), |el| {
                        el.children(stats_text.map(|stats| {
                            div()
                                .truncate()
                                .min_w_0()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(move || format!("forwards.stats.{index}"))
                                .child(SharedString::from(stats))
                        }))
                    }),
            )
            .when(
                self.forward_confirm.is_none() && self.pending_exposure.is_none(),
                |el| el.child(row_actions),
            )
    }
}

impl ShelluneView {
    fn copy_forward_address(&mut self, id: ForwardId, cx: &mut Context<Self>) {
        let Some(rule) = self.forwards.book().rule(id) else {
            return;
        };
        let address = displayed_listen(rule, self.forwards.phase_for(id));
        cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
        self.toast(Tone::Positive, copy::ux().toast_copied, Some(address), cx);
    }

    pub(in crate::app::view) fn forward_rules_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.forward_list_active() || self.forward_search.read(cx).is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let search = self.forward_search.read(cx).focus_handle();
        let typing = search.is_focused(window);
        if mods.alt || mods.shift {
            return;
        }
        if mods.platform || mods.control {
            if key == "f" {
                window.focus(search);
                cx.stop_propagation();
            } else if key == "c"
                && !typing
                && let Some(id) = self.forward_rules.cursor
                && self.matching_forwards().rows.iter().any(|row| row.id == id)
            {
                self.copy_forward_address(id, cx);
                cx.stop_propagation();
            }
            return;
        }
        if !matches!(
            key,
            "home" | "end" | "pageup" | "pagedown" | "up" | "down" | "enter" | "delete" | "tab"
        ) {
            return;
        }
        if typing && !matches!(key, "up" | "down" | "enter" | "tab") {
            return;
        }
        if key == "tab" && !typing {
            window.focus(search);
            cx.stop_propagation();
            return;
        }
        let rows = self.matching_forwards().rows;
        if rows.is_empty() {
            return;
        }
        let current = self
            .forward_rules
            .cursor
            .and_then(|id| rows.iter().position(|row| row.id == id));
        let n = current.unwrap_or(0);
        let last = rows.len() - 1;
        let page = (self
            .forward_rules
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height
            / self.metrics().scale(RULE_HEIGHT))
        .floor()
        .max(1.0) as usize;
        cx.stop_propagation();
        let next = match key {
            "home" => 0,
            "end" => last,
            "pageup" => n.saturating_sub(page),
            "pagedown" => n.saturating_add(page).min(last),
            "up" => n.saturating_sub(1),
            "down" if current.is_some() && !typing => (n + 1).min(last),
            "enter" | "delete" if current.is_some() && !typing => {
                if !event.is_held {
                    if key == "enter" {
                        self.edit_forward(rows[n].id, cx);
                    } else {
                        self.ask_forward(rows[n].id, ForwardConfirm::Delete, cx);
                    }
                }
                return;
            }
            _ => n,
        };
        window.focus(&self.bottom_drawer_focus);
        self.forward_rules.cursor = Some(rows[next].id);
        self.forward_rules
            .scroll
            .scroll_to_item(next, ScrollStrategy::Center);
        cx.notify();
    }
}
