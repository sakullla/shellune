//! Anchored, keyboard-navigable choices shared by chat and notes.
use super::*;
use crate::app::scrollbar;
use gpui::relative;

const MODEL_WIDTH: f32 = 360.;
const ATTACH_WIDTH: f32 = 400.;
const ATTACH_ROWS: f32 = 11.;

enum ChoiceRow {
    Group(usize, SharedString),
    Option(usize, usize),
}

fn choice_rows(items: &[PickerItem], visible: &[usize]) -> Vec<ChoiceRow> {
    let mut rows = Vec::with_capacity(visible.len());
    let mut previous = None;
    for (row, &index) in visible.iter().enumerate() {
        let group = items[index].group.as_ref();
        if previous != group
            && let Some(label) = group
        {
            rows.push(ChoiceRow::Group(row, label.clone()));
        }
        previous = group;
        rows.push(ChoiceRow::Option(row, index));
    }
    rows
}

impl ShelluneView {
    /// [`Self::toggle_picker`] for a drop-down with one value in force: the list opens
    /// with the mark on it, as a native one does.
    pub(crate) fn toggle_select(
        &mut self,
        kind: PickerKind,
        count: usize,
        chosen: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_picker(kind, count, window, cx);
        if let Some(picker) = self.open_picker.as_mut().filter(|open| open.kind == kind) {
            picker.highlight = chosen;
        }
    }

    /// Before a frame is built: drops the list of sign-in methods whose form went away
    /// under it, so the keys do not stay on a list nobody can see.
    pub(crate) fn settle_method_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = self.open_picker.as_ref().is_some_and(|picker| {
            matches!(
                picker.kind,
                PickerKind::HostMethod | PickerKind::QuickMethod | PickerKind::RemoteMethod
            ) && !picker.was_drawn()
        });
        if gone
            && let Some(picker) = self.open_picker.take()
            && picker.focus.is_focused(window)
        {
            self.restore_focus(window, cx);
        }
    }

    /// The picker of `kind`, when it is the open one: a card under the element it is
    /// placed after, over a backdrop that closes it on a press anywhere else. The
    /// caller puts it in a `relative` container right after its trigger.
    pub(crate) fn picker_popover(
        &self,
        kind: PickerKind,
        items: impl Into<Rc<Vec<PickerItem>>>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let picker = self
            .open_picker
            .as_ref()
            .filter(|picker| picker.kind == kind)?;
        picker.drawn.set(true);
        let metrics = self.metrics();
        let strings = copy::shared_for(self.workspace.locale());
        let on_pick: PickHandler = Rc::new(on_pick);
        let items = items.into();
        let searchable = kind.searchable(items.len());
        let query = picker.query.read(cx).text().to_owned();
        let visible = picker_matches(&items, &query);
        #[cfg(test)]
        picker.drawn_rows.replace((
            searchable,
            visible
                .iter()
                .map(|&index| items[index].selector.to_string())
                .collect(),
        ));
        let Ok(marked) = picker.marked_row(&items, &visible) else {
            picker.lost.set(true);
            let view = cx.entity_id();
            cx.defer(move |cx| cx.notify(view));
            return None;
        };
        picker
            .marked
            .replace(marked.map(|row| PickerMark::of(&items, visible[row])));
        let row_height = metrics.compact_control_height();

        let is_model = kind == PickerKind::AiProvider;
        let opens_above = matches!(kind, PickerKind::AiAttach | PickerKind::AiProvider);
        let width = match kind {
            PickerKind::AiAttach => ATTACH_WIDTH,
            PickerKind::AiProvider => MODEL_WIDTH,
            _ => PICKER_WIDTH,
        };
        let rows = if kind == PickerKind::AiAttach {
            ATTACH_ROWS
        } else if kind.is_command_menu() {
            // Every command and heading, as far as the window goes.
            f32::from(u8::try_from(items.len() * 2).unwrap_or(u8::MAX))
        } else {
            PICKER_ROWS
        };
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let height = (self.viewport_height - row_height * 5.).max(row_height);
        let weak = cx.entity().downgrade();
        let draw_entry = {
            let items = items.clone();
            let identity = picker.query.clone();
            let on_pick = on_pick.clone();
            move |row: usize, index: usize| {
                let item = &items[index];
                let selected = marked == Some(row);
                let enabled = item.enabled;
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let ink = theme::swatch(if !enabled {
                    palette::TEXT_MUTED
                } else if item.danger {
                    palette::DANGER
                } else if selected {
                    palette::ACCENT_ON_TINT
                } else {
                    palette::TEXT_PRIMARY
                });
                let tooltip = item.tooltip.clone().or_else(|| {
                    if !kind.uses_list() {
                        return None;
                    }
                    let mut parts = vec![item.label.as_str()];
                    if let Some(detail) = &item.detail {
                        parts.push(detail.as_str());
                    }
                    if let Some((badge, _)) = &item.badge {
                        parts.push(badge.as_str());
                    }
                    Some(parts.join(" · ").into())
                });
                let selector = item.selector.clone();
                let mark = PickerMark::of(&items, index);
                let mut entry =
                    div()
                        .id(mark.element_id())
                        .debug_selector(move || selector.to_string())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .map(|entry| {
                            if item.wraps && !kind.uses_list() {
                                entry.min_h(row_height).py(metrics.space(spacing::HAIRLINE))
                            } else {
                                entry.h(row_height)
                            }
                        })
                        .px(metrics.space(spacing::TIGHT))
                        .rounded(metrics.radius_small())
                        .text_size(metrics.label_size())
                        .text_color(ink)
                        .when(selected && enabled, |entry| {
                            entry.bg(theme::swatch(if item.danger {
                                palette::DANGER_TINT
                            } else {
                                palette::ACCENT_TINT
                            }))
                        })
                        .when(enabled && !selected, |entry| {
                            entry.hover(move |style| style.bg(hover))
                        })
                        .when_some(tooltip, |entry, tip| {
                            entry.tooltip(components::tooltip(tip))
                        })
                        .children(item.icon.map(|icon| {
                            icons::icon(icon, metrics.small_icon_size(), ink).flex_none()
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .map(|label| {
                                    if item.wraps && !kind.uses_list() {
                                        label.flex_1().whitespace_normal()
                                    } else {
                                        label.flex_shrink().truncate()
                                    }
                                })
                                .debug_selector({
                                    let selector = item.selector.clone();
                                    move || format!("{selector}.label")
                                })
                                .child(components::line_text(item.label.clone())),
                        )
                        .children(item.detail.clone().map(|detail| {
                            let selector = item.selector.clone();
                            div()
                                .debug_selector(move || format!("{selector}.detail"))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(detail)
                        }))
                        .when(item.detail.is_none() && !item.wraps, |entry| {
                            entry.child(div().flex_1())
                        })
                        .children(item.badge.clone().map(|(label, tone)| {
                            components::chip_within(label, tone, metrics).max_w(relative(0.36))
                        }))
                        .when(item.chosen, |entry| {
                            entry.child(icons::icon(
                                Icon::Check,
                                metrics.small_icon_size(),
                                theme::swatch(palette::ACCENT),
                            ))
                        });
                if enabled {
                    let items = items.clone();
                    let on_pick = on_pick.clone();
                    let weak = weak.clone();
                    let identity = identity.clone();
                    entry = entry.cursor_pointer().on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |this, cx| {
                            if this
                                .open_picker
                                .as_ref()
                                .is_some_and(|p| p.query == identity)
                            {
                                this.take_pick(&items, &mark, &on_pick, window, cx);
                            }
                        });
                    });
                }
                entry
            }
        };
        let empty = visible.is_empty();
        let choices = choice_rows(&items, &visible);
        let draw = move |choice: &ChoiceRow| match choice {
            ChoiceRow::Group(row, label) => {
                let row = *row;
                div()
                    .debug_selector(move || format!("picker.group.{row}"))
                    .w_full()
                    .min_w_0()
                    .h(row_height)
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(metrics.space(spacing::TIGHT))
                    .when(row > 0, |header| {
                        header
                            .border_t_1()
                            .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    })
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(div().min_w_0().truncate().child(label.clone()))
                    .into_any_element()
            }
            ChoiceRow::Option(row, index) => draw_entry(*row, *index).into_any_element(),
        };
        let list = div().relative().flex_none().w_full().min_w_0();
        let list = if kind.uses_list() && !empty {
            let count = choices.len();
            let h = (row_height * (count as f32).min(rows)).min(height);
            list.child(
                gpui::uniform_list("picker.options", count, move |range, _, _| {
                    choices[range].iter().map(&draw).collect()
                })
                .track_scroll(picker.list_scroll.clone())
                .debug_selector(|| "picker.options".to_owned())
                .w_full()
                .h(h)
                .when(count as f32 > rows, |v| v.pr(metrics.space(spacing::TIGHT))),
            )
            .child(scrollbar::for_list(
                "picker.list.scrollbar",
                &picker.list_scroll,
            ))
        } else {
            list.child(
                div()
                    .id("picker.options")
                    .debug_selector(|| "picker.options".to_owned())
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(px(components::HAIRLINE_WIDTH))
                    .max_h(
                        (row_height * rows + px(components::HAIRLINE_WIDTH) * (rows - 1.0))
                            .min(height),
                    )
                    .overflow_y_scroll()
                    .track_scroll(&picker.scroll)
                    .when(choices.len() as f32 > rows, |v| {
                        v.pr(metrics.space(spacing::TIGHT))
                    })
                    .children(choices.iter().map(&draw)),
            )
            .child(scrollbar::bar("picker.scrollbar", picker.scroll.clone()))
        };
        let none = empty.then(|| {
            div()
                .debug_selector(|| "picker.none".to_owned())
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(if items.is_empty() {
                    strings.picker_empty
                } else {
                    strings.picker_no_match
                })
        });
        let keys_items = items.clone();
        let keys_pick = on_pick.clone();
        let card = components::menu_card("picker.card", metrics)
            .id("picker.card")
            .track_focus(&picker.focus)
            .occlude()
            .w(metrics
                .scale(width)
                .min(self.viewport_width - metrics.space(spacing::BASE)))
            .gap(metrics.space(spacing::HAIRLINE))
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.picker_key(event, &keys_items, &keys_pick, window, cx);
            }))
            .when(is_model, |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(metrics.space(spacing::TIGHT))
                        .debug_selector(|| "ai.model.heading".to_owned())
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(if zh { "切换模型" } else { "Switch model" })
                        .child(div().flex_1())
                        .child(
                            components::compact_button(
                                if zh { "+ 提供商" } else { "+ Provider" },
                                Variant::Ghost,
                                metrics,
                            )
                            .id("ai.model.add")
                            .debug_selector(|| "ai.model.add".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_chat_models(true, window, cx);
                                },
                            )),
                        )
                        .child(
                            components::compact_button(
                                if zh { "管理模型" } else { "Manage models" },
                                Variant::Ghost,
                                metrics,
                            )
                            .id("ai.model.manage")
                            .debug_selector(|| "ai.model.manage".to_owned())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_chat_models(false, window, cx);
                                },
                            )),
                        ),
                )
            })
            .when(searchable, |card| {
                card.child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "picker.search".to_owned())
                        .child(picker.query.clone()),
                )
            })
            .children(none)
            .when(!empty, |card| card.child(list))
            .when(searchable, |card| {
                card.child(
                    div()
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.picker_keys),
                )
            });
        let viewport = gpui::size(self.viewport_width, self.viewport_height);
        let backdrop = gpui::deferred(
            gpui::anchored().position(gpui::Point::default()).child(
                div()
                    .id("picker.backdrop")
                    .debug_selector(|| "picker.backdrop".to_owned())
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                        this.close_picker(window, cx);
                    })),
            ),
        )
        .with_priority(2);
        let floating = gpui::deferred(
            gpui::anchored()
                .when(opens_above, |anchored| {
                    anchored.anchor(gpui::Corner::BottomLeft)
                })
                .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                .child(if opens_above {
                    theme::enter(card, "picker.enter", theme::Enter::Fade)
                } else {
                    components::menu_enter(card, "picker.enter")
                }),
        )
        .with_priority(3);
        Some(
            div()
                .absolute()
                .when(opens_above, |anchor| {
                    anchor.bottom_full().mb(metrics.space(spacing::HALF))
                })
                .when(!opens_above, |anchor| {
                    anchor.top_full().mt(metrics.space(spacing::HALF))
                })
                .left_0()
                .child(backdrop)
                .child(floating)
                .into_any_element(),
        )
    }
}
