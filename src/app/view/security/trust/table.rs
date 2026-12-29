//! Host trust. The search, result count and selection scope stay fixed while
//! the rows scroll. Only visible rows build labels and event handlers.

use super::*;
use crate::app::view::shell::{PickerItem, PickerKind};
use gpui::{Pixels, Point};

const SOURCE: f32 = 100.;
const DATE: f32 = 90.;

/// What a row's menu offers, in order: everything its hidden buttons do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowCommand {
    Details,
    Copy,
    Select,
    Delete,
}

const ROW_COMMANDS: [RowCommand; 4] = [
    RowCommand::Details,
    RowCommand::Copy,
    RowCommand::Select,
    RowCommand::Delete,
];

impl ShelluneView {
    pub(super) fn trust_actions_busy(&self) -> bool {
        self.security.busy()
            || self.security.dialog.is_some()
            || self.security_gate_busy()
            || self.security.trust.reading.is_some()
    }

    fn trust_select_matches(&mut self, toggle: bool, cx: &mut Context<Self>) {
        let rows = self.visible_trust_rows();
        let state = &mut self.security.trust;
        let clear = toggle && rows.iter().all(|row| state.is_selected(row));
        for row in rows.iter() {
            if clear {
                state.selected.remove(&row.address);
            } else {
                state.selected.insert(row.address.clone(), row.clone());
            }
        }
        cx.notify();
    }

    fn inspect_trust(&mut self, row: Arc<Row>, cx: &mut Context<Self>) {
        if self.trust_actions_busy() {
            return;
        }
        self.security
            .dialog_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.security.dialog = Some(SecurityDialog::TrustDetails { row });
        cx.notify();
    }

    pub(in crate::app::view) fn trust_page_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let field = self.security.trust_search.read(cx);
        let typing = field.focus_handle().is_focused(window);
        let on_list = self.security.trust.focus.is_focused(window);
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if on_list
            && mods.shift
            && mods.number_of_modifiers() == 1
            && key.eq_ignore_ascii_case("f10")
        {
            return self.open_trust_cursor_menu(window, cx);
        }
        if (!typing && !on_list)
            || self.security.dialog.is_some()
            || field.is_composing()
            || crate::app::text_field::composing_key(window, key)
            || mods.alt
            || (mods.shift && key != "tab")
        {
            return false;
        }
        let rows = self.visible_trust_rows();
        let current = self.security.trust.cursor.filter(|&i| i < rows.len());
        if mods.control || mods.platform {
            if !on_list {
                return false;
            }
            match key {
                "a" => self.trust_select_matches(false, cx),
                "c" if let Some(i) = current => {
                    self.copy_text(rows[i].entry.fingerprint().to_owned(), cx)
                }
                _ => return false,
            }
            return true;
        }
        if on_list && (key == "escape" || (key == "tab" && mods.shift)) {
            if key == "escape" && !self.security.trust.selected.is_empty() {
                self.security.trust.selected.clear();
            } else {
                window.focus(field.focus_handle());
                self.security.trust.cursor = None;
            }
            cx.notify();
            return true;
        }
        if typing && (!matches!(key, "up" | "down" | "tab" | "enter") || mods.shift) {
            return false;
        }
        if rows.is_empty() {
            return false;
        }
        let i = current.unwrap_or(0);
        let last = rows.len() - 1;
        let page = (self
            .security
            .trust
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height
            / self.vault_row_height())
        .floor()
        .max(1.) as usize;
        let next = match key {
            "tab" if typing => i,
            "home" => 0,
            "end" => last,
            "pageup" => i.saturating_sub(page),
            "pagedown" => i.saturating_add(page).min(last),
            "up" if typing => last,
            "up" => i.saturating_sub(1),
            "down" if on_list && current.is_some() => (i + 1).min(last),
            "down" | "enter" if typing || current.is_none() => i,
            "enter" | "delete" if current.is_some() => {
                if !event.is_held {
                    if key == "enter" {
                        self.inspect_trust(rows[i].clone(), cx);
                    } else if self.security.trust.selected.is_empty() {
                        self.review_trust(Some(rows[i].clone()), cx);
                    } else {
                        self.review_trust(None, cx);
                    }
                }
                return true;
            }
            "space" | " " => {
                if !event.is_held {
                    self.security.trust.toggle(&rows[i]);
                }
                i
            }
            _ => return false,
        };
        window.focus(&self.security.trust.focus);
        self.security.trust.cursor = Some(next);
        self.security
            .trust
            .scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Center);
        cx.notify();
        true
    }

    pub(in crate::app::view) fn trust_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let busy = self.trust_actions_busy();
        let locked = self.security.lock.locked;
        let rows = self.visible_trust_rows();
        let total = self.trust_index().len();
        let export_scope = copy::fill(strings.trust_export_scope, &[("count", &total.to_string())]);
        // The two commands go under the search where the three do not fit on one line.
        let toolbar = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .debug_selector(|| "security.trust.toolbar".to_owned())
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(TRUST_SEARCH_MIN_WIDTH))
                    .debug_selector(|| "security.trust.search".to_owned())
                    .child(self.security.trust_search.clone()),
            )
            .child(
                components::icon_label_button(
                    Icon::Import,
                    strings.trust_import_known_hosts,
                    Variant::Ghost,
                    metrics,
                )
                .id("security.trust.import")
                .debug_selector(|| "security.trust.import".to_owned())
                .when(busy || locked, |el| el.opacity(0.5).cursor_default())
                .when(locked, |el| {
                    el.tooltip(components::tooltip(strings.trust_locked_hint))
                })
                .when(!busy && !locked, |el| {
                    el.on_click(
                        cx.listener(|view, _, _, cx| view.security_choose_import_known_hosts(cx)),
                    )
                }),
            )
            .child(
                components::icon_label_button(
                    Icon::Download,
                    strings.trust_export_known_hosts,
                    Variant::Ghost,
                    metrics,
                )
                .id("security.trust.export")
                .debug_selector(|| "security.trust.export".to_owned())
                .tooltip(components::tooltip(if locked {
                    strings.trust_locked_hint.to_owned()
                } else {
                    export_scope
                }))
                .when(busy || total == 0 || locked, |el| {
                    el.opacity(0.5).cursor_default()
                })
                .when(!busy && total > 0 && !locked, |el| {
                    el.on_click(
                        cx.listener(|view, _, _, cx| view.security_choose_export_known_hosts(cx)),
                    )
                }),
            );
        let mut page = div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "security.trust.page".to_owned())
            .child(toolbar);
        if let Some((tone, text)) = &self.security.notice {
            page = page.child(
                components::banner(*tone, metrics)
                    .flex_none()
                    .debug_selector(|| "security.notice".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(text.clone())),
            );
        }
        if self.security.busy() || self.security.trust.reading.is_some() {
            page = page.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "security.busy".to_owned())
                    .child(if self.security.trust.reading.is_some() {
                        strings.trust_reading
                    } else {
                        strings.busy
                    }),
            );
        }
        if locked {
            page = page.child(
                components::callout_frame(Tone::Warning, "security.trust.locked", metrics)
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.trust_locked_hint),
                    )
                    .child(
                        components::compact_button_with_state(
                            if self.security.lock.verifying {
                                strings.lock_state_verifying
                            } else {
                                strings.lock_unlock
                            },
                            Variant::Primary,
                            if busy {
                                ControlState::Disabled
                            } else {
                                ControlState::Resting
                            },
                            metrics,
                        )
                        .id("security.trust.unlock")
                        .debug_selector(|| "security.trust.unlock".to_owned())
                        .when(!busy, |el| {
                            el.on_click(cx.listener(|view, _, _, cx| {
                                view.security_begin(Vec::new(), cx);
                            }))
                        }),
                    ),
            );
        }
        if total > 0 || !self.security.trust.selected.is_empty() {
            page = page.child(self.trust_scope(&rows, total, cx));
        }
        // The card is as tall as its rows, and scrolls them where the page has less room.
        #[allow(clippy::cast_precision_loss)]
        let content = self.vault_row_height() * rows.len() as f32
            + metrics.space(spacing::HAIRLINE) * 2.0
            + px(components::HAIRLINE_WIDTH) * 2.0;
        let card = components::table_card(metrics)
            .w_full()
            .min_h_0()
            .when(!rows.is_empty(), |card| card.flex_shrink().h(content))
            .debug_selector(|| "security.trust.list".to_owned());
        if rows.is_empty() {
            let filtered = !self.security.trust.query.is_empty();
            let reset = filtered.then(|| {
                self.text_button(
                    "security.trust.reset".into(),
                    strings.show_all,
                    Variant::Secondary,
                    cx,
                    |view, cx| {
                        view.security
                            .trust_search
                            .update(cx, |field, cx| field.set_text("", cx))
                    },
                )
                .into_any_element()
            });
            let title = if filtered {
                strings.trust_no_match
            } else if locked {
                strings.lock_state_locked
            } else {
                strings.trust_empty
            };
            return page.child(
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "security.trust.empty".to_owned())
                        .child(components::empty_state(
                            if filtered { Icon::Search } else { Icon::Lock },
                            title,
                            (!filtered && !locked)
                                .then_some(SharedString::from(strings.trust_empty_guide)),
                            reset,
                            metrics,
                        )),
                ),
            );
        }
        page.child(card.child(self.trust_table(rows, cx)))
            .children(self.trust_menu(cx))
    }

    // -----------------------------------------------------------------------
    // The context menu
    // -----------------------------------------------------------------------

    /// The row whose menu is open.
    fn trust_menu_target(&self) -> Option<&Arc<Row>> {
        let (row, _) = self.security.trust.menu.as_ref()?;
        self.picker_is_open(PickerKind::TrustRow).then_some(row)
    }

    fn trust_menu_items(&self, row: &Row) -> Vec<PickerItem> {
        let strings = self.security_strings();
        let select =
            copy::menus_redesign_ux::menus_redesign_ux_for(self.workspace.locale()).select_row;
        let free = !self.trust_actions_busy();
        ROW_COMMANDS
            .into_iter()
            .map(|command| {
                let (name, label, icon) = match command {
                    RowCommand::Details => ("open", strings.trust_details_action, Icon::Info),
                    RowCommand::Copy => ("copy", strings.trust_copy_fingerprint, Icon::Copy),
                    RowCommand::Select => ("select", select, Icon::Check),
                    RowCommand::Delete => ("delete", strings.delete, Icon::Trash),
                };
                PickerItem::new(
                    format!("security.trust.menu.{name}"),
                    label.trim_end_matches('…'),
                )
                .icon(icon)
                .chosen(command == RowCommand::Select && self.security.trust.is_selected(row))
                .enabled(free || matches!(command, RowCommand::Copy | RowCommand::Select))
            })
            .collect()
    }

    fn run_trust_command(&mut self, row: Arc<Row>, command: RowCommand, cx: &mut Context<Self>) {
        match command {
            RowCommand::Details => self.inspect_trust(row, cx),
            RowCommand::Copy => self.copy_text(row.entry.fingerprint().to_owned(), cx),
            RowCommand::Select => {
                self.security.trust.toggle(&row);
                cx.notify();
            }
            RowCommand::Delete => self.review_trust(Some(row), cx),
        }
    }

    /// Opens the menu of row `i` at `position`, over a row that becomes the cursor's.
    fn open_trust_menu(
        &mut self,
        i: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.visible_trust_rows().get(i).cloned() else {
            return;
        };
        self.close_picker(window, cx);
        self.settings_nav.clear_nav_focus();
        self.security.trust.cursor = Some(i);
        // The menu hands the keyboard back to the list, whichever way it was opened.
        window.focus(&self.security.trust.focus);
        self.security.trust.menu = Some((row, position));
        self.toggle_picker(PickerKind::TrustRow, ROW_COMMANDS.len(), window, cx);
    }

    /// Shift+F10: the menu of the row under the cursor, just below it.
    fn open_trust_cursor_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(i) = self.security.trust.cursor else {
            return false;
        };
        let list = self.security.trust.scroll.0.borrow().base_handle.clone();
        let (area, offset) = (list.bounds(), list.offset());
        let below = area.top() + offset.y + self.vault_row_height() * (i + 1) as f32;
        let position = gpui::point(
            area.left() + self.metrics().space(spacing::LOOSE),
            below.clamp(area.top(), area.bottom().max(area.top())),
        );
        self.open_trust_menu(i, position, window, cx);
        true
    }

    fn trust_menu(&self, cx: &mut Context<Self>) -> Option<gpui::Anchored> {
        let row = self.trust_menu_target()?.clone();
        let position = self.security.trust.menu.as_ref()?.1;
        let menu = self.picker_popover(
            PickerKind::TrustRow,
            self.trust_menu_items(&row),
            move |this, index, _window, cx| {
                if let Some(command) = ROW_COMMANDS.get(index) {
                    this.run_trust_command(row.clone(), *command, cx);
                }
            },
            cx,
        )?;
        Some(gpui::anchored().position(position).child(div().child(menu)))
    }

    /// Before a frame is built: drops a row menu whose row or page has gone, and leaves
    /// the keyboard with the list when that is still there.
    pub(in crate::app::view) fn trust_settle_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_picker_kind() != Some(PickerKind::TrustRow) {
            return;
        }
        let shown = self.workspace.destination() == crate::app::view::Destination::Settings
            && self
                .settings_nav
                .shows_item(crate::app::view::settings::Item::HostTrust);
        let rows = self.visible_trust_rows();
        if shown
            && self
                .trust_menu_target()
                .is_some_and(|row| rows.contains(row))
        {
            return;
        }
        self.open_picker = None;
        if shown && !self.has_blocking_modal(cx) {
            if rows.is_empty() {
                window.focus(&self.security.trust_search.read(cx).focus_handle().clone());
            } else {
                window.focus(&self.security.trust.focus);
            }
        }
    }

    fn trust_scope(&self, rows: &[Arc<Row>], total: usize, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let state = &self.security.trust;
        let selected = state.selected.len();
        let active = if selected == 0 {
            0
        } else {
            rows.iter().filter(|row| state.is_selected(row)).count()
        };
        let hidden = selected.saturating_sub(active);
        let filtered = !state.query.is_empty();
        let count = filtered.then(|| format!("{} / {total}", rows.len()));
        let mut line = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .h(metrics.control_height())
            .debug_selector(|| "security.trust.batch".to_owned())
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.label_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "security.trust.title".to_owned())
                    .when(hidden == 0, |el| el.child(strings.trust_title))
                    .children(count.map(|count| {
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(count)
                    })),
            );
        if !rows.is_empty() {
            let all = active == rows.len();
            let hint = if all {
                strings.trust_deselect_matches
            } else if filtered {
                strings.trust_select_matches
            } else {
                strings.trust_select_all
            };
            line = line.child(
                components::compact_button(hint, Variant::Ghost, metrics)
                    .id("security.trust.select-all")
                    .debug_selector(|| "security.trust.select-all".to_owned())
                    .on_click(cx.listener(|view, _, _, cx| view.trust_select_matches(true, cx))),
            );
        }
        line = line.child(div().flex_1().min_w_0());
        if selected == 0 {
            // The keys are worth a line only to someone who is on the list with them.
            return line.when(state.cursor.is_some(), |line| {
                line.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .truncate()
                        .debug_selector(|| "security.trust.shortcuts".to_owned())
                        .child(strings.trust_shortcuts),
                )
            });
        }
        let busy = self.trust_actions_busy();
        line.when(hidden > 0, |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .debug_selector(|| "security.trust.outside".to_owned())
                    .child(copy::fill(
                        strings.trust_hidden,
                        &[("count", &hidden.to_string())],
                    )),
            )
        })
        .child(
            components::compact_button(strings.trust_clear_selection, Variant::Ghost, metrics)
                .id("security.trust.clear-selection")
                .debug_selector(|| "security.trust.clear-selection".to_owned())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.security.trust.selected.clear();
                    cx.notify();
                })),
        )
        .child(
            components::compact_button_with_state(
                copy::fill(
                    strings.trust_batch_delete,
                    &[("count", &selected.to_string())],
                ),
                Variant::Danger,
                if busy {
                    ControlState::Disabled
                } else {
                    ControlState::Resting
                },
                metrics,
            )
            .id("security.trust.batch-delete")
            .debug_selector(|| "security.trust.batch-delete".to_owned())
            .when(!busy, |btn| {
                btn.on_click(cx.listener(|view, _, _, cx| view.review_trust(None, cx)))
            }),
        )
    }

    fn trust_table(&self, rows: Rows, cx: &mut Context<Self>) -> Div {
        let state = &self.security.trust;
        let weak = cx.entity().downgrade();
        let list = gpui::uniform_list("trust.entries", rows.len(), move |range, _, app| {
            weak.update(app, |view, cx| {
                range
                    .filter_map(|i| rows.get(i).map(|row| view.trust_row(i, row, cx)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .size_full()
        .track_scroll(state.scroll.clone());
        div()
            .relative()
            .flex()
            .flex_1()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .track_focus(&state.focus)
            .overflow_hidden()
            .debug_selector(|| "security.trust.scroll".to_owned())
            .child(list)
            .child(crate::app::scrollbar::for_list(
                "security.trust.scrollbar",
                &state.scroll,
            ))
    }

    fn trust_row(&self, i: usize, row: &Arc<Row>, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let state = &self.security.trust;
        let selected = state.is_selected(row);
        let cursor = state.cursor == Some(i);
        let busy = self.trust_actions_busy();
        let fingerprint = row.entry.fingerprint();
        let accepted = copy::relative_time(
            row.entry.accepted_unix(),
            remote_now(),
            self.workspace.locale(),
        );
        let source = row.source(strings);
        let hint = format!(
            "{}\n{}\n{fingerprint}\n{} · {source}",
            row.server,
            row.entry.algorithm(),
            copy::fill(strings.trust_accepted, &[("date", &accepted)])
        );
        let toggle = row.clone();
        let details = row.clone();
        let remove = row.clone();
        let copied = row.clone();
        let inspect = row.clone();
        let select = components::checkbox_target(selected, metrics)
            .id(("trust.select", i))
            .debug_selector(move || format!("security.trust.select.{i}"))
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                let state = &mut view.security.trust;
                window.focus(&state.focus);
                state.cursor = Some(i);
                state.toggle(&toggle);
                cx.notify();
            }));
        let facts = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_col()
            .line_height(gpui::relative(1.3))
            .gap(metrics.space(spacing::HALF))
            .id(("trust.info", i))
            .tooltip(components::tooltip(hint))
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.body_size())
                            .font_weight(metrics.medium_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(move || format!("security.trust.host.{i}"))
                            .child(security_highlighted(&row.server, &state.query)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(security_highlighted(row.entry.algorithm(), &state.query)),
                    ),
            )
            .child(
                components::copy_on_click(
                    div()
                        .min_w_0()
                        .w_full()
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(move || format!("security.trust.fingerprint.{i}")),
                    fingerprint.to_owned(),
                )
                .child(security_highlighted(fingerprint, &state.query)),
            );
        let origin = div()
            .flex()
            .flex_none()
            .items_center()
            .w(metrics.scale(SOURCE))
            .text_size(metrics.caption_size())
            .text_color(if row.different_local().is_some() {
                Tone::Warning.text()
            } else {
                theme::swatch(palette::TEXT_SECONDARY)
            })
            .id(("trust.source", i))
            .debug_selector(move || format!("security.trust.source.{i}"))
            .when(row.different_local().is_some(), |el| {
                el.tooltip(components::tooltip(strings.trust_conflict_hint))
            })
            .child(div().min_w_0().truncate().child(source));
        let attention = components::Attention {
            selected,
            cursor,
            menu_open: self.trust_menu_target() == Some(row),
        };
        // Like the marks of the files list: in view once the batch has begun.
        let select = components::RevealedActions::new(
            format!("security.trust.mark.{i}"),
            components::ROW_GROUP,
            components::Attention {
                selected: selected || !state.selected.is_empty(),
                ..attention
            },
            div().child(select),
        );
        let controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .child(
                components::icon_only_button(Icon::Info, metrics)
                    .id(("trust.details", i))
                    .debug_selector(move || format!("security.trust.details.{i}"))
                    .tooltip(components::tooltip(strings.trust_details_action))
                    .when(busy, |el| el.opacity(0.5).cursor_default())
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.inspect_trust(details.clone(), cx);
                        }))
                    }),
            )
            .child(
                components::icon_only_button(Icon::Copy, metrics)
                    .id(("trust.copy", i))
                    .debug_selector(move || format!("security.trust.copy.{i}"))
                    .tooltip(components::tooltip(strings.trust_copy_fingerprint))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.copy_text(copied.entry.fingerprint().to_owned(), cx);
                    })),
            )
            .child(
                components::icon_only_button(Icon::Trash, metrics)
                    .id(("trust.delete", i))
                    .debug_selector(move || format!("security.trust.delete.{i}"))
                    .tooltip(components::tooltip(strings.trust_delete_title))
                    .when(busy, |el| el.opacity(0.5).cursor_default())
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.review_trust(Some(remove.clone()), cx);
                        }))
                    }),
            );
        let face = if cursor {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        components::list_row_frame(face, metrics)
            .when(selected, |el| el.bg(theme::swatch(palette::ACCENT_TINT)))
            .h(self.vault_row_height())
            .id(("trust.row", i))
            .debug_selector(move || format!("security.trust.row.{i}"))
            .when(!busy, |el| {
                el.cursor_pointer().on_click(
                    cx.listener(move |view, _, _, cx| view.inspect_trust(inspect.clone(), cx)),
                )
            })
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_trust_menu(i, event.position, window, cx);
                }),
            )
            .child(select)
            .child(facts)
            .child(origin)
            .child(
                div()
                    .flex_none()
                    .min_w_0()
                    .w(metrics.scale(DATE))
                    .truncate()
                    .text_right()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("security.trust.meta.{i}"))
                    .child(accepted),
            )
            .child(components::RevealedActions::new(
                format!("security.trust.actions.{i}"),
                components::ROW_GROUP,
                attention,
                controls,
            ))
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    pub(crate) fn capture_trust_review(
        &mut self,
        scenario: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture_trust_entries(48);
        if matches!(scenario, "conflict" | "details") {
            let local = shellune_storage::HostKey::new(
                "ssh-ed25519",
                format!("SHA256:{}", capture_suffix(19)),
                format!("AAAA{}", capture_suffix(19)),
            )
            .map_err(|error| error.to_string())?;
            self.trust_book
                .accept("web-00.example.com", 22, &local, 1_793_816_000)
                .map_err(|error| error.to_string())?;
            self.security.invalidate_trust_index();
        }
        match scenario {
            "conflict" => self.review_trust(Some(self.visible_trust_rows()[0].clone()), cx),
            "details" => self.inspect_trust(self.visible_trust_rows()[0].clone(), cx),
            "batch" => {
                self.trust_select_matches(false, cx);
                self.review_trust(None, cx);
            }
            "filtered" => {
                self.trust_select_matches(false, cx);
                self.security
                    .trust_search
                    .update(cx, |field, cx| field.set_text("web-1", cx));
                // This fixture is installed in the same frame as the input,
                // before GPUI activates the input's observer.
                self.security.trust.set_query("web-1");
                if self.visible_trust_rows().len() != 10 || self.security.trust.selected.len() != 48
                {
                    return Err("filtered trust selection does not match the input".into());
                }
                return Ok(());
            }
            _ => return Err("unexpected trust fixture".into()),
        }
        if self.security.dialog.is_none() {
            return Err("trust dialog did not open".into());
        }
        Ok(())
    }
}
