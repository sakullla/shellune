//! Project saved tunnels into the current host, state and text filters.
use super::*;
use crate::app::view::drawer::{
    DETAILS_SHARE, RowTarget, drawer_details, drawer_row_height, drawer_toolbar,
};
use crate::app::view::shell::PickerItem;
use crate::app::workbench::BottomDrawerTab;
use std::collections::HashSet;

/// A list narrower than this names its tunnels and leaves the route to the details,
/// before zoom.
const ROOMY_LIST_WIDTH: f32 = 560.0;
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

/// One choice of the filter menu.
#[derive(Clone, Copy)]
enum Narrow {
    Status(ForwardStatusFilter),
    AllHosts,
    Host(HostId),
    /// Too many hosts for a menu: the searchable list of them.
    ChooseHost,
}

/// A command of a tunnel's menu.
#[derive(Clone)]
enum RuleCommand {
    Toggle(bool),
    OpenBrowser(String),
    CopySsh(String),
    CopyAddress,
    Edit,
    Duplicate,
    Delete,
}

fn status_label(filter: ForwardStatusFilter) -> (&'static str, &'static str) {
    let ux = copy::ux();
    match filter {
        ForwardStatusFilter::All => ("forwards.filter.all", ux.fwd_filter_all),
        ForwardStatusFilter::Active => ("forwards.filter.active", ux.fwd_filter_active),
        ForwardStatusFilter::Inactive => ("forwards.filter.inactive", ux.fwd_filter_inactive),
        ForwardStatusFilter::Failed => ("forwards.filter.failed", ux.fwd_filter_failed),
    }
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

        list = list.child(self.forward_toolbar(&matches.counts, &rule_hosts, cx));
        if rows.is_empty() {
            let clear_action = Some(
                self.text_button(
                    SharedString::from("forwards.clear_filters"),
                    ux.fwd_clear_filters,
                    Variant::Secondary,
                    cx,
                    |view, cx| view.reset_forward_filters(cx),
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

        let chosen = self
            .forward_rules
            .cursor
            .filter(|id| rows.iter().any(|row| row.id == *id))
            .and_then(|id| self.forwards.book().rule(id));
        list.child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(self.rule_list(rows, cx))
                .children(chosen.map(|rule| self.rule_details(rule, cx))),
        )
        .children(self.forward_menu(cx))
    }

    fn reset_forward_filters(&mut self, cx: &mut Context<Self>) {
        self.forward_search
            .update(cx, |field, cx| field.set_text("", cx));
        self.forwards.set_status_filter(ForwardStatusFilter::All);
        self.forwards.set_scope(ForwardScope::All);
        self.forward_rules.reset();
        cx.notify();
    }

    fn narrow_forwards(&mut self, to: Narrow, window: &mut Window, cx: &mut Context<Self>) {
        match to {
            Narrow::Status(filter) => self.forwards.set_status_filter(filter),
            Narrow::AllHosts => self.forwards.set_scope(ForwardScope::All),
            Narrow::Host(id) => self.forwards.set_scope(ForwardScope::Host(id)),
            Narrow::ChooseHost => {
                self.toggle_forward_host_picker(window, cx);
                return;
            }
        }
        self.forward_rules.reset();
        window.focus(self.forward_search.read(cx).focus_handle());
        cx.notify();
    }

    fn forward_host_name(&self, id: HostId) -> String {
        self.book
            .host(id)
            .map_or_else(|| "?".to_owned(), |host| self.saved_ssh_name(host))
    }

    /// The search, what the list is narrowed to, and the way to a new tunnel. Starting or
    /// stopping a whole host is in the "⋯"; tunnels that dropped say so beside it.
    fn forward_toolbar(
        &self,
        counts: &[usize; ForwardStatusFilter::ALL.len()],
        hosts: &[HostId],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let words = copy::drawer_ux::drawer_ux_for(self.workspace.locale());
        let ring = &self.drawer_tools.ring;
        ring.begin();
        ring.field("list", self.bottom_drawer_focus.clone());
        ring.field(
            "forwards.search",
            self.forward_search.read(cx).focus_handle().clone(),
        );
        let search = div()
            .debug_selector(|| "forwards.search".to_owned())
            .child(self.forward_search.clone());
        let mut bar = drawer_toolbar(search, metrics);

        let status = self.forwards.status_filter();
        let scope = self.forwards.scope();
        if status != ForwardStatusFilter::All {
            bar = bar.child(self.drawer_filter_chip(
                ring,
                "forwards.filter.clear",
                status_label(status).1,
                cx,
                |view, window, cx| {
                    view.narrow_forwards(Narrow::Status(ForwardStatusFilter::All), window, cx);
                },
            ));
        }
        if let ForwardScope::Host(id) = scope {
            bar = bar.child(self.drawer_filter_chip(
                ring,
                "forwards.host_filter.clear",
                &self.forward_host_name(id),
                cx,
                |view, window, cx| view.narrow_forwards(Narrow::AllHosts, window, cx),
            ));
        }

        let several = hosts.len() > 1 || matches!(scope, ForwardScope::Host(_));
        let mut choices = Vec::new();
        let mut items = Vec::new();
        for (filter, count) in ForwardStatusFilter::ALL.into_iter().zip(*counts) {
            if filter != ForwardStatusFilter::All && filter != status && count == 0 {
                continue;
            }
            let (selector, label) = status_label(filter);
            let item = PickerItem::new(selector, label)
                .detail(count.to_string())
                .chosen(filter == status);
            items.push(if several {
                item.group(words.filter_status)
            } else {
                item
            });
            choices.push(Narrow::Status(filter));
        }
        if several {
            let mut host = |item: PickerItem, to: Narrow| {
                items.push(item.group(words.filter_host));
                choices.push(to);
            };
            host(
                PickerItem::new("forwards.host_filter.all", ux.fwd_filter_all_hosts)
                    .chosen(scope == ForwardScope::All),
                Narrow::AllHosts,
            );
            if hosts.len() > INLINE_HOSTS {
                let label = copy::fill(
                    words.filter_choose_host,
                    &[("count", &hosts.len().to_string())],
                );
                host(
                    PickerItem::new("forwards.host_filter.choose", label)
                        .chosen(scope != ForwardScope::All),
                    Narrow::ChooseHost,
                );
            } else {
                for (index, id) in hosts.iter().copied().enumerate() {
                    host(
                        PickerItem::new(
                            format!("forwards.host_filter.{index}"),
                            self.forward_host_name(id),
                        )
                        .chosen(scope == ForwardScope::Host(id)),
                        Narrow::Host(id),
                    );
                }
            }
        }
        let failed = counts[ForwardStatusFilter::Failed as usize];
        let alert = (failed > 0 && status != ForwardStatusFilter::Failed).then(|| {
            let text = copy::fill(words.failed, &[("count", &failed.to_string())]);
            (Tone::Danger, text)
        });
        bar = bar.child(self.drawer_filter(
            ring,
            BottomDrawerTab::Forwards,
            "forwards.filter",
            status != ForwardStatusFilter::All || scope != ForwardScope::All,
            alert,
            items,
            move |view, index, window, cx| {
                if let Some(to) = choices.get(index) {
                    view.narrow_forwards(*to, window, cx);
                }
            },
            cx,
        ));

        // A command about every tunnel of a host is offered only while the list shows
        // them all.
        let whole = self.forward_rules.query.is_empty() && status == ForwardStatusFilter::All;
        let host = match scope {
            ForwardScope::Host(id) => Some(id),
            ForwardScope::All if hosts.len() == 1 => hosts.first().copied(),
            ForwardScope::All => None,
        };
        if let Some(host) = host.filter(|_| whole) {
            let mut items = Vec::new();
            let mut starts = Vec::new();
            if !self.forwards.startable_ids_for_host(host).is_empty() {
                items.push(
                    PickerItem::new("forwards.host.start_all", ux.fwd_start_all).icon(Icon::Play),
                );
                starts.push(true);
            }
            if !self.forwards.active_ids_for_host(host).is_empty() {
                items.push(
                    PickerItem::new("forwards.host.stop_all", ux.fwd_stop_all).icon(Icon::Stop),
                );
                starts.push(false);
            }
            if !items.is_empty() {
                bar = bar.child(self.drawer_more(
                    ring,
                    BottomDrawerTab::Forwards,
                    "forwards.more",
                    items,
                    move |view, index, _window, cx| match starts.get(index) {
                        Some(true) => view.start_host_forwards(host, cx),
                        Some(false) => view.ask_stop_host_forwards(host, cx),
                        None => {}
                    },
                    cx,
                ));
            }
        }

        let dropped = self.forwards.dropped_rules().len();
        if dropped > 0 && whole && scope == ForwardScope::All {
            let label = copy::fill(ux.fwd_restart_dropped, &[("count", &dropped.to_string())]);
            let button = components::icon_label_button_sized(
                Icon::Refresh,
                label,
                Variant::Secondary,
                components::ButtonSize::Compact,
                metrics,
            )
            .id("forwards.restart_dropped")
            .debug_selector(|| "forwards.restart_dropped".to_owned());
            bar = bar.child(
                ring.control("forwards.restart_dropped", button, cx)
                    .on_click(cx.listener(|view, _, _, cx| view.restart_dropped_forwards(cx))),
            );
        }
        if !self.book.hosts().is_empty() {
            let button = components::icon_label_button_sized(
                Icon::Plus,
                ux.fwd_new,
                Variant::Primary,
                components::ButtonSize::Compact,
                metrics,
            )
            .id("forwards.new")
            .debug_selector(|| "forwards.new".to_owned());
            bar = bar.child(
                ring.control("forwards.new", button, cx)
                    // The ring's own fill would take the label's ink from the accent.
                    .focus(|style| {
                        style
                            .border_color(theme::swatch(palette::FOCUS_RING))
                            .bg(theme::swatch(palette::ACCENT))
                    })
                    .on_click(cx.listener(|view, _, _, cx| view.open_forward_editor(cx))),
            );
        }
        bar
    }

    /// The menu of one tunnel, in the order its commands are used.
    fn rule_commands(&self, rule: &ForwardRule) -> Vec<(PickerItem, RuleCommand)> {
        let strings = self.strings();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let words = copy::drawer_ux::drawer_ux_for(locale);
        let phase = self.forwards.phase_for(rule.id());
        let active = phase.is_active();
        let mut commands = vec![(
            if active {
                PickerItem::new("forwards.menu.stop", strings.forward_stop).icon(Icon::Stop)
            } else {
                PickerItem::new("forwards.menu.start", strings.forward_start).icon(Icon::Play)
            },
            RuleCommand::Toggle(active),
        )];
        if rule.kind() == ForwardKind::Local
            && let ForwardPhase::Listening { host, port, .. } = phase
        {
            if let Some(url) = crate::app::path_open::local_forward_browser_url(host, *port) {
                commands.push((
                    PickerItem::new("forwards.open_browser", wb.fwd_open_browser).icon(Icon::Globe),
                    RuleCommand::OpenBrowser(url),
                ));
            }
            if let Some(command) =
                ssh_local_forward_command(rule, self.book.host(rule.host()), host, *port)
            {
                commands.push((
                    PickerItem::new("forwards.copy_ssh", wb.fwd_copy_ssh_l).icon(Icon::Terminal),
                    RuleCommand::CopySsh(command),
                ));
            }
        }
        commands.extend([
            (
                PickerItem::new("forwards.copy_address", words.copy_address).icon(Icon::Copy),
                RuleCommand::CopyAddress,
            ),
            (
                PickerItem::new("forwards.edit", strings.forward_edit).icon(Icon::Pencil),
                RuleCommand::Edit,
            ),
            (
                PickerItem::new("forwards.duplicate", ux.fwd_more).icon(Icon::Plus),
                RuleCommand::Duplicate,
            ),
            (
                PickerItem::new("forwards.delete", strings.forward_delete).icon(Icon::Trash),
                RuleCommand::Delete,
            ),
        ]);
        commands
    }

    fn run_rule_command(&mut self, id: ForwardId, command: &RuleCommand, cx: &mut Context<Self>) {
        match command {
            RuleCommand::Toggle(active) => self.toggle_forward(id, *active, cx),
            RuleCommand::OpenBrowser(url) => self.open_local_forward_in_browser(url, cx),
            RuleCommand::CopySsh(command) => {
                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                self.toast(Tone::Positive, wb.fwd_copied_ssh_l.to_owned(), None, cx);
            }
            RuleCommand::CopyAddress => self.copy_forward_address(id, cx),
            RuleCommand::Edit => self.edit_forward(id, cx),
            RuleCommand::Duplicate => self.copy_forward(id, cx),
            RuleCommand::Delete => self.ask_forward(id, ForwardConfirm::Delete, cx),
        }
    }

    /// Starts or stops a tunnel that is still as it was drawn: `active` or not.
    fn toggle_forward(&mut self, id: ForwardId, active: bool, cx: &mut Context<Self>) {
        if self.forwards.phase_for(id).is_active() != active {
            return;
        }
        if active {
            self.stop_forward(id, cx);
        } else {
            self.start_forward(id, cx);
        }
    }

    fn open_forward_menu(
        &mut self,
        id: ForwardId,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.bottom_drawer_focus.clone();
        self.open_drawer_row_menu(RowTarget::Forward(id), position, &list, window, cx);
    }

    fn forward_menu(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let Some(RowTarget::Forward(id)) = self.drawer_row_target(BottomDrawerTab::Forwards) else {
            return None;
        };
        let rule = self.forwards.book().rule(id)?;
        let (items, commands): (Vec<_>, Vec<_>) = self.rule_commands(rule).into_iter().unzip();
        self.drawer_row_popover(
            BottomDrawerTab::Forwards,
            items,
            move |view, index, _window, cx| {
                if let Some(command) = commands.get(index) {
                    view.run_rule_command(id, command, cx);
                }
            },
            cx,
        )
    }

    /// Chooses the first rule and opens its menu over the list.
    #[cfg(feature = "ui-capture")]
    pub fn capture_rule_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.forwards.book().rules().first().map(ForwardRule::id) else {
            return;
        };
        self.forward_rules.cursor = Some(id);
        let at = gpui::point(self.viewport_width * 0.5, self.viewport_height * 0.8);
        self.open_forward_menu(id, at, window, cx);
    }

    /// Escape on the list: the details first, then what narrows the list.
    pub(in crate::app::view) fn escape_drawer_forwards(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.bottom_drawer_showing(BottomDrawerTab::Forwards)
            || !self.forward_list_active()
            || !self.bottom_drawer_holds_focus(window, cx)
            || self.forward_search.read(cx).is_composing()
        {
            return false;
        }
        if self.forward_rules.cursor.take().is_none() {
            if self.forward_rules.query.is_empty()
                && self.forwards.status_filter() == ForwardStatusFilter::All
                && self.forwards.scope() == ForwardScope::All
            {
                return false;
            }
            self.reset_forward_filters(cx);
        }
        cx.notify();
        true
    }

    /// Everything about the chosen tunnel its row shortens or leaves out.
    fn rule_details(&self, rule: &ForwardRule, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let words = copy::drawer_ux::drawer_ux_for(locale);
        let id = rule.id();
        let row = self.forwards.row(rule);
        let (status, tone, detail) = phase_text(&row.phase, row.attempt.as_ref(), strings);
        let reason = self.rule_fault(rule).or(detail);
        let summary = format!(
            "{} · {}",
            kind_label(rule.kind(), strings),
            self.forward_host_name(rule.host())
        );
        let title = rule.label().unwrap_or(&summary).to_owned();
        let quiet = |text: String| {
            div()
                .flex_none()
                .whitespace_normal()
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(components::line_text(text))
        };
        let stats = matches!(row.phase, ForwardPhase::Listening { .. }).then(|| {
            let stats = row.stats.unwrap_or_default();
            let count = copy::fill(
                ops.forward_stats_conns,
                &[("count", &stats.active_connections.to_string())],
            );
            let traffic = copy::fill(
                ops.forward_stats_traffic,
                &[
                    ("tx", &format_forward_bytes(stats.tx_bytes)),
                    ("rx", &format_forward_bytes(stats.rx_bytes)),
                ],
            );
            quiet(format!("{count} · {traffic}"))
                .debug_selector(|| "forwards.details.stats".to_owned())
        });
        drawer_details(metrics)
            .debug_selector(|| "forwards.details".to_owned())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(metrics.medium_weight())
                            .child(components::line_text(title)),
                    )
                    .child(phase_words(status, tone, metrics))
                    .child(
                        components::icon_only_button(Icon::ChevronRight, metrics)
                            .id("forwards.details.close")
                            .debug_selector(|| "forwards.details.close".to_owned())
                            .tooltip(components::tooltip(words.details_close))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.forward_rules.leave_list();
                                window.focus(&view.bottom_drawer_focus);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("forwards.details.body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .children(reason.map(|reason| {
                        div()
                            .flex_none()
                            .whitespace_normal()
                            .text_color(Tone::Danger.text())
                            .child(components::line_text(reason))
                    }))
                    .when(rule.label().is_some(), |body| body.child(quiet(summary)))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_start()
                            .min_w_0()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_size(metrics.label_size())
                                    .child(components::line_text(rule_mapping(rule, &row.phase))),
                            )
                            .child(
                                components::icon_only_button(Icon::Copy, metrics)
                                    .id("forwards.details.copy")
                                    .debug_selector(|| "forwards.details.copy".to_owned())
                                    .tooltip(components::tooltip(words.copy_address))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.copy_forward_address(id, cx);
                                    })),
                            ),
                    )
                    .children(stats)
                    .when(rule.auto_start(), |body| {
                        body.child(
                            quiet(ops.forward_auto_start_badge.to_owned())
                                .debug_selector(|| "forwards.details.auto_start".to_owned()),
                        )
                    }),
            )
    }

    /// A rule whose host is no longer saved can never start.
    fn rule_fault(&self, rule: &ForwardRule) -> Option<String> {
        self.book.host(rule.host()).is_none().then(|| {
            copy::fill(
                copy::ux().fwd_missing_host,
                &[
                    ("rule", &rule.id().to_string()),
                    ("host", &rule.host().to_string()),
                ],
            )
        })
    }

    /// Whether the list has room for the route beside the name.
    fn forward_list_roomy(&self) -> bool {
        let share = if self.forward_rules.cursor.is_some() && self.forward_list_active() {
            1.0 - DETAILS_SHARE
        } else {
            1.0
        };
        (self.viewport_width - self.workbench_left_inline_width()) * share
            >= self.metrics().scale(ROOMY_LIST_WIDTH)
    }
    /// One line of the list: the tunnel, its route or what went wrong with it, and the
    /// switch. The rest is in its menu and, once chosen, in the details.
    fn rule_row(
        &self,
        index: usize,
        rule: &ForwardRule,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::drawer_ux::drawer_ux_for(self.workspace.locale());
        let row = self.forwards.row(rule);
        let id = rule.id();
        let (status, tone, detail) = phase_text(&row.phase, row.attempt.as_ref(), strings);
        let active = row.phase.is_active();
        let listening = matches!(row.phase, ForwardPhase::Listening { .. });
        let fault = self.rule_fault(rule);
        let missing = fault.is_some();
        let reason = fault.or(detail);
        let quiet = matches!(row.phase, ForwardPhase::Saved | ForwardPhase::Stopped);
        let icon_tone = if missing { Tone::Danger } else { tone };
        let mapping = rule_mapping(rule, &row.phase);
        let summary = format!(
            "{} · {}",
            kind_label(rule.kind(), strings),
            self.forward_host_name(rule.host())
        );
        let title = rule.label().unwrap_or(&summary).to_owned();
        let mut hint = format!("{summary} · {status}\n{mapping}");
        if let Some(reason) = &reason {
            hint = format!("{hint}\n{reason}");
        }
        // The row over a question about it has neither a place in the list nor commands.
        let listed = self.forward_list_active();
        let selected = listed && self.forward_rules.cursor == Some(id);
        let roomy = self.forward_list_roomy();
        let menu_open =
            self.drawer_row_target(BottomDrawerTab::Forwards) == Some(RowTarget::Forward(id));
        let state = if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        let mut line = components::compact_row_frame(state, false, metrics)
            .id(SharedString::from(format!("forwards.rule.{id}")))
            .debug_selector(move || format!("forwards.row.{index}"))
            .h(drawer_row_height(metrics))
            .overflow_hidden()
            .tooltip(components::tooltip(hint))
            .child(
                icons::icon(
                    Icon::Forward,
                    metrics.small_icon_size(),
                    if icon_tone == Tone::Neutral {
                        theme::swatch(palette::TEXT_MUTED)
                    } else {
                        icon_tone.text()
                    },
                )
                .flex_none(),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(roomy, |name| name.max_w(gpui::relative(0.4)))
                    .when(!roomy && reason.is_none(), |name| name.flex_1())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .when(rule.label().is_some(), |name| {
                        name.debug_selector(move || format!("forwards.label.{index}"))
                    })
                    .child(components::line_text(title)),
            );
        // What went wrong takes the place of the route, which the details still give.
        if let Some(reason) = reason {
            line = line.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(move || {
                        let what = if missing { "fault" } else { "reason" };
                        format!("forwards.{what}.{index}")
                    })
                    .child(components::line_text(reason)),
            );
        } else if roomy {
            line = line.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || format!("forwards.mapping.{index}"))
                    .child(components::line_text(mapping)),
            );
        }
        // "Saved" and "stopped" are what the start button already says.
        if !quiet {
            line = line.child(
                phase_words(status, tone, metrics).when(listening, move |words| {
                    words.debug_selector(move || format!("forwards.listening.{index}"))
                }),
            );
        }
        if !listed {
            return line;
        }
        let more = components::toggle_icon_button(Icon::More, menu_open, metrics)
            .id(SharedString::from(format!("forwards.more.{index}")))
            .debug_selector(move || format!("forwards.more.{index}"))
            .tooltip(components::tooltip(words.more))
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_forward_menu(id, event.position(), window, cx);
                }),
            );
        line.cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.forward_rules.cursor = (view.forward_rules.cursor != Some(id)).then_some(id);
                window.focus(&view.bottom_drawer_focus);
                cx.notify();
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_forward_menu(id, event.position, window, cx);
                }),
            )
            .child(
                components::icon_label_button_sized(
                    if active { Icon::Stop } else { Icon::Play },
                    if active {
                        strings.forward_stop
                    } else {
                        strings.forward_start
                    },
                    if active {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id(SharedString::from(format!("forwards.start.{index}")))
                .debug_selector(move || format!("forwards.start.{index}"))
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.toggle_forward(id, active, cx);
                })),
            )
            .child(components::RevealedActions::new(
                format!("forwards.actions.{id}"),
                components::ROW_GROUP,
                components::Attention {
                    selected,
                    menu_open,
                    ..components::Attention::default()
                },
                div().flex().child(more),
            ))
    }
}

/// The state of a tunnel: the mark of its tone, told apart by shape, and its words.
fn phase_words(words: impl Into<SharedString>, tone: Tone, metrics: theme::Metrics) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::NARROW))
        .text_size(metrics.caption_size())
        .text_color(match tone {
            Tone::Neutral | Tone::Positive => theme::swatch(palette::TEXT_SECONDARY),
            _ => tone.text(),
        })
        .when(tone != Tone::Neutral, |state| {
            state.child(components::status_mark(
                tone,
                metrics.text_scale(spacing::NARROW),
            ))
        })
        .child(words.into())
}

/// The two ends of a tunnel with the side each is on: a local forward listens here and
/// reaches through the server, a remote one is the other way round, so the same
/// "8080 -> 5432" means the right thing in both (R6).
fn rule_mapping(rule: &ForwardRule, phase: &ForwardPhase) -> String {
    let ux = copy::ux();
    let listen = displayed_listen(rule, phase);
    let target = rule
        .target()
        .map_or_else(|| "SOCKS".to_owned(), ToString::to_string);
    match rule.kind() {
        ForwardKind::Local => format!(
            "{} {listen}  \u{2192}  {} {target}",
            ux.fwd_here, ux.fwd_there
        ),
        ForwardKind::Remote => format!(
            "{} {listen}  \u{2192}  {} {target}",
            ux.fwd_there, ux.fwd_here
        ),
        ForwardKind::Dynamic => format!("{} {listen} · SOCKS", ux.fwd_here),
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
        if self.drawer_menu_open()
            || !self.forward_list_active()
            || self.forward_search.read(cx).is_composing()
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let search = self.forward_search.read(cx).focus_handle();
        let typing = search.is_focused(window);
        if key == "tab" && !mods.alt && !mods.platform && !mods.control {
            self.drawer_tools.ring.step("", mods.shift, window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if mods.shift
            && mods.number_of_modifiers() == 1
            && key == "f10"
            && !typing
            && let Some(id) = self.forward_rules.cursor
            && let Some(index) = self
                .matching_forwards()
                .rows
                .iter()
                .position(|row| row.id == id)
        {
            let position = self.drawer_row_point(
                &self.forward_rules.scroll,
                index,
                drawer_row_height(self.metrics()),
            );
            self.open_forward_menu(id, position, window, cx);
            cx.stop_propagation();
            return;
        }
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
            "home" | "end" | "pageup" | "pagedown" | "up" | "down" | "enter" | "delete"
        ) {
            return;
        }
        if typing && !matches!(key, "up" | "down" | "enter")
            || self.drawer_tools.ring.focused_control(window).is_some()
        {
            // A control of the toolbar answers its own keys.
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
            / drawer_row_height(self.metrics()))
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
