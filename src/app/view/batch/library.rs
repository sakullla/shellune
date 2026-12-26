//! Keyboard navigation and confirmation for saved tasks. Every action refers to
//! the selected definition by identity, independently of its current row.

use super::*;
use crate::app::batch::BatchCenterView;
use gpui::FocusHandle;
use shellune_core::BatchTaskId;
use std::cell::OnceCell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftChange {
    Open(BatchTaskId),
    New,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LibraryAction {
    Edit,
    Delete,
    Cancel,
    ConfirmDelete,
    ConfirmChange,
    New,
    Dismiss,
}

#[derive(Default)]
pub(super) struct LibraryUi {
    handles: OnceCell<[FocusHandle; 7]>,
    pub(super) change: Option<DraftChange>,
}

impl LibraryUi {
    fn handle(&self, action: LibraryAction, cx: &gpui::App) -> &FocusHandle {
        &self
            .handles
            .get_or_init(|| std::array::from_fn(|_| cx.focus_handle()))[action as usize]
    }
}

impl ShelluneView {
    pub(super) fn clear_library_prompt(&mut self) {
        self.batch.cancel_delete_saved();
        self.batch.ui.library.change = None;
    }

    fn selected_task_id(&self, cx: &gpui::App) -> Option<BatchTaskId> {
        let filtered = self
            .batch
            .library_filtered(self.batch_library_search.read(cx).text());
        let index = self
            .batch
            .library_selected()
            .min(filtered.len().saturating_sub(1));
        filtered.get(index).map(|task| task.id())
    }

    pub(super) fn unsaved_batch_draft(&self, cx: &gpui::App) -> bool {
        if self.batch.concurrency().is_none() {
            return false;
        }
        let saved = self.batch.library().task(self.batch.task_id());
        if saved.is_none() {
            return self.batch.has_command_draft(cx);
        }
        self.batch.candidate(cx).ok().as_ref() != saved
    }

    pub(super) fn library_button(
        &self,
        button: Stateful<Div>,
        action: LibraryAction,
        id: Option<BatchTaskId>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button
            .track_focus(self.batch.ui.library.handle(action, cx))
            .focus(|style| {
                style
                    .border_1()
                    .border_color(theme::swatch(palette::FOCUS_RING))
            })
            .on_click(cx.listener(move |this, event, window, cx| {
                if matches!(event, gpui::ClickEvent::Mouse(_)) {
                    this.library_action(action, id, window, cx);
                }
            }))
    }

    pub(super) fn library_action(
        &mut self,
        action: LibraryAction,
        id: Option<BatchTaskId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use LibraryAction::*;
        if self.batch.view() != BatchCenterView::Library
            || (id.is_some() && self.selected_task_id(cx) != id)
        {
            return;
        }
        let pending = self.batch.ui.library.change;
        let deleting = self.batch.delete_asked();
        match action {
            Edit | New if pending.is_none() && deleting.is_none() => {
                let change = match (action, id) {
                    (Edit, Some(id))
                        if self.batch.task_id() == id && self.batch.concurrency().is_some() =>
                    {
                        self.batch.show_editor();
                        self.field_focus_pending = Some(self.root_focus.clone());
                        cx.notify();
                        return;
                    }
                    (Edit, Some(id)) => DraftChange::Open(id),
                    (New, _) => DraftChange::New,
                    _ => return,
                };
                if self.unsaved_batch_draft(cx) {
                    self.batch.ui.library.change = Some(change);
                    self.field_focus_pending =
                        Some(self.batch.ui.library.handle(Cancel, cx).clone());
                } else {
                    self.apply_library_change(change, window, cx);
                }
            }
            ConfirmChange if pending.is_some() && deleting.is_none() => {
                if let Some(change) = pending {
                    self.clear_library_prompt();
                    self.apply_library_change(change, window, cx);
                }
            }
            Delete if pending.is_none() && deleting.is_none() => {
                if let Some(id) = id {
                    self.batch.ask_delete_saved(id);
                    self.field_focus_pending =
                        Some(self.batch.ui.library.handle(Cancel, cx).clone());
                }
            }
            ConfirmDelete if id.is_some() && deleting == id => {
                if let Some(id) = id {
                    self.delete_saved_batch(id, cx);
                    self.field_focus_pending = Some(self.root_focus.clone());
                }
            }
            Cancel | Dismiss if pending.is_some() || deleting.is_some() => {
                self.clear_library_prompt();
                self.field_focus_pending = Some(self.root_focus.clone());
            }
            Dismiss => self.dismiss_batch(cx),
            _ => return,
        }
        cx.notify();
    }

    fn apply_library_change(
        &mut self,
        change: DraftChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match change {
            DraftChange::Open(id) => self.edit_saved_batch(id, cx),
            DraftChange::New => self.new_batch_from_templates(window, cx),
        }
    }

    pub(super) fn change_draft_footer(&self, change: DraftChange, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let id = match change {
            DraftChange::Open(id) => Some(id),
            DraftChange::New => None,
        };
        components::modal_footer_noted(
            div()
                .debug_selector(|| "batch.library.replace".into())
                .child(self.batch_label(
                    "Opening another task will discard your unsaved changes.",
                    "打开其他任务将丢弃尚未保存的编辑内容。",
                )),
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .child(
                    self.library_button(
                        components::compact_button(
                            self.batch_label("Keep editing", "保留草稿"),
                            Variant::Secondary,
                            metrics,
                        )
                        .id("batch.library.keep")
                        .debug_selector(|| "batch.library.keep".into()),
                        LibraryAction::Cancel,
                        None,
                        cx,
                    ),
                )
                .child(
                    self.library_button(
                        components::compact_button(
                            self.batch_label("Discard and continue", "丢弃并继续"),
                            Variant::Danger,
                            metrics,
                        )
                        .id("batch.library.discard")
                        .debug_selector(|| "batch.library.discard".into()),
                        LibraryAction::ConfirmChange,
                        id,
                        cx,
                    ),
                ),
            metrics,
        )
    }

    pub(super) fn library_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use LibraryAction::*;
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if mods.alt || mods.control || mods.platform || (mods.shift && key != "tab") {
            return false;
        }
        if !matches!(
            key,
            "up" | "down" | "tab" | "enter" | "space" | "escape" | "f4"
        ) {
            return false;
        }
        let changing = self.batch.ui.library.change.is_some();
        let deleting = self.batch.delete_asked().is_some();
        if key == "escape" && (changing || deleting) {
            self.library_action(Cancel, None, window, cx);
            return true;
        }
        if key == "f4" {
            if !event.is_held {
                self.library_action(New, None, window, cx);
            }
            return true;
        }
        let count = self
            .batch
            .library_filtered(self.batch_library_search.read(cx).text())
            .len();
        if matches!(key, "up" | "down") && count > 0 {
            let current = self.batch.library_selected().min(count - 1);
            let next = crate::app::palette::step(current, if key == "up" { -1 } else { 1 }, count);
            self.batch.select_library_row(next);
            self.clear_library_prompt();
            self.batch_library_scroll
                .scroll_to_item(next, ScrollStrategy::Center);
            if !self
                .batch_library_search
                .read(cx)
                .focus_handle()
                .is_focused(window)
            {
                window.focus(&self.root_focus);
            }
            cx.notify();
            return true;
        }
        let actions: &[LibraryAction] = if changing {
            &[Cancel, ConfirmChange]
        } else if deleting {
            &[Cancel, ConfirmDelete]
        } else if count > 0 {
            &[Edit, Delete, Dismiss, New]
        } else {
            &[Dismiss, New]
        };
        let ui = &self.batch.ui.library;
        if key == "tab" {
            let mut stops = Vec::new();
            if !changing && !deleting && !self.batch.library().tasks().is_empty() {
                stops.push(self.batch_library_search.read(cx).focus_handle().clone());
            }
            stops.extend(actions.iter().map(|action| ui.handle(*action, cx).clone()));
            let next = stops.iter().position(|h| h.is_focused(window)).map_or_else(
                || if mods.shift { stops.len() - 1 } else { 0 },
                |i| crate::app::palette::step(i, if mods.shift { -1 } else { 1 }, stops.len()),
            );
            window.focus(&stops[next]);
            cx.notify();
            return true;
        }
        if key == "enter" || key == "space" {
            let action = actions
                .iter()
                .copied()
                .find(|a| ui.handle(*a, cx).is_focused(window))
                .or_else(|| {
                    (key == "enter" && !changing && !deleting && count > 0).then_some(Edit)
                });
            if let Some(action) = action {
                if !event.is_held {
                    let id = self.selected_task_id(cx);
                    self.library_action(action, id, window, cx);
                }
                return true;
            }
            return key == "enter" && (changing || deleting);
        }
        false
    }
}

impl ShelluneView {
    pub(super) fn batch_read_failure(
        &self,
        surface: BatchCenterView,
        problem: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let (prefix, reason) = if surface == BatchCenterView::Library {
            (
                "batch.library",
                self.batch_label("Couldn’t load saved tasks.", "无法读取已保存的任务。"),
            )
        } else {
            (
                "batch.history",
                self.batch_label("Couldn’t load run history.", "无法读取运行历史。"),
            )
        };
        components::banner(Tone::Danger, metrics)
            .debug_selector(move || format!("{prefix}.file_problem"))
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(format!("{reason} {}", redact_batch_text(problem))),
            )
            .child(
                components::compact_button(
                    self.batch_label("Reload", "重新读取"),
                    Variant::Secondary,
                    metrics,
                )
                .id(SharedString::from(format!("{prefix}.reload")))
                .debug_selector(move || format!("{prefix}.reload"))
                .tooltip(components::tooltip(
                    self.batch_label("Reload (F5)", "重新读取 (F5)"),
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.batch.view() == surface {
                        this.reload_batch_list(cx);
                    }
                })),
            )
    }

    pub(super) fn reload_batch_list(&mut self, cx: &mut Context<Self>) -> bool {
        match self.batch.view() {
            BatchCenterView::Library => {
                self.clear_library_prompt();
                self.batch.clear_problem();
                self.batch.refresh_library();
            }
            BatchCenterView::History => {
                let entry = self.batch.stored_open();
                self.batch.refresh_history();
                if self.batch.history().problem().is_none() {
                    self.batch.close_history_entry();
                    if let Some(id) = entry
                        && self.batch.history().entry(id).is_some()
                    {
                        self.open_stored_batch(id, cx);
                    }
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

pub(super) fn unfinished_hosts(run: &shellune_core::BatchRun) -> usize {
    if !run.state().is_finished() {
        return 0;
    }
    run.hosts()
        .iter()
        .filter(|host| {
            host.state() != HostState::Succeeded && host.first_unfinished_step().is_some()
        })
        .count()
}
