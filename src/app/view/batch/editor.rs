//! Editor validation, focus and intent for a pending maintenance review.

use super::*;
use gpui::FocusHandle;
use shellune_core::{BatchProblem, BatchRunId, BatchTask};
use std::cell::{Cell, OnceCell};

/// Scroll stays put while the same host or task updates. A different item starts
/// at the top even when it happens to occupy the same row of a filtered list.
pub(super) struct ItemScroll<K> {
    selected: Cell<Option<K>>,
    pub(super) scroll: gpui::ScrollHandle,
}

impl<K> Default for ItemScroll<K> {
    fn default() -> Self {
        Self {
            selected: Cell::new(None),
            scroll: gpui::ScrollHandle::default(),
        }
    }
}

impl<K: Copy + Eq> ItemScroll<K> {
    pub(super) fn for_item(&self, key: K) -> gpui::ScrollHandle {
        if self.selected.replace(Some(key)) != Some(key) {
            self.scroll.set_offset(Default::default());
        }
        self.scroll.clone()
    }
}

#[derive(Default)]
pub(crate) struct BatchUi {
    pub(super) scope: OnceCell<FocusHandle>,
    pub(super) library: library::LibraryUi,
    pub(super) library_scroll: gpui::ScrollHandle,
    pub(super) history_list_scroll: gpui::ScrollHandle,
    pub(super) history_detail_scroll: gpui::ScrollHandle,
    pub(super) run_scroll: gpui::ScrollHandle,
    pub(super) review_scroll: gpui::ScrollHandle,
    pub(super) library_commands: ItemScroll<shellune_core::BatchTaskId>,
    pub(super) run_output: ItemScroll<(BatchRunId, HostId, bool)>,
    pub(super) history_output: ItemScroll<(BatchRunId, HostId, bool)>,
    pub(super) run_timeline: ItemScroll<(BatchRunId, HostId)>,
    pub(super) history_timeline: ItemScroll<(BatchRunId, HostId)>,
    pub(super) run_stderr: Option<(BatchRunId, HostId)>,
    pub(super) history_stderr: Option<(BatchRunId, HostId)>,
    pub(super) history_expanded: bool,
    pub(super) review_targets: gpui::ScrollHandle,
    pub(super) invalid: Option<BatchProblem>,
    pub(super) queue_after: Option<BatchRunId>,
    queue_button: OnceCell<FocusHandle>,
}

impl ShelluneView {
    pub(super) fn editor_handle(&self, action: EditorAction, cx: &gpui::App) -> &FocusHandle {
        match action {
            EditorAction::Queue => self.batch.ui.queue_button.get_or_init(|| cx.focus_handle()),
            _ => &self.batch_actions[action as usize],
        }
    }

    pub(super) fn batch_reveal_field(&mut self, handle: FocusHandle) {
        self.batch_editor_reveal.replace(Some(handle.downgrade()));
        self.field_focus_pending = Some(handle);
    }

    pub(super) fn validated_batch_draft(&mut self, cx: &mut Context<Self>) -> Option<BatchTask> {
        self.batch.clear_problem();
        self.batch.ui.invalid = None;
        match self.batch.candidate(cx) {
            Ok(task) => Some(task),
            Err(problem) => {
                let handle = match &problem {
                    BatchProblem::EmptyCommand { step }
                    | BatchProblem::CommandTooLong { step, .. }
                        if !self.batch.is_retry() =>
                    {
                        self.batch
                            .steps()
                            .get(step.saturating_sub(1))
                            .map(|field| field.read(cx).focus_handle().clone())
                    }
                    BatchProblem::ConcurrencyOutOfRange { .. } => self
                        .batch
                        .concurrency()
                        .map(|field| field.read(cx).focus_handle().clone()),
                    BatchProblem::NoTargets | BatchProblem::TooManyTargets { .. } => {
                        self.batch_targets_expanded = true;
                        Some(self.batch_target_search.read(cx).focus_handle().clone())
                    }
                    _ => None,
                };
                if let Some(handle) = handle {
                    self.batch_reveal_field(handle);
                }
                self.batch.ui.invalid = Some(problem);
                self.batch.review = None;
                self.batch.ui.queue_after = None;
                cx.notify();
                None
            }
        }
    }

    pub(super) fn batch_draft_warning(&self, cx: &gpui::App) -> Option<String> {
        // Retire the warning once the exact problem has been corrected. Keep the
        // newly typed text in place until the user submits again.
        self.batch
            .ui
            .invalid
            .as_ref()
            .filter(|problem| self.batch.candidate(cx).as_ref().err() == Some(*problem))
            .map(|problem| self.batch_issue_label(problem))
    }

    pub(super) fn begin_batch_review(
        &mut self,
        task: BatchTask,
        queue_after: Option<BatchRunId>,
        cx: &mut Context<Self>,
    ) {
        self.batch.show_builtin_commands = false;
        self.batch.ui.review_scroll.set_offset(Default::default());
        self.batch.ui.review_targets.set_offset(Default::default());
        self.batch.review = Some(task);
        self.batch.ui.queue_after = queue_after;
        self.field_focus_pending = Some(self.root_focus.clone());
        cx.notify();
    }

    pub(super) fn leave_batch_review(&mut self, cx: &mut Context<Self>) {
        self.batch.review = None;
        self.batch.ui.queue_after = None;
        self.field_focus_pending = Some(self.root_focus.clone());
        cx.notify();
    }

    /// A queued task is tied to the run the user saw. Completing a review must
    /// never silently turn a queue request into immediate execution.
    pub(super) fn queue_batch_task(
        &mut self,
        task: BatchTask,
        after: BatchRunId,
        cx: &mut Context<Self>,
    ) {
        if !self.batch.is_watching() || self.batch.active_run().map(|p| p.run().id()) != Some(after)
        {
            self.batch.set_problem(self.batch_queue_ended_label());
            self.leave_batch_review(cx);
            return;
        }
        if let Some(problem) = self.unavailable_in(task.targets()) {
            self.batch.set_problem(problem);
            self.leave_batch_review(cx);
            return;
        }
        if self.batch.maintenance()
            && (self.batch.review.as_ref() != Some(&task)
                || self.batch.ui.queue_after != Some(after))
        {
            self.begin_batch_review(task, Some(after), cx);
            return;
        }
        self.leave_batch_review(cx);
        if let Ok(pos) = self.batch.enqueue_task(task, true) {
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            let msg = copy::fill(wb.batch_queued_banner, &[("pos", &pos.to_string())]);
            self.toast(Tone::Positive, msg, None, cx);
        }
        cx.notify();
    }
}

impl ShelluneView {
    pub(super) fn batch_scroll_key(
        &self,
        event: &gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::app::batch::BatchCenterView;
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified()
            || !matches!(key, "pageup" | "pagedown" | "home" | "end")
        {
            return false;
        }
        if window.focused(cx).is_some_and(|focus| {
            [
                &self.batch_library_search,
                &self.batch_run_search,
                &self.batch_history_search,
                &self.batch_target_search,
            ]
            .into_iter()
            .chain(self.batch.concurrency())
            .chain(self.batch.name())
            .map(|field| field.read(cx).focus_handle())
            .chain(
                self.batch
                    .steps()
                    .iter()
                    .map(|field| field.read(cx).focus_handle()),
            )
            .any(|handle| handle == &focus)
        }) {
            return false;
        }
        let ui = &self.batch.ui;
        let (inner, outer) = match self.batch.view() {
            BatchCenterView::Editor | BatchCenterView::ActiveRun if self.batch.review.is_some() => {
                (vec![&ui.review_targets], &ui.review_scroll)
            }
            BatchCenterView::Editor => (Vec::new(), &self.batch_editor_scroll),
            BatchCenterView::Library => (vec![&ui.library_commands.scroll], &ui.library_scroll),
            BatchCenterView::ActiveRun => (
                match self.batch.run().and_then(BatchRunPage::selected) {
                    Some(_) => vec![&ui.run_output.scroll, &ui.run_timeline.scroll],
                    None => Vec::new(),
                },
                &ui.run_scroll,
            ),
            BatchCenterView::History if self.batch.stored_open().is_some() => (
                match self.batch.stored_host() {
                    Some(_) => vec![&ui.history_output.scroll, &ui.history_timeline.scroll],
                    None => Vec::new(),
                },
                &ui.history_detail_scroll,
            ),
            BatchCenterView::History => (Vec::new(), &ui.history_list_scroll),
            BatchCenterView::Closed => return false,
        };
        for scroll in inner {
            let before = scroll.offset();
            super::super::scroll_by_key(scroll, key);
            if scroll.offset() != before && !matches!(key, "home" | "end") {
                cx.notify();
                return true;
            }
        }
        super::super::scroll_by_key(outer, key);
        cx.notify();
        true
    }
}
