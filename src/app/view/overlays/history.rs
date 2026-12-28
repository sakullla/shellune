//! Command history is local to the device. The drawer and modal share one
//! virtual list, selection, preview and set of actions.

use super::*;
use crate::app::components::{Attention, ControlState};
use crate::app::snippets::CommandTarget;
use crate::app::view::drawer::{
    DETAILS_SHARE, drawer_details, drawer_page, drawer_row_height, drawer_status_icon,
    drawer_toolbar,
};
use crate::app::view::shell::PickerItem;
use crate::app::workbench::BottomDrawerTab;
use gpui::{ScrollStrategy, uniform_list};
use shellune_storage::{CommandHistoryEntry, CommandHistorySource};

const HISTORY_HOST_MAX: f32 = 128.0;
const HISTORY_TIME_WIDTH: f32 = 84.0;
const HISTORY_PREVIEW_CHARS: usize = 180;
/// The shortest drawer whose details have room for two lines of buttons.
const DETAILS_TWO_LINES: f32 = 240.0;
const HISTORY_DIALOG_WIDTH: f32 = 960.0;

#[derive(Default)]
pub(super) struct HistoryResults {
    pub(super) indices: Rc<[usize]>,
    /// Remember the logical selection when output from a different pane
    /// appends to history or another window revises the book.
    anchor: Option<CommandHistoryEntry>,
    filters: Option<HistoryFilters>,
    dirty: bool,
    target: Option<CommandTarget>,
}

#[derive(PartialEq, Eq)]
struct HistoryFilters {
    query: String,
    host: Option<(Option<HostId>, String)>,
    failed: bool,
}

/// What the filter menu narrows the history to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryFilter {
    Host,
    Failed,
}

#[derive(Clone)]
struct HistoryChoice {
    indices: Rc<[usize]>,
    row: usize,
    target: Option<CommandTarget>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryAction {
    Select,
    Copy,
    Insert,
    Run,
    AskAi,
    Snippet,
    Note,
    Delete,
}

impl CommandHistoryModal {
    fn choice(&self, row: usize) -> HistoryChoice {
        HistoryChoice {
            indices: self.results.indices.clone(),
            row,
            target: self.results.target.clone(),
        }
    }
}

impl ShelluneView {
    pub(super) fn invalidate_history(&mut self) {
        if let Some(modal) = self.command_history_modal.as_mut() {
            modal.results.dirty = true;
            modal.clear_changed = modal.confirm_clear;
        }
    }

    /// The search field of the open history, which keeps the keyboard for its page.
    pub(in crate::app::view) fn command_history_focus(&self, cx: &App) -> Option<FocusHandle> {
        let modal = self.command_history_modal.as_ref()?;
        Some(modal.search.read(cx).focus_handle().clone())
    }

    fn history_filters(&self, cx: &App) -> Option<HistoryFilters> {
        let modal = self.command_history_modal.as_ref()?;
        let query = if modal.search.read(cx).is_composing() {
            modal
                .results
                .filters
                .as_ref()
                .map_or_else(String::new, |f| f.query.clone())
        } else {
            modal.search.read(cx).text().to_owned()
        };
        Some(HistoryFilters {
            query,
            host: self
                .active
                .filter(|_| modal.current_host_only)
                .map(|id| self.history_identity_for_session(id)),
            failed: modal.failed_only,
        })
    }

    pub(super) fn sync_history_matches(&mut self, cx: &App) {
        let Some(filters) = self.history_filters(cx) else {
            return;
        };
        let Some(modal) = self.command_history_modal.as_mut() else {
            return;
        };
        let changed = modal.results.filters.as_ref() != Some(&filters);
        if !changed && !modal.results.dirty {
            return;
        }
        let entries = self.command_history.entries();
        let indices = self
            .command_history
            .matching_indices(
                &filters.query,
                filters.host.as_ref().map(|(id, _)| *id),
                filters.failed,
            )
            .filter(|&index| {
                // Local shells and unsaved connections both have no HostId.
                let Some((None, label)) = &filters.host else {
                    return true;
                };
                match entries[index].host_label.as_deref() {
                    Some(saved) if Self::is_local_history_label(label) => {
                        Self::is_local_history_label(saved)
                    }
                    Some(saved) => saved == label,
                    None => Self::is_local_history_label(label),
                }
            })
            .collect::<Rc<[_]>>();
        let anchor = modal.results.anchor.as_ref();
        let previous = if changed {
            None
        } else {
            anchor.and_then(|old| indices.iter().position(|&i| entries[i].same_key(old)))
        };
        let selected = if changed {
            0
        } else {
            previous.unwrap_or_else(|| modal.selected.min(indices.len().saturating_sub(1)))
        };
        let moved = selected != modal.selected;
        modal.selected = selected;
        if previous.is_none() {
            modal.preview = gpui::ScrollHandle::new();
        }
        modal.results.anchor = indices.get(selected).map(|&i| entries[i].clone());
        modal.results.indices = indices;
        modal.results.filters = Some(filters);
        modal.results.dirty = false;
        if (changed || moved) && !modal.results.indices.is_empty() {
            modal.scroll.scroll_to_item(selected, ScrollStrategy::Top);
        }
    }

    pub(super) fn select_history(&mut self, index: usize) {
        let Some(modal) = self.command_history_modal.as_mut() else {
            return;
        };
        let Some(&key) = modal.results.indices.get(index) else {
            return;
        };
        let Some(entry) = self.command_history.entries().get(key) else {
            return;
        };
        if index != modal.selected {
            let down = index > modal.selected;
            modal.selected = index;
            modal.results.anchor = Some(entry.clone());
            modal.preview = gpui::ScrollHandle::new();
            modal.scroll.scroll_to_item(
                index,
                if down {
                    ScrollStrategy::Bottom
                } else {
                    ScrollStrategy::Top
                },
            );
        }
    }

    fn history_action(
        &mut self,
        choice: &HistoryChoice,
        action: HistoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.command_history_modal.as_ref() else {
            return;
        };
        if modal.confirm_clear
            || modal.results.dirty
            || !Rc::ptr_eq(&choice.indices, &modal.results.indices)
            || self.history_filters(cx) != modal.results.filters
        {
            cx.notify();
            return;
        }
        let Some(entry) = choice
            .indices
            .get(choice.row)
            .and_then(|&i| self.command_history.entries().get(i))
            .cloned()
        else {
            return;
        };
        let focus = modal.search.read(cx).focus_handle().clone();
        match action {
            HistoryAction::Select => {
                self.select_history(choice.row);
                window.focus(&focus);
            }
            HistoryAction::Insert | HistoryAction::Run => {
                if let Some(reason) = self.command_unavailable(choice.target.as_ref(), cx) {
                    self.toast(Tone::Warning, reason, None, cx);
                    return;
                }
                let Some(pane) = self.active_pane().cloned() else {
                    return;
                };
                let offered = pane.update(cx, |pane, cx| {
                    pane.stage_snippet(&entry.command, action == HistoryAction::Run, cx)
                });
                if matches!(offered, crate::app::terminal::SnippetOffer::Empty) {
                    return;
                }
                self.close_command_history_modal(cx);
            }
            HistoryAction::Copy => self.copy_text(entry.command, cx),
            HistoryAction::AskAi => self.history_ask_ai(
                &entry.command,
                entry.exit_code,
                entry.cwd,
                entry.host_label,
                cx,
            ),
            HistoryAction::Snippet => self.history_save_as_snippet(&entry.command, cx),
            HistoryAction::Note => {
                self.history_save_to_note(&entry.command, entry.host_label.as_deref(), cx)
            }
            HistoryAction::Delete => {
                self.delete_command_history_entry(&entry, cx);
                if self.command_history.is_empty() {
                    window.focus(&focus);
                }
            }
        }
        cx.notify();
    }

    fn command_history_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drawer_menu_open() {
            return;
        }
        let Some(modal) = self.command_history_modal.as_ref() else {
            return;
        };
        if !modal.confirm_clear && modal.search.read(cx).is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let plain = !mods.platform && !mods.control && !mods.alt;
        let in_control = modal.ring.focused_control(window).is_some();
        match key {
            "escape" if plain => self.step_back_command_history(cx),
            "tab" if plain => {
                modal.ring.step("", mods.shift, window);
                cx.notify();
            }
            _ if modal.confirm_clear => {}
            "up" | "down" | "pageup" | "pagedown" if !mods.modified() => {
                let len = modal.results.indices.len();
                if len > 0 {
                    let page = (modal.scroll.0.borrow().base_handle.bounds().size.height
                        / drawer_row_height(self.metrics()))
                    .floor()
                    .max(1.0) as usize;
                    let index = match key {
                        "pageup" => modal.selected.saturating_sub(page),
                        "pagedown" => (modal.selected + page).min(len - 1),
                        _ => palette::step(modal.selected, if key == "down" { 1 } else { -1 }, len),
                    };
                    self.select_history(index);
                    cx.notify();
                }
            }
            "enter" | "space" if in_control => {}
            "enter" => {
                if !event.is_held && !mods.alt {
                    let action = if mods.shift || mods.platform || mods.control {
                        HistoryAction::Run
                    } else {
                        HistoryAction::Insert
                    };
                    let choice = modal.choice(modal.selected);
                    self.history_action(&choice, action, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn clear_history_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = self.command_history_modal.as_mut() {
            modal.current_host_only = false;
            modal.failed_only = false;
            modal.search.update(cx, |field, cx| field.set_text("", cx));
            window.focus(modal.search.read(cx).focus_handle());
            cx.notify();
        }
    }

    fn history_host_text(&self, entry: &CommandHistoryEntry) -> String {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        if let Some(name) = entry
            .host_label
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            && (entry.host_id.is_some() || !Self::is_local_history_label(name))
        {
            return name.to_owned();
        }
        entry
            .host_id
            .map_or_else(|| ops.history_local_shell.to_owned(), |id| id.to_string())
    }

    fn history_list_row(
        &self,
        index: usize,
        entry: &CommandHistoryEntry,
        modal: &CommandHistoryModal,
        can_insert: bool,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let selected = index == modal.selected;
        let choice = modal.choice(index);
        let insert = choice.clone();
        let phrase = modal
            .results
            .filters
            .as_ref()
            .map_or("", |f| f.query.as_str());
        let (icon, tone, name, words) = match entry.exit_code {
            Some(0) => (
                Icon::Check,
                Tone::Positive,
                "ok",
                Some(ops.history_ok.to_owned()),
            ),
            Some(code) => (
                Icon::Close,
                Tone::Danger,
                "failed",
                Some(copy::fill(
                    ops.history_failed,
                    &[("code", &code.to_string())],
                )),
            ),
            None => (Icon::Minimize, Tone::Neutral, "unknown", None),
        };
        let mark = drawer_status_icon(
            ("history.mark", index),
            icon,
            tone,
            words.map(SharedString::from),
            metrics,
        )
        .debug_selector(move || format!("history.mark.{name}.{index}"));
        let host = self.history_host_text(entry);
        let preview: String = entry
            .command
            .split_whitespace()
            .take(HISTORY_PREVIEW_CHARS)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(HISTORY_PREVIEW_CHARS)
            .collect();
        let hits = history_hits(&preview, phrase);
        let host_hits = history_hits(&host, phrase);
        let muted = theme::swatch(colors::TEXT_MUTED);
        let state = if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        components::compact_row_frame(state, false, metrics)
            .id(("history.row", index))
            .debug_selector(move || format!("history.row.{index}"))
            .h(drawer_row_height(metrics))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let action = if event.click_count() == 2 && can_insert {
                        HistoryAction::Insert
                    } else {
                        HistoryAction::Select
                    };
                    this.history_action(&choice, action, window, cx);
                }),
            )
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .debug_selector(move || format!("history.command.{index}"))
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_PRIMARY))
                    .child(components::highlighted_text(preview, hits)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .w(gpui::relative(0.18))
                    .max_w(metrics.scale(HISTORY_HOST_MAX))
                    .debug_selector(move || format!("history.host.{index}"))
                    .text_size(metrics.caption_size())
                    .text_color(muted)
                    .child(components::highlighted_text(host, host_hits)),
            )
            .child(
                div()
                    .flex_none()
                    .w(metrics.scale(HISTORY_TIME_WIDTH))
                    .text_right()
                    .truncate()
                    .debug_selector(move || format!("history.time.{index}"))
                    .text_size(metrics.caption_size())
                    .text_color(muted)
                    .child(SharedString::from(copy::relative_time(
                        entry.executed_unix,
                        now,
                        locale,
                    ))),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(move || format!("history.actions.{index}"))
                    .when(can_insert, |actions| {
                        let insert = components::icon_only_button(Icon::Terminal, metrics)
                            .id(("history.insert", index))
                            .debug_selector(move || format!("history.insert.{index}"))
                            .tooltip(components::tooltip(ops.history_quick_insert))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.history_action(&insert, HistoryAction::Insert, window, cx);
                            }));
                        actions.child(components::RevealedActions::new(
                            format!("history.row.actions.{index}"),
                            components::ROW_GROUP,
                            Attention {
                                selected,
                                ..Attention::default()
                            },
                            div().flex().child(insert),
                        ))
                    }),
            )
    }

    fn history_rows(
        &self,
        modal: &CommandHistoryModal,
        can_insert: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let weak = cx.entity().downgrade();
        let snapshot = modal.results.indices.clone();
        let now = crate::app::remote::now_unix();
        let scroll = modal.scroll.clone();
        let list = uniform_list("history.rows", snapshot.len(), move |range, _, cx| {
            weak.update(cx, |view, cx| {
                let Some(modal) = view
                    .command_history_modal
                    .as_ref()
                    .filter(|m| !m.results.dirty && Rc::ptr_eq(&snapshot, &m.results.indices))
                else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let entry = view.command_history.entries().get(*snapshot.get(index)?)?;
                        Some(view.history_list_row(index, entry, modal, can_insert, now, cx))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .track_scroll(scroll.clone())
        .size_full();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .debug_selector(|| "history.list".to_owned())
            .child(list)
            .child(crate::app::scrollbar::for_list(
                "history.scrollbar",
                &scroll,
            ))
    }

    fn history_preview(
        &self,
        modal: &CommandHistoryModal,
        entry: &CommandHistoryEntry,
        can_insert: bool,
        short: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let phrase = modal
            .results
            .filters
            .as_ref()
            .map_or("", |f| f.query.as_str());
        let host = self.history_host_text(entry);
        let source = match entry.source {
            CommandHistorySource::Manual => ops.history_source_manual,
            CommandHistorySource::Ai => ops.history_source_ai,
            CommandHistorySource::Mcp => ops.history_source_mcp,
        };
        let count = if entry.count == 1 {
            ops.history_once.to_owned()
        } else {
            copy::fill(ops.history_count, &[("count", &entry.count.to_string())])
        };
        let mut detail = vec![host, source.to_owned(), count];
        detail.extend(entry.cwd.iter().filter(|path| !path.is_empty()).cloned());
        let detail = detail.join("  ·  ");
        let summary = div()
            .flex()
            .items_center()
            .flex_none()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(colors::TEXT_SECONDARY))
            .child(
                div()
                    .id("history.details.meta")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .tooltip(components::tooltip(detail.clone()))
                    .child(SharedString::from(detail)),
            )
            .when_some(entry.exit_code, |row, code| {
                let (tone, label) = if code == 0 {
                    (Tone::Positive, ops.history_ok.to_owned())
                } else {
                    (
                        Tone::Danger,
                        copy::fill(ops.history_failed, &[("code", &code.to_string())]),
                    )
                };
                row.child(
                    div()
                        .flex_none()
                        .text_color(tone.text())
                        .child(SharedString::from(label)),
                )
            });
        let scroll = modal.preview.clone();
        let command = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id("history.preview")
                    .debug_selector(|| "history.preview".to_owned())
                    .size_full()
                    .track_scroll(&scroll)
                    .overflow_y_scroll()
                    .pr(metrics.space(spacing::TIGHT))
                    .whitespace_normal()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_PRIMARY))
                    .child(components::highlighted_text(
                        entry.command.clone(),
                        history_hits(&entry.command, phrase),
                    )),
            )
            .child(crate::app::scrollbar::bar("history.preview.scroll", scroll));
        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "history.toolbar".to_owned());
        let index = modal.selected;
        // In the smallest drawer the tools and the two ways to use the command need two
        // lines, and there is height for one: the command's own buttons keep it, beside
        // where they send it. A taller drawer has the tools again.
        let line = [ops.history_insert, ops.history_run_confirm]
            .into_iter()
            .fold(metrics.hit_target() * 5.0, |sum, label| {
                sum + components::segment_reserved_width(label, metrics)
                    + metrics.space(spacing::TIGHT)
            });
        let cramped = can_insert && short && self.bottom_drawer_width() * DETAILS_SHARE < line;
        let target = can_insert.then(|| {
            let target = self.command_destination(modal.results.target.as_ref(), cx);
            div()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(colors::TEXT_SECONDARY))
                .id("history.destination")
                .debug_selector(|| "history.destination".to_owned())
                .tooltip(components::tooltip(target.clone()))
                .child(SharedString::from(target))
        });
        let (beside, above) = if cramped {
            (target, None)
        } else {
            (None, target)
        };
        actions = actions
            .when(cramped, |row| row.flex_nowrap())
            .children(beside.map(|target| target.flex_1()));
        for (enabled, key, action, icon, label) in [
            (
                true,
                "history.copy",
                HistoryAction::Copy,
                Icon::Copy,
                ops.history_copy,
            ),
            (
                self.ai_enabled,
                "history.ask_ai",
                HistoryAction::AskAi,
                Icon::Sparkle,
                wb.history_ask_ai,
            ),
            (
                true,
                "history.save_snippet",
                HistoryAction::Snippet,
                Icon::Star,
                wb.history_save_snippet,
            ),
            (
                self.notes_enabled,
                "history.save_note",
                HistoryAction::Note,
                Icon::File,
                wb.history_save_note,
            ),
            (
                true,
                "history.delete",
                HistoryAction::Delete,
                Icon::Trash,
                ops.history_delete,
            ),
        ] {
            if !enabled || cramped {
                continue;
            }
            let choice = modal.choice(index);
            let button = components::icon_only_button(icon, metrics)
                .id((key, index))
                .debug_selector(move || format!("{key}.{index}"))
                .tooltip(components::tooltip(label))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.history_action(&choice, action, window, cx);
                }));
            actions = actions.child(modal.ring.control(key, ring_room(button), cx));
        }
        if can_insert {
            actions = actions.when(!cramped, |row| row.child(div().flex_1()));
            for (key, label, action, variant, shortcut) in [
                (
                    "history.fill",
                    ops.history_insert,
                    HistoryAction::Insert,
                    Variant::Primary,
                    "Enter",
                ),
                (
                    "history.run",
                    ops.history_run_confirm,
                    HistoryAction::Run,
                    Variant::Secondary,
                    "Shift+Enter",
                ),
            ] {
                let choice = modal.choice(index);
                let button = components::compact_button(label, variant, metrics)
                    .id((key, index))
                    .debug_selector(move || format!("{key}.{index}"))
                    .tooltip(components::tooltip(format!("{label} ({shortcut})")))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.history_action(&choice, action, window, cx);
                    }));
                actions = actions.child(modal.ring.control(key, button, cx));
            }
        }
        drawer_details(metrics)
            .debug_selector(|| "history.details".to_owned())
            .py(metrics.space(spacing::HAIRLINE))
            .pr(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .child(summary)
            .child(command)
            .children(above.map(|target| target.flex_none()))
            .child(actions)
    }

    /// The search and one filter menu. The two filters add up, so each one in force has
    /// a name of its own beside the menu.
    fn history_controls(&self, modal: &CommandHistoryModal, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let ring = &modal.ring;
        ring.field(
            "history.search",
            modal.search.read(cx).focus_handle().clone(),
        );
        let search = div()
            .debug_selector(|| "history.search".to_owned())
            .child(modal.search.clone());
        let mut controls = drawer_toolbar(search, metrics);
        let mut choices = Vec::new();
        if self.active.is_some() {
            choices.push((
                HistoryFilter::Host,
                "history.current_host",
                ops.history_current_host,
                modal.current_host_only,
            ));
        }
        if modal.failed_only
            || self
                .command_history
                .entries()
                .iter()
                .any(|entry| entry.exit_code.is_some_and(|code| code != 0))
        {
            choices.push((
                HistoryFilter::Failed,
                "history.failed_only",
                ops.history_failed_only,
                modal.failed_only,
            ));
        }
        for (filter, _, label, on) in choices.iter().copied() {
            if !on {
                continue;
            }
            let selector = match filter {
                HistoryFilter::Host => "history.current_host.clear",
                HistoryFilter::Failed => "history.failed_only.clear",
            };
            controls = controls.child(self.drawer_filter_chip(
                ring,
                selector,
                label,
                cx,
                move |view, window, cx| view.toggle_history_filter(filter, window, cx),
            ));
        }
        if choices.is_empty() {
            return controls;
        }
        let items = choices
            .iter()
            .map(|(_, selector, label, on)| PickerItem::new(*selector, *label).chosen(*on))
            .collect();
        controls.child(self.drawer_filter(
            ring,
            BottomDrawerTab::History,
            "history.filter",
            modal.current_host_only || modal.failed_only,
            None,
            items,
            move |view, index, window, cx| {
                if let Some((filter, ..)) = choices.get(index) {
                    view.toggle_history_filter(*filter, window, cx);
                }
            },
            cx,
        ))
    }

    fn toggle_history_filter(
        &mut self,
        filter: HistoryFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal) = self.command_history_modal.as_mut() {
            let on = match filter {
                HistoryFilter::Host => &mut modal.current_host_only,
                HistoryFilter::Failed => &mut modal.failed_only,
            };
            *on = !*on;
            window.focus(modal.search.read(cx).focus_handle());
            cx.notify();
        }
    }

    fn history_read_problem(
        &self,
        modal: &CommandHistoryModal,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let reason = self.command_history_read_problem.as_deref()?;
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let text = copy::fill(ops.history_read_problem, &[("reason", reason.trim())]);
        Some(
            components::banner(Tone::Warning, metrics)
                .w_full()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "history.read_problem".to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_PRIMARY))
                        .child(SharedString::from(text)),
                )
                .child(
                    modal
                        .ring
                        .control(
                            "history.read_problem.retry",
                            components::compact_button(
                                ops.history_retry_read,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("history.read_problem.retry"),
                            cx,
                        )
                        .debug_selector(|| "history.read_problem.retry".to_owned())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.retry_command_history_read(cx)),
                        ),
                ),
        )
    }

    fn history_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if self
            .command_history_modal
            .as_ref()
            .is_some_and(|m| m.clear_changed)
        {
            self.cancel_changed_history_clear(cx);
        }
        self.sync_history_matches(cx);
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let target = self.command_target(cx);
        let can_insert = self.command_unavailable(target.as_ref(), cx).is_none();
        let Some(modal) = self.command_history_modal.as_mut() else {
            return div();
        };
        modal.results.target = target;
        if let Some(handle) = modal.focus_pending.take() {
            window.focus(&handle);
        }
        modal.ring.begin();
        let root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "command.history.body".to_owned())
            .gap(metrics.space(spacing::HAIRLINE))
            .capture_key_down(cx.listener(|this, event, window, cx| {
                this.command_history_key(event, window, cx);
            }));
        if modal.confirm_clear {
            let message = if self.command_history_read_problem.is_some() {
                ops.history_read_only_clear
            } else {
                ops.history_clear_confirm_count
            };
            let question = self.dialog_question(
                "history.clear.confirm_bar",
                copy::fill(
                    message,
                    &[("count", &self.command_history.len().to_string())],
                ),
                ("history.clear.confirm", ops.history_clear),
                "history.clear.cancel",
                &self
                    .command_history_modal
                    .as_ref()
                    .expect("open history")
                    .ring,
                cx,
                |this, cx| this.clear_command_history(cx),
                |this, cx| this.ask_clear_command_history(false, cx),
            );
            return root.justify_center().child(question);
        }
        let modal = self.command_history_modal.as_ref().expect("open history");
        let mut controls = self.history_controls(modal, cx);
        let warning = self.history_read_problem(modal, cx);
        let short = self.bottom_drawer_showing(BottomDrawerTab::History)
            && self.bottom_drawer_rendered_height(window) < metrics.scale(DETAILS_TWO_LINES);
        let content = if let Some(entry) = &modal.results.anchor {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .child(self.history_rows(modal, can_insert, cx))
                .child(self.history_preview(modal, entry, can_insert, short, cx))
        } else {
            let filtered = !self.command_history.is_empty();
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap(metrics.space(spacing::TIGHT))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(colors::TEXT_SECONDARY))
                .debug_selector(|| "history.empty".to_owned())
                .child(if filtered {
                    ops.history_no_match
                } else {
                    ops.history_empty
                })
                .when(filtered, |row| {
                    row.child(
                        modal
                            .ring
                            .control(
                                "history.reset",
                                components::compact_button(
                                    ops.history_reset,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id("history.reset"),
                                cx,
                            )
                            .debug_selector(|| "history.reset".to_owned())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_history_filters(window, cx)
                            })),
                    )
                })
        };
        if !self.command_history.is_empty() {
            controls = controls.child(
                modal
                    .ring
                    .control(
                        "history.clear",
                        components::compact_button(ops.history_clear_ask, Variant::Ghost, metrics)
                            .id("history.clear"),
                        cx,
                    )
                    .debug_selector(|| "history.clear".to_owned())
                    .on_click(
                        cx.listener(|this, _, _, cx| this.ask_clear_command_history(true, cx)),
                    ),
            );
        }
        root.child(controls)
            .children(warning)
            .child(content)
            .when(!can_insert, |body| {
                body.child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .truncate()
                        .debug_selector(|| "history.no_terminal".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_SECONDARY))
                        .child(ops.history_no_terminal),
                )
            })
    }

    pub(in crate::app::view) fn command_history_drawer_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        drawer_page(self.metrics())
            .debug_selector(|| "command.history".to_owned())
            .child(self.history_body(window, cx))
    }

    pub(in crate::app::view) fn command_history_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.command_history_modal_blocking() {
            return None;
        }
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let (header, subtitle) = self.modal_header(
            ops.history_title.to_owned(),
            Some(ops.history_subtitle.to_owned()),
            "history.close",
            cx,
            |view, cx| view.close_command_history_modal(cx),
        );
        let body = div()
            .flex()
            .flex_col()
            .h(dialog_list_height(window, self.metrics()))
            .child(self.history_body(window, cx));
        Some(self.modal(
            window,
            "command.history",
            HISTORY_DIALOG_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: None,
            },
        ))
    }
}
