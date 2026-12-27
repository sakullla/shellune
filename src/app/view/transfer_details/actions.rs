//! Transfer controls are derived from the current task for both mouse and keyboard.
use super::*;
use shellune_core::OverwriteChoice;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Pause,
    Continue,
    Cancel,
    Keep,
    Rename,
    Replace,
    KeepAll,
    ReplaceAll,
    Resume,
    Restart,
    Reveal,
    Remove,
    Source,
    Target,
    Partial,
}

pub(super) fn recoverable(task: &Transfer) -> bool {
    matches!(
        task.state(),
        TransferState::Failed { .. } | TransferState::Cancelled { .. }
    )
}

fn resume_refused(task: &Transfer) -> bool {
    matches!(
        task.state().failure(),
        Some(TransferFailure::ResumeRefused { .. })
    )
}

fn can_resume(task: &Transfer) -> bool {
    task.resume_hint().is_some() && !resume_refused(task)
}

pub(super) fn partial_path(task: &Transfer) -> Option<&str> {
    task.state()
        .residue()
        .or_else(|| task.resume_hint().map(|hint| hint.partial.as_str()))
}

impl Action {
    pub(super) fn key(self, task: &Transfer) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Continue => "resume_paused",
            Self::Cancel => "cancel",
            Self::Keep => "overwrite.keep",
            Self::Rename => "overwrite.rename",
            Self::Replace => "overwrite.replace",
            Self::KeepAll => "overwrite.keep_all",
            Self::ReplaceAll => "overwrite.replace_all",
            Self::Resume => "resume",
            Self::Restart if can_resume(task) || resume_refused(task) => "restart",
            Self::Restart => "retry",
            Self::Reveal => "reveal",
            Self::Remove => "remove",
            Self::Source => "source.copy",
            Self::Target => "destination.copy",
            Self::Partial => "residue.copy",
        }
    }

    pub(super) fn label(self, task: &Transfer, strings: &Strings, locale: Locale) -> &'static str {
        let zh = locale == Locale::Chinese;
        match self {
            Self::Pause => {
                if zh {
                    "暂停"
                } else {
                    "Pause"
                }
            }
            Self::Continue => {
                if zh {
                    "继续"
                } else {
                    "Continue"
                }
            }
            Self::Cancel => strings.transfers_cancel,
            Self::Keep => strings.transfers_overwrite_keep,
            Self::Rename => copy::inband_for(locale).overwrite_rename,
            Self::Replace => strings.transfers_overwrite_replace,
            Self::KeepAll => copy::ux_for(locale).transfers_overwrite_keep_all,
            Self::ReplaceAll => copy::ux_for(locale).transfers_overwrite_replace_all,
            Self::Resume => strings.transfers_resume,
            Self::Restart if can_resume(task) || resume_refused(task) => strings.transfers_restart,
            Self::Restart => strings.transfers_retry,
            Self::Reveal => strings.transfers_reveal,
            Self::Remove => strings.transfers_remove,
            Self::Source => strings.transfer_source,
            Self::Target => strings.transfer_destination,
            Self::Partial => strings.transfers_residue,
        }
    }

    /// Whether it answers every conflict of the batch at once.
    pub(super) fn whole_batch(self) -> bool {
        matches!(self, Self::KeepAll | Self::ReplaceAll)
    }

    pub(super) fn path(self, task: &Transfer) -> Option<&str> {
        match self {
            Self::Source => Some(task.source()),
            Self::Target => Some(task.destination()),
            Self::Partial => partial_path(task),
            _ => None,
        }
    }
}

impl ShelluneView {
    pub(super) fn task_actions(&self, task: &Transfer, expanded: bool) -> Vec<Action> {
        let mut actions = Vec::with_capacity(8);
        let session = task.session();
        match task.state() {
            TransferState::AwaitingOverwrite { .. }
                if self.transfers.pending_decision(task).is_some() =>
            {
                actions.push(Action::Cancel);
            }
            TransferState::AwaitingOverwrite { .. } => {
                let batch = self.transfers.active_count(session) > 1;
                actions.push(Action::Keep);
                if task.protocol().is_inband() {
                    actions.push(Action::Rename);
                }
                actions.push(Action::Replace);
                if batch {
                    actions.extend([Action::KeepAll, Action::ReplaceAll]);
                }
            }
            TransferState::Running { .. }
            | TransferState::Paused { .. }
            | TransferState::Queued => {
                if task.protocol().resumes()
                    && matches!(task.state(), TransferState::Running { .. })
                {
                    actions.push(Action::Pause);
                } else if matches!(task.state(), TransferState::Paused { .. })
                    && self.transfers.can_transfer(session)
                {
                    actions.push(Action::Continue);
                }
                actions.push(Action::Cancel);
            }
            TransferState::Completed { .. } => {
                if task.direction() == TransferDirection::Download {
                    actions.push(Action::Reveal);
                }
                actions.push(Action::Remove);
            }
            TransferState::Failed { .. } | TransferState::Cancelled { .. } => {
                if self.transfers.can_retry(task) {
                    if can_resume(task) {
                        actions.push(Action::Resume);
                    }
                    actions.push(Action::Restart);
                }
                actions.push(Action::Remove);
            }
        }
        if expanded {
            actions.extend([Action::Source, Action::Target]);
            if partial_path(task).is_some() {
                actions.push(Action::Partial);
            }
        }
        actions
    }

    pub(super) fn run_transfer_action(
        &mut self,
        scope: Scope,
        id: TransferId,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self.transfers.get(id) else {
            return;
        };
        if scope.is_some_and(|s| task.session() != s)
            || !self
                .task_actions(task, self.inspected_transfer(scope) == Some(id))
                .contains(&action)
        {
            return;
        }
        if let Some(cursor) = self
            .transfer_inspection
            .cursors
            .get_mut(&scope)
            .filter(|c| c.id == id)
        {
            cursor.action = None;
        }
        self.run_transfer_choice(id, action, cx);
    }

    /// Runs `action`, unless the task has moved on and no longer offers it.
    pub(super) fn run_transfer_choice(
        &mut self,
        id: TransferId,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self
            .transfers
            .get(id)
            .filter(|task| self.task_actions(task, true).contains(&action))
        else {
            return;
        };
        let session = task.session();
        match action {
            Action::Pause => self.transfer_pause(id, cx),
            Action::Continue => self.transfer_resume_paused(id, cx),
            Action::Cancel => self.transfer_cancel(id, cx),
            Action::Resume => self.transfer_retry(id, cx),
            Action::Restart => self.transfer_restart(id, cx),
            Action::Keep => self.transfer_decide(id, OverwriteChoice::KeepExisting, cx),
            Action::Rename => self.transfer_decide(id, OverwriteChoice::Rename, cx),
            Action::Replace => self.transfer_decide(id, OverwriteChoice::Replace, cx),
            Action::KeepAll => self.transfer_decide_all(session, OverwriteChoice::KeepExisting, cx),
            Action::ReplaceAll => self.transfer_decide_all(session, OverwriteChoice::Replace, cx),
            Action::Remove => {
                if self.transfers.remove_finished(id) {
                    self.sync_transfer_section();
                }
            }
            Action::Reveal => cx.reveal_path(std::path::Path::new(task.destination())),
            Action::Source | Action::Target | Action::Partial => {
                if let Some(path) = action.path(task).map(str::to_owned) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
                    self.toast(Tone::Positive, copy::ux().toast_path_copied, Some(path), cx);
                }
            }
        }
        cx.notify();
    }
}
