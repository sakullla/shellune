//! Switch between tabs, including a split pane found by its own address or program.

use super::super::{TitleSource, tab_accent_mark};
use super::*;
use crate::app::copy::tabs_panes_ux::tabs_panes_ux_for;
use crate::app::layout::Leaf;
use gpui::{Entity, ScrollStrategy, UniformListScrollHandle};
use shellune_core::PaneId;

const VISIBLE_ROWS: usize = 8;

pub(in crate::app::view) struct Switcher {
    pub(in crate::app::view) field: Entity<TextField>,
    query: String,
    selected: Option<TabId>,
    pointer: Option<Point<Pixels>>,
    scroll: UniformListScrollHandle,
}

impl Switcher {
    fn query<'a>(&'a self, cx: &'a App) -> &'a str {
        let field = self.field.read(cx);
        if field.is_composing() {
            &self.query
        } else {
            field.text()
        }
    }
}

struct TabRow {
    index: usize,
    id: TabId,
    name: String,
    accent: Option<TabAccent>,
    panes: usize,
    slot: usize,
    current: bool,
    notices: UnreadNotices,
    target: PaneInfo,
    /// Only move focus inside a tab if the query matched a different pane.
    focus: Option<PaneId>,
}

struct PaneInfo {
    kind: PaneKind,
    protocol: &'static str,
    identity: String,
    target: String,
    state: String,
    tone: Tone,
}

impl ShelluneView {
    pub(crate) fn toggle_tab_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_list.is_some() {
            self.close_tab_list(window, cx);
            return;
        }
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.host_menu = None;
        self.home_menu = None;
        self.session_menu = None;
        self.session_more = None;
        self.files_menu = None;
        self.remember_focus(window, cx);
        let strings = self.strings();
        let field = cx.new(|cx| {
            let mut field = TextField::new(strings.tab_list_search_placeholder, cx);
            field.set_bare(true, cx);
            field
        });
        cx.observe(&field, |view, field, cx| {
            let Some(list) = &mut view.tab_list else {
                return;
            };
            if field != list.field || field.read(cx).is_composing() {
                return;
            }
            let query = field.read(cx).text();
            if list.query != query {
                list.query = query.to_owned();
                list.selected = None;
                list.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
        .detach();
        let layout = self.workspace.layout();
        let selected = layout.active_tab_id();
        let scroll = UniformListScrollHandle::new();
        if let Some(index) = layout
            .tabs()
            .iter()
            .position(|tab| Some(tab.id()) == selected)
        {
            scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
        window.focus(field.read(cx).focus_handle());
        self.tab_list = Some(Switcher {
            field,
            selected,
            scroll,
            query: String::new(),
            pointer: Some(window.mouse_position()),
        });
        cx.notify();
    }

    pub(in crate::app::view) fn close_tab_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_list.take().is_some() {
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn tab_list_open_for_test(&self) -> bool {
        self.tab_list.is_some()
    }

    pub(super) fn tab_list_name(&self, id: SessionId) -> String {
        match self.tab_label(id) {
            (title, TitleSource::Program) => format!("{title} · {}", self.tab_auto_title(id)),
            (title, _) => title,
        }
    }

    fn tab_pane_info(&self, leaf: &Leaf) -> PaneInfo {
        let strings = self.strings();
        let (kind, protocol) = match leaf.target() {
            PaneTarget::Local { .. } => (PaneKind::Local, strings.session_kind_local),
            PaneTarget::Remote { .. } => (PaneKind::Remote, "SSH"),
            PaneTarget::Telnet { .. } => (PaneKind::Telnet, "Telnet"),
            PaneTarget::Serial { .. } => (PaneKind::Serial, strings.session_kind_serial),
            PaneTarget::Rdp { .. } => (PaneKind::Desktop, "RDP"),
            PaneTarget::Vnc { .. } => (PaneKind::Desktop, "VNC"),
        };
        let (identity, detail, _, tone) = self.leaf_identity(leaf);
        let state = match leaf.session().and_then(|id| self.workspace.session(id)) {
            Some(session) => self.session_display_state(session, self.workspace.locale()),
            None if leaf.mark().is_some() => strings.pane_missing_host.to_owned(),
            None => strings.pane_pending.to_owned(),
        };
        PaneInfo {
            kind,
            protocol,
            identity,
            target: detail.unwrap_or_default(),
            state,
            tone: tone.unwrap_or(Tone::Neutral),
        }
    }

    fn tab_rows(&self, query: &str) -> Vec<TabRow> {
        let layout = self.workspace.layout();
        let locale = self.workspace.locale();
        let strings = self.strings();
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut rows = Vec::with_capacity(layout.tabs().len());
        for (index, tab) in layout.tabs().iter().enumerate() {
            let id = tab.id();
            let name = layout
                .anchor_of(index)
                .map(|id| self.tab_list_name(id))
                .unwrap_or_else(|| tab.display_title().to_owned());
            let current = layout.active_tab_id() == Some(id);
            let notices = self.workspace.unread(id);
            let accent = tab.accent();
            let leaves = tab.leaves();
            let panes = leaves.len();
            let active = leaves
                .iter()
                .position(|leaf| Some(leaf.id()) == tab.active_pane())
                .unwrap_or(0);
            let common = if words.is_empty() {
                String::new()
            } else {
                let mut search = vec![tab.custom_title().unwrap_or_default()];
                if let Some(accent) = accent {
                    search.push(copy::tab_accent_label(accent, locale));
                }
                if current {
                    search.push(strings.palette_current);
                }
                if notices.bell {
                    search.push(strings.tab_mark_bell);
                }
                if notices.finished {
                    search.push(strings.tab_mark_finished);
                }
                search.join(" ").to_lowercase()
            };
            // A single pane must satisfy all remaining terms. A host from one
            // split and a status from another must not create a false match.
            let mut order = std::iter::once(active).chain((0..panes).filter(|&i| i != active));
            let found = order.find_map(|slot| {
                let leaf = *leaves.get(slot)?;
                let info = self.tab_pane_info(leaf);
                if !words.is_empty() {
                    let program = leaf
                        .session()
                        .and_then(|session| self.workspace.program_title(session))
                        .unwrap_or_default();
                    let text = [
                        if slot == active { name.as_str() } else { "" },
                        info.identity.as_str(),
                        info.target.as_str(),
                        info.protocol,
                        kind_badge_parts(info.kind, strings).0,
                        info.state.as_str(),
                        program,
                    ]
                    .join(" ")
                    .to_lowercase();
                    if !words
                        .iter()
                        .all(|word| common.contains(word) || text.contains(word))
                    {
                        return None;
                    }
                }
                Some((info, slot, (slot != active).then(|| leaf.id())))
            });
            if let Some((target, slot, focus)) = found {
                rows.push(TabRow {
                    index,
                    id,
                    name,
                    accent,
                    panes,
                    slot: slot + 1,
                    current,
                    notices,
                    target,
                    focus,
                });
            }
        }
        rows
    }

    fn clear_tab_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(list) = &self.tab_list {
            list.field
                .update(cx, |field, cx| field.set_text(String::new(), cx));
            window.focus(list.field.read(cx).focus_handle());
        }
    }

    /// Resolve the stable tab ID at activation. Background closures and reorder
    /// events cannot redirect a click to the tab that inherited this row.
    fn visit_tab_match(
        &mut self,
        id: TabId,
        focus: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .position(|tab| tab.id() == id)
        else {
            return;
        };
        if let Some(pane) = focus {
            if !self.workspace.layout().tabs()[index]
                .leaves()
                .iter()
                .any(|leaf| leaf.id() == pane)
            {
                return;
            }
            self.workspace.layout_mut().focus_pane(pane);
        }
        self.close_tab_list(window, cx);
        self.select_tab(index, window, cx);
    }

    fn remove_listed_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.tab_list.as_ref() else {
            return;
        };
        let rows = self.tab_rows(list.query(cx));
        let Some(pos) = rows.iter().position(|row| row.id == id) else {
            return;
        };
        let next = rows
            .get(pos + 1)
            .or_else(|| pos.checked_sub(1).and_then(|i| rows.get(i)))
            .map(|row| row.id);
        self.close_tab_by_id(id, cx);
        if self.closing.is_some() || !self.workspace.layout().has_tabs() {
            self.close_tab_list(window, cx);
        } else if let Some(list) = self.tab_list.as_mut() {
            list.selected = next;
            list.scroll.scroll_to_item(
                pos.min(rows.len().saturating_sub(2)),
                ScrollStrategy::Center,
            );
            window.focus(list.field.read(cx).focus_handle());
        }
        cx.notify();
    }

    fn rename_listed_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tab_rename(id, window, cx);
    }

    fn tab_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = &self.tab_list else { return };
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() || list.field.read(cx).is_composing() {
            return;
        }
        if key == "escape" {
            self.close_tab_list(window, cx);
            cx.stop_propagation();
            return;
        }
        if !matches!(
            key,
            "up" | "down" | "pageup" | "pagedown" | "enter" | "f2" | "delete"
        ) {
            return;
        }
        // Forward Delete belongs to text editing while any query is present.
        if key == "delete" && (!list.field.read(cx).text().is_empty() || event.is_held) {
            return;
        }
        let rows = self.tab_rows(list.query(cx));
        cx.stop_propagation();
        if rows.is_empty() {
            return;
        }
        let pos = selected_row(&rows, list.selected);
        let item = &rows[pos];
        match key {
            "enter" => self.visit_tab_match(item.id, item.focus, window, cx),
            "f2" => self.rename_listed_tab(item.id, window, cx),
            "delete" => self.remove_listed_tab(item.id, window, cx),
            _ => {
                let next = match key {
                    "up" => palette::step(pos, -1, rows.len()),
                    "down" => palette::step(pos, 1, rows.len()),
                    "pageup" => pos.saturating_sub(VISIBLE_ROWS),
                    _ => (pos + VISIBLE_ROWS).min(rows.len() - 1),
                };
                if let Some(list) = self.tab_list.as_mut() {
                    list.selected = Some(rows[next].id);
                    list.pointer = Some(window.mouse_position());
                    list.scroll.scroll_to_item(
                        next,
                        if next > pos {
                            ScrollStrategy::Bottom
                        } else {
                            ScrollStrategy::Top
                        },
                    );
                }
                cx.notify();
            }
        }
    }
}

fn selected_row(rows: &[TabRow], selected: Option<TabId>) -> usize {
    rows.iter()
        .position(|row| Some(row.id) == selected)
        .unwrap_or(0)
}

impl ShelluneView {
    pub(in crate::app::view) fn tab_list_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let list = self.tab_list.as_ref()?;
        let strings = self.strings();
        let labels = tabs_panes_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        let rows = self.tab_rows(list.query(cx));
        let selected = selected_row(&rows, list.selected);
        let total = self.workspace.layout().tabs().len();
        let count = rows.len();
        let filtering = !list.query(cx).is_empty();
        let number = if filtering {
            format!("{count} / {total}")
        } else {
            total.to_string()
        };
        let tally = div()
            .debug_selector(|| "tabs.list.count".to_owned())
            .text_size(metrics.label_size())
            .text_color(theme::swatch(colors::TEXT_SECONDARY))
            .child(SharedString::from(number));
        let (header, _) = self.modal_header_with_trailing(
            Some(Icon::Layers),
            strings.tab_list_title.to_owned(),
            None,
            Some(tally.into_any_element()),
            "tabs.list.close",
            cx,
            |view, cx| {
                view.tab_list = None;
                view.restore_focus_pending = true;
                cx.notify();
            },
        );
        let clear = filtering.then(|| {
            components::icon_only_button(Icon::Close, metrics)
                .id("tabs.list.clear")
                .debug_selector(|| "tabs.list.clear".to_owned())
                .tooltip(components::tooltip(labels.clear_filter))
                .on_click(cx.listener(|view, _, window, cx| view.clear_tab_filter(window, cx)))
                .into_any_element()
        });
        let state = if list.field.read(cx).focus_handle().is_focused(window) {
            components::ControlState::Focused
        } else {
            components::ControlState::Resting
        };
        let search = div()
            .flex_none()
            .px(metrics.space(spacing::LOOSE))
            .debug_selector(|| "tabs.list.search".to_owned())
            .child(components::search_field(
                list.field.clone().into_any_element(),
                clear,
                None,
                state,
                metrics,
            ));
        // Size the viewport in whole rows so only the results scroll. Keep the
        // search and keyboard actions in place as the selection moves.
        let pitch = row_pitch(metrics);
        let visible = count.clamp(1, VISIBLE_ROWS);
        // Anchor using the unfiltered length. A short list can open near the
        // centre, while long lists reserve space for the full eight rows.
        let height = window.viewport_size().height;
        let extent = pitch * (total.clamp(2, VISIBLE_ROWS) + 3) as f32;
        let top = ((height - extent) / 2.0)
            .min(height * 0.25)
            .max(metrics.space(spacing::BASE));
        let results = if rows.is_empty() {
            div()
                .debug_selector(|| "tabs.list.empty".to_owned())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .h(pitch * 2.5)
                .gap(metrics.space(spacing::TIGHT))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(colors::TEXT_SECONDARY))
                .child(if total == 0 {
                    labels.no_tabs
                } else {
                    strings.tab_list_empty_search
                })
                .when(filtering, |body| {
                    body.child(
                        components::compact_button(
                            labels.clear_filter,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("tabs.list.reset")
                        .debug_selector(|| "tabs.list.reset".to_owned())
                        .on_click(
                            cx.listener(|view, _, window, cx| view.clear_tab_filter(window, cx)),
                        ),
                    )
                })
        } else {
            let scroll = list.scroll.clone();
            let query = list.query(cx).to_owned();
            let results = gpui::uniform_list(
                "tabs.list.results",
                count,
                cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|index| view.tab_row(&rows[index], selected == index, &query, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(scroll.clone())
            .w_full()
            .h_full()
            .min_w_0();
            div()
                .relative()
                .w_full()
                .min_w_0()
                .flex_none()
                .h(pitch * visible as f32)
                .child(results)
                .child(crate::app::scrollbar::for_list("tabs.list.scroll", &scroll))
        };
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .pb(metrics.space(spacing::SNUG))
            .child(search)
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "tabs.list".to_owned())
                    .child(results),
            );
        let hint = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::NARROW))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        let footer = components::modal_footer(metrics)
            .debug_selector(|| "tabs.list.footer".to_owned())
            .justify_start()
            .gap(metrics.space(spacing::BASE))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(colors::TEXT_SECONDARY))
            .when(count > 0, |row| {
                row.child(hint("↑↓", strings.palette_key_move))
                    .child(hint("↵", labels.switch))
                    .child(hint("F2", labels.rename))
                    .when(!filtering, |row| {
                        row.child(hint("Del", strings.tab_menu_close))
                    })
            })
            .child(div().flex_1())
            .child(hint("Esc", strings.palette_key_close));
        let dismiss: components::ModalDismiss =
            Box::new(cx.listener(|view, _: &gpui::MouseDownEvent, window, cx| {
                view.close_tab_list(window, cx)
            }));
        Some(
            self.modal_with(
                window,
                "tabs.list.dialog",
                752.0,
                ModalContent {
                    header,
                    subtitle: None,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                super::super::shell::ModalBehaviour {
                    top: Some(top),
                    dismiss: Some(dismiss),
                    ..Default::default()
                },
            )
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.tab_list_key(event, window, cx)
            })),
        )
    }

    fn tab_row(&self, row: &TabRow, selected: bool, query: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let labels = tabs_panes_ux_for(locale);
        let index = row.index;
        let tab = row.id;
        let focus = row.focus;
        let target = &row.target;
        let (_, _, kind) = kind_badge_parts(target.kind, strings);
        let icon = match target.kind {
            PaneKind::Local => Icon::Terminal,
            PaneKind::Remote | PaneKind::Telnet => Icon::Server,
            PaneKind::Desktop => Icon::Monitor,
            PaneKind::Serial => Icon::Plug,
        };
        let badge = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.control_height())
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(if selected {
                colors::ACCENT_TINT
            } else {
                colors::SURFACE_SUNKEN
            }))
            .child(icons::icon(
                icon,
                metrics.icon_size(),
                theme::swatch(if selected {
                    colors::ACCENT_ON_TINT
                } else {
                    colors::TEXT_SECONDARY
                }),
            ));
        let mut description = vec![target.protocol];
        if !target.target.is_empty() && target.target != row.name {
            description.push(target.target.as_str());
        } else if !target.identity.is_empty()
            && target.identity != row.name
            && !row.name.starts_with(&format!("{} ", target.identity))
        {
            description.push(target.identity.as_str());
        }
        let subline = description.join("  ·  ");
        let jump = crate::app::keymap::tab_jump_action(index + 1)
            .and_then(|spec| self.keymap.label(spec.id));
        let selector = format!("tabs.list.row.{index}");
        let carry = attention_rows(row.notices, strings, metrics, index);
        let title = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(colors::TEXT_PRIMARY))
                    .debug_selector(move || format!("tabs.list.name.{index}"))
                    .child(highlight(&row.name, query)),
            )
            .when(row.current, |title| {
                title.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .text_color(theme::swatch(colors::ACCENT))
                        .text_size(metrics.caption_size())
                        .child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            theme::swatch(colors::ACCENT),
                        ))
                        .child(strings.palette_current),
                )
            })
            .children(carry);
        let subtitle = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(colors::TEXT_SECONDARY))
            .child(
                div()
                    .id(("tabs.list.target", index))
                    .debug_selector(move || format!("tabs.list.target.{index}"))
                    .min_w_0()
                    .truncate()
                    .child(highlight(&subline, query)),
            )
            .when(row.panes > 1, |line| {
                line.child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("tabs.list.panes.{index}"))
                        .text_color(theme::swatch(if focus.is_some() {
                            colors::ACCENT
                        } else {
                            colors::TEXT_SECONDARY
                        }))
                        .child(SharedString::from(copy::fill(
                            if focus.is_some() {
                                labels.matched_pane
                            } else {
                                labels.tab_list_panes
                            },
                            &[
                                ("count", &row.panes.to_string()),
                                ("slot", &row.slot.to_string()),
                            ],
                        ))),
                )
            })
            .when_some(row.accent, |line, accent| {
                line.child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("tabs.list.accent-name.{index}"))
                        .child(copy::tab_accent_label(accent, locale)),
                )
            });
        let tooltip = format!("{}\n{} · {}", row.name, subline, target.state);
        let identity = div()
            .id(("tabs.list.identity", index))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .child(title)
            .child(subtitle)
            .tooltip(components::tooltip(tooltip));
        let status = div()
            .id(("tabs.list.status", index))
            .debug_selector(move || format!("tabs.list.status.{index}"))
            .flex()
            .items_center()
            .flex_none()
            .w(metrics.scale(120.0))
            .gap(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(if target.tone == Tone::Positive {
                theme::swatch(colors::TEXT_SECONDARY)
            } else {
                target.tone.text()
            })
            .tooltip(components::tooltip(target.state.clone()))
            .child(components::status_dot(target.tone, metrics))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(highlight(&target.state, query)),
            );
        let shortcut = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .w(metrics.scale(48.0))
            .children(jump.map(|key| {
                div()
                    .debug_selector(move || format!("tabs.list.jump.{index}"))
                    .child(components::kbd(key, metrics))
            }));
        let actions = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(metrics.space(spacing::HALF))
            .child(
                components::icon_only_button(Icon::Pencil, metrics)
                    .id(("tabs.list.rename", index))
                    .debug_selector(move || format!("tabs.list.rename.{index}"))
                    .tooltip(components::tooltip(strings.tab_menu_rename))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.rename_listed_tab(tab, window, cx);
                    })),
            )
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id(("tabs.list.close", index))
                    .debug_selector(move || format!("tabs.list.close.{index}"))
                    .tooltip(components::tooltip(strings.tab_menu_close))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.remove_listed_tab(tab, window, cx);
                    })),
            );
        let item =
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .relative()
                .flex()
                .items_center()
                .size_full()
                .min_w_0()
                .px(metrics.space(spacing::TIGHT))
                .gap(metrics.space(spacing::SNUG))
                .rounded(metrics.radius_medium())
                .cursor_pointer()
                .when(selected, |item| {
                    item.bg(theme::swatch(colors::SURFACE_SELECTED))
                })
                .on_mouse_move(
                    cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                        if let Some(list) = &mut view.tab_list
                            && list.pointer != Some(event.position)
                        {
                            list.pointer = Some(event.position);
                            if list.selected != Some(tab) {
                                list.selected = Some(tab);
                                cx.notify();
                            }
                        }
                    }),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.visit_tab_match(tab, focus, window, cx)
                }))
                .child(badge.debug_selector(move || format!("tabs.list.kind.{kind}.{index}")))
                .child(identity)
                .child(status)
                .child(shortcut)
                .child(actions)
                .when_some(row.accent, |item, accent| {
                    item.child(div().absolute().left_0().child(tab_accent_mark(
                        accent,
                        metrics,
                        format!("tabs.list.accent.{index}"),
                    )))
                });
        div()
            .h(row_pitch(metrics))
            .w_full()
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::HALF))
            .when(selected, |frame| {
                frame.debug_selector(|| "tabs.list.selected".to_owned())
            })
            .child(item)
    }
}

fn row_pitch(metrics: Metrics) -> Pixels {
    metrics.control_height() + metrics.space(spacing::LOOSE)
}

fn highlight(text: &str, query: &str) -> gpui::StyledText {
    components::highlighted_text(text.to_owned(), palette::highlights(text, query))
}
