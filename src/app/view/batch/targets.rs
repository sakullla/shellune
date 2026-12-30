//! The target browser holds a single snapshot per host, even when a filter changes.
use std::collections::HashSet;

use super::*;

const ROW_HEIGHT: f32 = 44.0;
/// What the window holds above and below the list beside the steps, before zoom.
const AROUND_THE_LIST: f32 = 400.0;

impl ShelluneView {
    pub(super) fn batch_label(&self, english: &'static str, chinese: &'static str) -> &'static str {
        match self.workspace.locale() {
            copy::Locale::Chinese => chinese,
            copy::Locale::English => english,
        }
    }

    pub(super) fn reset_target_browser(&mut self, cx: &mut Context<Self>) {
        self.batch.ui.invalid = None;
        self.batch.ui.queue_after = None;
        self.batch_editor_scroll = gpui::ScrollHandle::new();
        self.batch_editor_reveal.take();
        self.batch_target_search
            .update(cx, |field, cx| field.set_text("", cx));
        self.batch_target_scroll = gpui::UniformListScrollHandle::new();
        self.batch_target_cursor = 0;
        self.batch_targets_expanded = false;
    }

    /// Save the home results and the wider SSH book once. A saved definition
    /// contributes the exact snapshots it ran with, including missing hosts.
    pub(super) fn prepare_targets(&mut self, saved: bool, cx: &mut Context<Self>) {
        self.reset_target_browser(cx);
        if saved && self.batch.is_retry() {
            return;
        }
        let defaults = self.connection_defaults();
        let list = self
            .hosts
            .list(&self.book, &self.groups, &|id| self.host_is_open(id));
        let current: HashSet<_> = list
            .ssh_ids_in_scope(SelectionScope::CurrentResults)
            .iter()
            .copied()
            .collect();
        let mut all = Vec::new();
        let mut refused = Vec::new();
        let global = shellune_core::GlobalHostDefaults {
            connection: defaults,
            security_profile: self.ssh_security_profile(),
            auto_reconnect: self.auto_reconnect_config(),
        };
        for &id in list.ssh_ids_in_scope(SelectionScope::AllHosts) {
            let Some(host) = self.book.host(id) else {
                refused.push((
                    id.to_string(),
                    copy::ux().batch_reason_missing_host.to_owned(),
                ));
                continue;
            };
            let effective = shellune_core::resolve_effective_host(host, &self.groups, global);
            let resolved = match effective.apply_to(host) {
                Ok(resolved) => resolved,
                Err(error) => {
                    refused.push((host.name().to_owned(), error.to_string()));
                    continue;
                }
            };
            match BatchTarget::snapshot(&resolved, defaults) {
                Ok(target) => all.push(target),
                Err(error) => refused.push((host.name().to_owned(), error.to_string())),
            }
        }
        let explicit = saved || !self.hosts.selected().is_empty();
        if !saved {
            let scope = self.hosts.scope();
            let selected = all
                .iter()
                .filter(|t| scope == SelectionScope::AllHosts || current.contains(&t.host_id()))
                .filter(|t| !explicit || self.hosts.selected().contains(t.host_id()))
                .cloned()
                .collect();
            let store = shellune_storage::BatchStore::at(self.store.root());
            self.batch
                .open_preview(cx, scope, selected, refused, Some(store));
        }
        self.batch.set_candidates(all, current, explicit, saved);
    }

    pub(super) fn target_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let field = self.batch_target_search.read(cx);
        let reviewing = self.batch.is_retry() && self.root_focus.is_focused(window);
        if !(reviewing || field.focus_handle().is_focused(window))
            || event.keystroke.modifiers.modified()
        {
            return false;
        }
        let delta = match event.keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            "enter" if !reviewing => 0,
            _ => return false,
        };
        let compact = !self.batch_targets_expanded && !self.batch_has_columns();
        let visible = self
            .batch
            .visible_targets(if compact { "" } else { field.text() });
        if visible.is_empty() {
            return true;
        }
        let at = self.batch_target_cursor.min(visible.len() - 1);
        if delta == 0 {
            let id = self.batch.candidates()[visible[at].0].host_id();
            self.batch.toggle_target(id);
        } else {
            self.batch_target_cursor = crate::app::palette::step(at, delta, visible.len());
            self.batch_target_scroll
                .scroll_to_item(self.batch_target_cursor, ScrollStrategy::Center);
        }
        cx.notify();
        true
    }

    fn toggle_target_browser(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if self.batch_targets_expanded {
            self.batch_label("Done", "完成选择")
        } else {
            self.batch_label("Choose hosts", "选择主机")
        };
        components::compact_button(label, Variant::Ghost, self.metrics())
            .id("batch.targets.toggle")
            .debug_selector(|| "batch.targets.toggle".into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.batch_targets_expanded = !this.batch_targets_expanded;
                if !this.batch_targets_expanded {
                    window.focus(&this.root_focus);
                }
                cx.notify();
            }))
    }

    pub(super) fn batch_targets_section(
        &self,
        wide: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let count = self.batch.target_count();
        let selected_words = copy::fill_count(
            self.batch_label("{count} selected", "已选 {count} 台"),
            count,
        );
        let retry = self.batch.is_retry();
        let compact = !wide && !self.batch_targets_expanded;
        if compact && !retry {
            return components::soft_surface(metrics)
                .flex_row()
                .items_center()
                .flex_wrap()
                .py(metrics.space(spacing::SNUG))
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "batch.targets".into())
                .child(components::section_label(ux.batch_targets_section, metrics))
                .child(
                    components::form_hint(selected_words, metrics)
                        .debug_selector(|| "batch.targets.count".into()),
                )
                .child(components::form_hint(self.batch.scope().label(ux), metrics))
                .child(self.toggle_target_browser(cx));
        }
        let search = self.batch_target_search.read(cx);
        let search_field = self.editor_field(search.focus_handle(), cx);
        // The retry summary always lists the full selection even after a search.
        let visible = self
            .batch
            .visible_targets(if compact { "" } else { search.text() });
        let focused = search.focus_handle().is_focused(window)
            || (retry && self.root_focus.is_focused(window));
        let hidden = count.saturating_sub(visible.iter().filter(|(_, checked)| *checked).count());
        let only = self.batch.selected_only();
        let searching = !search.text().trim().is_empty();
        let mut column = components::soft_surface(metrics)
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .debug_selector(|| "batch.targets".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(components::section_label(ux.batch_targets_section, metrics))
                            .child(
                                components::form_hint(selected_words, metrics)
                                    .debug_selector(|| "batch.targets.count".into()),
                            ),
                    )
                    .when(!wide, |row| row.child(self.toggle_target_browser(cx)))
                    .when(wide, |row| {
                        row.child(components::form_hint(ux.hosts_selection_ssh_only, metrics))
                    }),
            );
        if !retry {
            let mut scopes = components::segmented(metrics);
            for scope in SelectionScope::ALL {
                scopes = scopes.child(
                    components::segment(scope.label(ux), self.batch.scope() == scope, metrics)
                        .id(scope.debug_selector())
                        .tooltip(components::tooltip(ux.batch_scope_label))
                        .debug_selector(move || format!("batch.scope.{}", scope.debug_selector()))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.select_batch_scope(scope, cx)),
                        ),
                );
            }
            column = column.child(div().flex().child(scopes));
        }
        let matches = visible.len();
        let can_add = visible.iter().any(|(_, selected)| !selected);
        let toggle = components::compact_button(
            if !searching {
                self.batch_label("Select matches", "选择匹配项").to_owned()
            } else {
                format!(
                    "{}  {matches}",
                    self.batch_label("Select matches", "选择匹配项")
                )
            },
            Variant::Ghost,
            metrics,
        )
        .id("batch.targets.match")
        .debug_selector(|| "batch.targets.match".into())
        .when(!can_add, |el| el.opacity(0.5))
        .when(can_add, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.batch
                    .select_matching(this.batch_target_search.read(cx).text());
                cx.notify();
            }))
        });
        let selected_only = components::compact_button(
            self.batch_label("Selected only", "只看已选"),
            Variant::Ghost,
            metrics,
        )
        .map(|button| components::marked_choice(button, only, metrics))
        .id("batch.targets.only")
        .debug_selector(|| "batch.targets.only".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.batch.toggle_selected_only();
            this.batch_target_cursor = 0;
            this.batch_target_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }));
        let clear = components::compact_button(
            self.batch_label("Clear all", "清空已选"),
            Variant::Ghost,
            metrics,
        )
        .id("batch.targets.clear")
        .debug_selector(|| "batch.targets.clear".into())
        .on_click(cx.listener(|this, _, _, cx| {
            this.batch.clear_targets();
            cx.notify();
        }));
        if !compact {
            column = column
                .child(
                    search_field
                        .w_full()
                        .debug_selector(|| "batch.targets.search".into())
                        .child(self.batch_target_search.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(metrics.space(spacing::TIGHT))
                        .ml(-components::button_inset(
                            components::ButtonSize::Compact,
                            metrics,
                        ))
                        .child(toggle)
                        .child(selected_only)
                        .child(clear),
                );
        }
        if hidden > 0 {
            column = column.child(
                components::form_hint(
                    copy::fill(ux.batch_targets_more, &[("count", &hidden.to_string())]),
                    metrics,
                )
                .debug_selector(|| "batch.targets.hidden_selected".into()),
            );
        }
        if count == 0 {
            column = column.child(
                components::form_hint(ux.batch_no_targets, metrics)
                    .debug_selector(|| "batch.targets.empty".to_owned()),
            );
        }
        if matches == 0 {
            column = column.child(components::form_hint(ux.batch_filtered_empty, metrics));
        } else {
            let weak = cx.entity().downgrade();
            let cursor = focused.then_some(self.batch_target_cursor.min(matches - 1));
            let row_height = metrics.scale(ROW_HEIGHT) + metrics.roomy(0.0, spacing::TIGHT);
            let mut list = uniform_list("batch.targets.rows", matches, move |range, _, app| {
                let Some(view) = weak.upgrade() else {
                    return Vec::new();
                };
                let view = view.read(app);
                range
                    .filter_map(|index| {
                        let (i, checked) = visible[index];
                        let target = view.batch.candidates().get(i)?;
                        let id = target.host_id();
                        let weak = weak.clone();
                        let destination = target.destination();
                        let missing = view.book.host(id).is_none();
                        let start = target.starts_at() + 1;
                        let reason = if retry {
                            let step =
                                copy::fill(ux.batch_run_step, &[("index", &start.to_string())]);
                            Some(if missing {
                                format!("{} · {step}", ux.batch_reason_missing_host)
                            } else {
                                step
                            })
                        } else {
                            missing.then(|| ux.batch_reason_missing_host.to_owned())
                        };
                        let label = target.label().to_owned();
                        let tooltip = format!("{label} · {destination}");
                        Some(
                            div()
                                .id(("batch.targets.row", index))
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .debug_selector(move || format!("batch.targets.row.{index}"))
                                .h(row_height)
                                .gap(metrics.space(spacing::TIGHT))
                                .px(metrics.space(spacing::TIGHT))
                                .rounded(px(radius::SMALL))
                                .when(cursor == Some(index), |el| {
                                    el.bg(theme::swatch(palette::ACCENT_TINT))
                                })
                                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                                .tooltip(components::tooltip(tooltip))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.batch_target_cursor = index;
                                        this.batch.toggle_target(id);
                                        cx.notify();
                                    });
                                })
                                .child(components::checkbox_box(checked, metrics))
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w_0()
                                        .flex_col()
                                        .gap(metrics.roomy(0.0, spacing::HALF))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(metrics.label_size())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                                .text_size(metrics.caption_size())
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .child(destination),
                                        ),
                                )
                                .children(reason.map(|label| {
                                    if missing {
                                        components::status_words(label, Tone::Warning, metrics)
                                    } else {
                                        components::form_hint(label, metrics).flex_none()
                                    }
                                    .when(retry, |chip| {
                                        chip.debug_selector(move || {
                                            format!("batch.retry.target.{index}.step.{start}")
                                        })
                                    })
                                }))
                                .into_any_element(),
                        )
                    })
                    .collect()
            })
            .track_scroll(self.batch_target_scroll.clone())
            .w_full()
            .h_full();
            list = list.debug_selector(|| "batch.targets.rows".into());
            // Beside the steps the list grows with the window, so a tall one is put to use.
            let max_rows = if wide {
                let room = self.viewport_height - metrics.scale(AROUND_THE_LIST);
                ((room / row_height) as usize).max(6)
            } else {
                3
            };
            column = column.child(
                div()
                    .relative()
                    // The hover fill starts outside the column, so the boxes line up
                    // with the heading and the search above them.
                    .ml(-metrics.space(spacing::TIGHT))
                    .h(row_height * matches.min(max_rows) as f32)
                    .overflow_hidden()
                    .child(list)
                    .child(crate::app::scrollbar::for_list(
                        "batch.targets.scroll",
                        &self.batch_target_scroll,
                    )),
            );
        }
        for (name, reason) in self.batch.refused() {
            column = column.child(components::form_hint(
                format!("{} · {name} · {reason}", ux.batch_targets_refused),
                metrics,
            ));
        }
        column
    }
}
