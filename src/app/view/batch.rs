//! The batch workspace shares one editor, saved task library, live run and history.
//! The run continues while the user browses a different surface.
//!
//! Three properties are visible in the layout rather than only in the model:
//!
//! * the preview names the number of hosts before the commands, because the number is
//!   the part a person has to get right;
//! * a run row says the state of every step, its exit status and its reason, so "which
//!   host failed at which step" is read rather than inferred;
//! * cancel is not drawn as a stop: while the remote command has not ended the page says
//!   cancelling, and the run's own end is what turns it into cancelled.

mod editor;
mod labels;
mod library;
use library::LibraryAction;
use results::{TrustAction, TrustRequest};
mod maintenance;
mod results;
mod targets;
pub(crate) mod templates;
pub(crate) use editor::BatchUi;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, FontWeight, ScrollStrategy, SharedString, Stateful, WeakEntity,
    Window, div, px, uniform_list,
};
use shellune_core::{BatchTarget, FailurePolicy, HostId, HostState, RunState, StepState};

use super::ShelluneView;
use super::shell::{ModalContent, NoticeForm, PickerItem, PickerKind};
use crate::app::batch::{BatchHostFilter, BatchRunPage};
use crate::app::components::{self, ControlState, Variant};
use crate::app::copy::{self, UxStrings};
use crate::app::hosts::SelectionScope;
use crate::app::icons::Icon;
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

#[derive(Clone, Copy)]
enum EditorAction {
    Save,
    Cancel,
    Confirm,
    Back,
    Start,
    Queue,
}

const TWO_COLUMN_MIN_WIDTH: f32 = 900.0;
const INLINE_TABS_MIN_WIDTH: f32 = 700.0;
const SIDEBAR_WIDTH: f32 = 352.0;
const TASK_PREVIEW_MAX_HEIGHT: f32 = 210.0;

/// The tallest the saved tasks and the stored runs grow before they scroll.
const LIST_MAX_HEIGHT: f32 = 320.0;
/// Fixed row height for virtualized saved tasks in the library.
const LIBRARY_ROW_HEIGHT: f32 = 56.0;
/// Fixed row height for virtualized stored runs in history.
const HISTORY_ROW_HEIGHT: f32 = 56.0;
/// The tallest the hosts of a stored run grow before they scroll.
const HOSTS_MAX_HEIGHT: f32 = 160.0;
/// Fixed row height for virtualized hosts in a stored run.
const HISTORY_HOST_ROW_HEIGHT: f32 = 58.0;
/// The height of a stored run's output.
const OUTPUT_HEIGHT: f32 = 140.0;
/// The expanded height of a stored run's output.
const HISTORY_OUTPUT_EXPANDED_HEIGHT: f32 = 320.0;
/// The width of a step's number before its command.
const STEP_NUMBER_WIDTH: f32 = 20.0;
/// The width of the hosts-at-once field.
const CONCURRENCY_WIDTH: f32 = 72.0;
/// The least width of the task name field.
const NAME_MIN_WIDTH: f32 = 160.0;
/// The least width of the history search field before it wraps.
const HISTORY_SEARCH_MIN_WIDTH: f32 = 180.0;
/// The least width of the running hosts column before the output moves under it.
const RUN_HOSTS_MIN_WIDTH: f32 = 320.0;
/// The tallest the running hosts column grows before it scrolls.
const RUN_HOSTS_MAX_HEIGHT: f32 = 300.0;
/// Fixed row height for virtualized hosts in an active run.
const RUN_HOST_ROW_HEIGHT: f32 = 58.0;
/// The least width of the output column of a run.
const RUN_SIDE_MIN_WIDTH: f32 = 300.0;
/// The height of a running host's output.
const RUN_OUTPUT_HEIGHT: f32 = 170.0;
/// The expanded height of a running host's output.
const RUN_OUTPUT_EXPANDED_HEIGHT: f32 = 340.0;

/// The states the history can be narrowed to, in the order the filter lists them.
///
/// A run that is still going is not here: it is the run this window is driving, and it
/// has a surface of its own.
const HISTORY_FILTERS: [RunState; 4] = [
    RunState::Completed,
    RunState::Failed,
    RunState::Cancelled,
    RunState::Interrupted,
];

/// The debug selector of one filter value.
fn history_filter_selector(state: RunState) -> &'static str {
    match state {
        RunState::Completed => "batch.history.filter.completed",
        RunState::Failed => "batch.history.filter.failed",
        RunState::Cancelled => "batch.history.filter.cancelled",
        RunState::Interrupted => "batch.history.filter.interrupted",
        _ => "batch.history.filter.other",
    }
}

/// Removes every credential-shaped word from one sentence of a batch report.
///
/// The session sanitiser knows two shapes: the user information of a URL, and a
/// password-style pair such as password=... A batch reason can also arrive as
/// user:secret@host with no scheme in front of it, because that is how a sign-in failure
/// is often worded. The word in front of the @ is dropped when it holds a colon and the
/// host is kept, so a reader still sees what refused without seeing what was tried.
pub(crate) fn redact_batch_text(text: &str) -> String {
    let cleaned = crate::app::workspace::sanitize_diagnostic(text);
    let mut out = String::with_capacity(cleaned.len());
    let mut rest = cleaned.as_str();
    while let Some(at) = rest.find('@') {
        let (head, tail) = rest.split_at(at);
        let start = head
            .rfind([' ', '\t', '(', '"', '\'', ',', ';'])
            .map_or(0, |index| index + 1);
        let candidate = &head[start..];
        if candidate.contains(':') {
            out.push_str(&head[..start]);
        } else {
            out.push_str(head);
            out.push('@');
        }
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}
/// The diagnostics of one run as text, for a bug report.
///
/// It holds what a reader needs to see what the run did - the identity, the state, the
/// hosts with their addresses, the state and exit status of every step and the reason a
/// step gave - and nothing a person would not paste into a ticket: no password, no
/// passphrase, no key, and no user name. The whole text still goes through
/// [crate::app::workspace::sanitize_diagnostic] before it leaves, because a reason the
/// server chose can be anything at all (R13, R22).
pub(crate) fn batch_diagnostics(run: &shellune_core::BatchRun) -> String {
    let ux = copy::ux();
    let mut text = format!("shellune batch run {}\n", run.id());
    text.push_str(&format!(
        "state: {} · started: {} · hosts: {} · steps: {} · at once: {}\n",
        run_state_text(run.state(), ux),
        run.started_at_unix(),
        run.hosts().len(),
        run.task().steps().len(),
        run.task().concurrency()
    ));
    text.push_str(&format!(
        "task: {}\n",
        run.task().name().unwrap_or("-").to_owned()
    ));
    for host in run.hosts() {
        text.push_str(&format!(
            "host {} {}:{} · {}\n",
            host.target().label(),
            host.target().address(),
            host.target().port(),
            host_state_text(host.state(), ux)
        ));
        for step in host.steps() {
            let exit = step
                .exit()
                .map(|code| {
                    format!(
                        " {}",
                        copy::fill(ux.batch_exit, &[("code", &code.to_string())])
                    )
                })
                .unwrap_or_default();
            let detail = step
                .detail()
                .map(|reason| format!(" · {reason}"))
                .unwrap_or_default();
            text.push_str(&format!(
                "  step {} {}{exit}{detail}\n",
                step.index() + 1,
                step_state_text(step.state(), ux)
            ));
        }
        if let Some(reason) = host.detail() {
            text.push_str(&format!("  host detail: {reason}\n"));
        }
    }
    redact_batch_text(&text)
}

/// Preserves multi-line shell scripts verbatim (normalizing CRLF to LF without flattening
/// newlines with `&&`) so `if/for/heredoc` blocks keep their exact shell semantics (R8).
pub(super) fn command_for_step(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim_matches('\n');
    if trimmed.trim().is_empty() {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Opening, confirming and closing
    // -----------------------------------------------------------------------

    pub(super) fn bind_batch_search(&mut self, cx: &mut Context<Self>) {
        for field in [
            &self.batch_target_search,
            &self.batch_library_search,
            &self.batch_history_search,
            &self.batch_run_search,
        ] {
            let mut query = String::new();
            cx.observe(field, move |view, field, cx| {
                let text = field.read(cx).text();
                if query == text {
                    return;
                }
                query = text.to_owned();
                let scroll = if field == view.batch_target_search {
                    view.batch_target_cursor = 0;
                    &view.batch_target_scroll
                } else if field == view.batch_library_search {
                    view.batch.select_library_row(0);
                    view.clear_library_prompt();
                    &view.batch_library_scroll
                } else if field == view.batch_history_search {
                    view.batch.select_history_row(0);
                    &view.batch_history_scroll
                } else {
                    let selected = view.batch.align_run_host(text);
                    view.reveal_batch_run_host(selected);
                    cx.notify();
                    return;
                };
                scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .detach();
        }
    }

    pub(super) fn open_batch_preview(&mut self, cx: &mut Context<Self>) {
        self.prepare_targets(false, cx);
        self.enter_batch_destination(cx);
    }

    pub(super) fn select_batch_scope(&mut self, scope: SelectionScope, cx: &mut Context<Self>) {
        self.batch.set_scope(scope);
        self.batch_target_cursor = 0;
        self.batch_target_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The runner resolves credentials and addresses from the current book.
    /// Never let a saved task show one endpoint and dial another.
    fn unavailable_target(&self) -> Option<String> {
        self.unavailable_in(self.batch.targets())
    }
    fn unavailable_in(&self, targets: &[BatchTarget]) -> Option<String> {
        let saved: std::collections::HashMap<_, _> = self
            .book
            .hosts()
            .iter()
            .map(|host| (host.id(), host))
            .collect();
        targets.iter().find_map(|target| {
            let reason = match saved.get(&target.host_id()) {
                Some(host)
                    if host.address() != target.address()
                        || host.port().get() != target.port()
                        || host.user() != target.user()
                        || host.jumps() != target.jumps() =>
                {
                    self.batch_label(
                        "The saved destination changed. Review the host and create a new task.",
                        "主机连接信息已更改，请核对后新建任务。",
                    )
                }
                Some(_) if target.jumps().iter().all(|id| saved.contains_key(id)) => return None,
                _ => copy::ux().batch_reason_missing_host,
            };
            Some(format!("{} · {reason}", target.label()))
        })
    }

    /// Confirms the preview and starts the run.
    ///
    /// The routes are built from this window's own book, trust file and credential
    /// store, which is what makes a confirmed batch reach the same servers an
    /// interactive connection does. Nothing here dials: the runner does, one host at a
    /// time, and only after this returns.
    pub(super) fn confirm_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch.view().is_active_run() {
            if let Some(task) = self.batch.review.clone() {
                self.start_batch(Some(task), cx)
            }
            return;
        }
        if !self.batch.is_previewing() {
            return;
        }
        let Some(task) = self.validated_batch_draft(cx) else {
            return;
        };
        if self.batch.review.is_some()
            && let Some(after) = self.batch.ui.queue_after
        {
            self.queue_batch_task(task, after, cx);
            return;
        }
        if self.batch.maintenance() && self.batch.review.as_ref() != Some(&task) {
            self.begin_batch_review(task, None, cx);
            return;
        }
        self.start_batch(None, cx);
    }

    fn check_batch_updates(&mut self, cx: &mut Context<Self>) {
        match self.batch.check_task(cx) {
            Ok(mut task) => {
                task.set_name(Some(
                    self.batch_label("Check updates", "检查更新").to_owned(),
                ));
                self.start_batch(Some(task), cx);
            }
            Err(e) => {
                self.batch.set_problem(e.to_string());
                cx.notify();
            }
        }
    }

    /// Queues the current batch editor definition to run sequentially as soon as the active
    /// batch run finishes (R8).
    pub(super) fn queue_batch_from_editor(&mut self, cx: &mut Context<Self>) {
        if !self.batch.is_previewing() || self.batch.review.is_some() {
            return;
        }
        let Some(after) = self.batch.active_run().map(|p| p.run().id()) else {
            self.batch.set_problem(self.batch_queue_ended_label());
            cx.notify();
            return;
        };
        if let Some(task) = self.validated_batch_draft(cx) {
            self.queue_batch_task(task, after, cx);
        }
    }

    pub(super) fn start_batch(
        &mut self,
        quick: Option<shellune_core::BatchTask>,
        cx: &mut Context<Self>,
    ) {
        let targets = quick
            .as_ref()
            .map_or_else(|| self.batch.targets(), shellune_core::BatchTask::targets);
        if let Some(problem) = self.unavailable_in(targets) {
            self.batch.review = None;
            self.batch.set_problem(problem);
            cx.notify();
            return;
        }
        // A target or jump that remembers its password reads it from the
        // vault: a vault that is locked or still opening is waited for (and
        // unlocked) first, once for the whole run (R2).
        let remembers = targets.iter().any(|target| {
            std::iter::once(target.host_id())
                .chain(target.jumps().iter().copied())
                .any(|id| {
                    self.book.host(id).is_some_and(|host| {
                        (host.remembers_secret() && host.credential_id().is_none())
                            // A proxy password lives in the vault too (R5).
                            || host
                                .proxy()
                                .and_then(shellune_core::ProxyConfig::credential_id)
                                .is_some()
                    })
                })
        });
        if remembers
            && self.security_wait_for_vault(
                quick
                    .as_ref()
                    .map_or(super::security::SecurityPending::Batch, |task| {
                        super::security::SecurityPending::BatchQuick(Box::new(task.clone()))
                    }),
                cx,
            )
        {
            cx.notify();
            return;
        }
        // The run signs in the way a single connection would: a target that
        // names a managed key or a shared password of the vault resolves its
        // body from the same unlocked copy the window holds, and trusts the
        // servers the vault says are trusted (R1, ADR-6).
        let trust = self.effective_trust();
        let (pending, legacy) = self.batch_remembered();
        let routes = crate::app::batch::StoredRoutes::new(&self.book, &trust, self.secrets.clone())
            .with_vault(self.security.content().cloned())
            .with_remembered(pending, legacy)
            .with_security_profile(self.ssh_security_profile());
        let migrations = routes.migrations();
        let factory: std::sync::Arc<dyn shellune_ssh::batch::TransportFactory> =
            std::sync::Arc::new(shellune_ssh::batch::SshTransports::new(
                std::sync::Arc::new(routes),
            ));
        #[cfg(test)]
        let factory = self.batch_test_factory.clone().unwrap_or(factory);
        let result = match quick {
            Some(task) => self.batch.start_task(task, factory, false),
            None => self.batch.confirm(cx, factory),
        };
        if result.is_err() {
            self.batch.review = None;
            cx.notify();
            return;
        }
        self.batch_run_search
            .update(cx, |field, cx| field.set_text("", cx));
        self.batch.ui.run_scroll.set_offset(Default::default());
        self.batch_run_hosts_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        self.batch_output_expanded = false;
        self.batch_started_with(migrations);
        self.hosts.clear_selection();
        self.watch_batch(cx);
        cx.notify();
    }

    /// Offers a retry of the run on screen, as a new preview of the work still owed.
    pub(super) fn retry_batch(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.batch.run().map(|page| page.run().clone()) else {
            return;
        };
        // Review a maintenance retry without replacing an unrelated command draft.
        if self.batch.has_command_draft(cx)
            && run
                .task()
                .steps()
                .iter()
                .all(|step| step.operation().is_some())
        {
            match shellune_core::BatchTask::retry_after(&run) {
                Ok(task) => self.begin_batch_review(task, None, cx),
                Err(problem) => self.batch.set_problem(problem.to_string()),
            }
            cx.notify();
            return;
        }
        match self.batch.open_retry(cx, &run) {
            Ok(()) => self.reset_target_browser(cx),
            Err(problem) => self.batch.set_problem(problem.to_string()),
        }
        cx.notify();
    }

    fn return_from_retry(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.batch.restore_draft() {
            return false;
        }
        self.batch.show_editor();
        self.reset_target_browser(cx);
        self.field_focus_pending = Some(self.root_focus.clone());
        cx.notify();
        true
    }

    /// Puts the panel away.
    pub(super) fn close_batch(&mut self, cx: &mut Context<Self>) {
        if self.return_from_retry(cx) {
            return;
        }
        if self.batch.is_watching() {
            self.batch.show_active_run();
            self.field_focus_pending = Some(self.root_focus.clone());
        } else if self.batch.close() {
            self.restore_focus_pending = true;
            self.leave_batch_destination(cx);
        }
        cx.notify();
    }

    /// Asks the run to stop. The page reports cancelling until the commands have ended.
    pub(super) fn cancel_batch(&mut self, cx: &mut Context<Self>) {
        self.batch.cancel();
        self.watch_batch(cx);
        cx.notify();
    }

    /// Stops starting new steps.
    pub(super) fn pause_batch(&mut self, cx: &mut Context<Self>) {
        self.batch.pause();
        self.watch_batch(cx);
        cx.notify();
    }

    /// Continues a paused run.
    pub(super) fn resume_batch(&mut self, cx: &mut Context<Self>) {
        self.batch.resume();
        self.watch_batch(cx);
        cx.notify();
    }

    /// Keeps asking the run what happened until it has ended.
    ///
    /// The poll is the same shape the connectors use: a timer, then one read of what the
    /// runner reported. It stops when the panel has nothing left to watch.
    pub(super) fn watch_batch(&mut self, cx: &mut Context<Self>) {
        if !self.batch.is_watching() || self.batch_polling {
            return;
        }
        self.batch_polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(crate::app::batch::BATCH_POLL_INTERVAL)
                    .await;
                match this.update(cx, |view, cx| view.poll_batch(cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Reads what the batch runner reported, returning whether to keep watching.
    pub(super) fn poll_batch(&mut self, cx: &mut Context<Self>) -> bool {
        let was_watching = self.batch.is_watching();
        let watching = self.batch.pump();
        let query = self.batch_run_search.read(cx).text();
        if self.batch.run_host_filter().is_some() {
            let before = self.batch.run().and_then(BatchRunPage::selected);
            let row = self.batch.align_run_host(query);
            if self.batch.run().and_then(BatchRunPage::selected) != before {
                self.reveal_batch_run_host(row);
            }
        } else if was_watching
            && !watching
            && query.trim().is_empty()
            && !self.batch_output_expanded
            && self.batch.ui.run_output.scroll.offset().y == px(0.)
            && let Some(row) = self.batch.show_unattended_failure()
        {
            self.reveal_batch_run_host(Some(row));
        }
        if !watching {
            self.batch_polling = false;
            // What the run read from old entries moves into the vault now, as
            // one job (R3).
            self.batch_finished_migrations(cx);
            // The run this window was driving just ended, and its summary was written as
            // it ended. A history page that is already on screen would otherwise keep
            // listing the runs from before it, so staying on it does not mean a stale
            // list: it is re-read once, when the run joins it.
            if was_watching && self.batch.view() == crate::app::batch::BatchCenterView::History {
                self.batch.refresh_history();
            }
            // Start the next queued batch run automatically once the previous run ends (R8).
            if was_watching && let Some(next_task) = self.batch.pop_next_queued() {
                let label = next_task
                    .name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| copy::ux().batch_title.to_owned());
                self.start_batch(Some(next_task), cx);
                if self.batch.is_watching() {
                    let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                    self.toast(
                        Tone::Accent,
                        copy::fill(wb.batch_queue_started, &[("name", &label)]),
                        None,
                        cx,
                    );
                }
                cx.notify();
                // `start_batch` already invoked `watch_batch` (spawning a single polling loop
                // when watching); return `false` so THIS older loop exits without leaking.
                return false;
            }
        }
        cx.notify();
        watching
    }

    // -----------------------------------------------------------------------
    // The task centre: saved tasks, this run, and the stored history
    // (R11, R12, R13)
    // -----------------------------------------------------------------------

    /// Gives the task centre the store the rest of the window uses.
    ///
    /// The library and the history are read from it, so both can be listed before a
    /// preview has ever been opened. Nothing is read here.
    pub(super) fn attach_batch_store(&mut self) {
        let store = shellune_storage::BatchStore::at(self.store.root());
        self.batch.attach_store(store);
    }

    /// Switches the workspace to the first-class non-blocking `Destination::Batch` view,
    /// remembering the previous destination so closing/backgrounding returns cleanly (R2).
    pub(super) fn enter_batch_destination(&mut self, cx: &mut Context<Self>) {
        let current = self.workspace.destination();
        if current != crate::app::nav::Destination::Batch {
            self.batch_return_destination = Some(current);
            self.open_fullscreen_destination(crate::app::nav::Destination::Batch, cx);
        } else {
            cx.notify();
        }
    }

    /// Leaves `Destination::Batch` back to the saved return destination without stopping
    /// any active background run (R2).
    pub(super) fn leave_batch_destination_state(&mut self) -> bool {
        if self.workspace.destination() == crate::app::nav::Destination::Batch {
            let back = self
                .batch_return_destination
                .take()
                .filter(|dest| *dest != crate::app::nav::Destination::Batch)
                .unwrap_or_else(|| {
                    if self.workspace.layout().tabs().is_empty() {
                        crate::app::nav::Destination::Hosts
                    } else {
                        crate::app::nav::Destination::LocalShells
                    }
                });
            self.workspace.select(back);
            return true;
        }
        false
    }

    /// Leaves `Destination::Batch` back to the saved return destination and updates
    /// surface-dependent polling (R2).
    pub(super) fn leave_batch_destination(&mut self, cx: &mut Context<Self>) {
        if self.leave_batch_destination_state() {
            self.monitor_follow_surface(cx);
        }
    }

    /// Opens the saved definitions.
    pub(super) fn open_batch_library(&mut self, cx: &mut Context<Self>) {
        self.clear_library_prompt();
        self.attach_batch_store();
        self.batch.show_library();
        self.enter_batch_destination(cx);
    }

    /// Opens the stored runs of the past.
    pub(super) fn open_batch_history(&mut self, cx: &mut Context<Self>) {
        self.clear_library_prompt();
        self.attach_batch_store();
        self.batch.show_history();
        self.enter_batch_destination(cx);
    }

    /// Switches the task centre to one of its four surfaces.
    ///
    /// Reading the library or the history starts nothing; going back to the run does not
    /// restart it either, because the runner never stopped. A surface that has nothing
    /// to show is refused by the model and the page stays where it is.
    pub(super) fn show_batch_surface(
        &mut self,
        surface: crate::app::batch::BatchCenterView,
        cx: &mut Context<Self>,
    ) {
        use crate::app::batch::BatchCenterView;
        self.clear_library_prompt();
        self.field_focus_pending = Some(self.root_focus.clone());
        match surface {
            BatchCenterView::Library => {
                self.open_batch_library(cx);
                return;
            }
            BatchCenterView::History => {
                self.open_batch_history(cx);
                return;
            }
            BatchCenterView::ActiveRun => {
                if self.batch.show_active_run() {
                    self.enter_batch_destination(cx);
                    return;
                }
            }
            BatchCenterView::Editor => {
                if self.batch.show_editor() {
                    self.enter_batch_destination(cx);
                    return;
                }
            }
            BatchCenterView::Closed => {
                self.batch.hide();
                self.leave_batch_destination(cx);
            }
        }
        cx.notify();
    }

    /// Puts the task centre away.
    ///
    /// The run page of a run that has not ended stays: it is the only place its state is
    /// visible, and leaving it is the background action, which says what it does (R13).
    /// Every other surface is a list or a question, so it goes.
    pub(super) fn dismiss_batch(&mut self, cx: &mut Context<Self>) {
        use crate::app::batch::BatchCenterView;
        if self.batch.template_browser.is_some() {
            self.back_from_template(cx);
            return;
        }
        if self.batch.view() == BatchCenterView::Library
            && (self.batch.ui.library.change.is_some() || self.batch.delete_asked().is_some())
        {
            self.clear_library_prompt();
            self.field_focus_pending = Some(self.root_focus.clone());
            cx.notify();
            return;
        }
        if self.batch.review.is_some() {
            self.leave_batch_review(cx);
            return;
        }
        if self.return_from_retry(cx) {
            return;
        }
        // Only a run that is still going keeps its page. A run that has ended is in the
        // history, so its page can be dropped like any other surface: gating this on
        // "a page exists" would leave a finished run with no way out through Escape or
        // the header's close button.
        if self.batch.is_watching() && self.batch.view() == BatchCenterView::ActiveRun {
            return;
        }
        if self.batch.view() == BatchCenterView::ActiveRun
            && self.batch.has_command_draft(cx)
            && self.batch.show_editor()
        {
            cx.notify();
            return;
        }
        let keep_draft = matches!(
            self.batch.view(),
            BatchCenterView::Library | BatchCenterView::History
        ) && self.unsaved_batch_draft(cx);
        if keep_draft {
            self.batch.close_history_entry();
        }
        if (!keep_draft && self.batch.close()) || self.batch.hide() {
            self.restore_focus_pending = true;
        }
        self.leave_batch_destination(cx);
        cx.notify();
    }

    /// Leaves the run page with the run still going, and says where it came back from.
    pub(super) fn background_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch.hide() {
            self.restore_focus_pending = true;
            self.leave_batch_destination(cx);
            let ux = copy::ux();
            self.toast(
                Tone::Accent,
                ux.batch_run_background,
                Some(ux.batch_run_background_hint.to_owned()),
                cx,
            );
        }
        cx.notify();
    }

    /// Opens one saved definition in the editor under the identity it was saved with.
    pub(super) fn edit_saved_batch(
        &mut self,
        id: shellune_core::BatchTaskId,
        cx: &mut Context<Self>,
    ) {
        if let Err(problem) = self.batch.edit_saved(cx, id) {
            self.batch.set_problem(problem);
        } else {
            self.prepare_targets(true, cx);
        }
        cx.notify();
    }

    /// Deletes one saved definition, after the question was answered.
    pub(super) fn delete_saved_batch(
        &mut self,
        id: shellune_core::BatchTaskId,
        cx: &mut Context<Self>,
    ) {
        if self.batch.delete_asked() != Some(id) {
            return;
        }
        self.batch.clear_problem();
        let outcome = self.batch.delete_saved(id);
        self.batch.clear_delete_asked();
        match outcome {
            Ok(()) => {
                let title = copy::ux().batch_library_deleted.to_owned();
                self.toast(Tone::Positive, title, None, cx);
            }
            Err(problem) => self.batch.set_problem(problem),
        }
        cx.notify();
    }

    /// Saves the definition being edited, without running it.
    pub(super) fn save_batch_draft(&mut self, cx: &mut Context<Self>) {
        let ux = copy::ux();
        // A refusal is already on the page as its problem sentence, so only the success
        // is announced here: what was saved, and that nothing ran.
        if self.validated_batch_draft(cx).is_some() && self.batch.save_draft(cx).is_ok() {
            let title = ux.batch_saved.to_owned();
            self.toast(Tone::Positive, title, None, cx);
        }
        cx.notify();
    }

    /// Opens one stored run's commands, exit statuses and timeline.
    pub(super) fn open_stored_batch(
        &mut self,
        id: shellune_core::BatchRunId,
        cx: &mut Context<Self>,
    ) {
        let query = self.batch_history_search.read(cx).text();
        if let Err(problem) = self.batch.open_history_entry(id, query) {
            self.batch.set_problem(problem);
            cx.notify();
            return;
        }
        self.field_focus_pending = Some(self.root_focus.clone());
        self.batch
            .ui
            .history_detail_scroll
            .set_offset(Default::default());
        self.batch.ui.history_expanded = false;
        self.batch
            .ui
            .history_output
            .scroll
            .set_offset(Default::default());
        self.reveal_stored_host();
        cx.notify();
    }

    pub(super) fn back_to_history_list(&mut self, cx: &mut Context<Self>) {
        self.batch.close_history_entry();
        self.field_focus_pending = Some(self.batch_history_search.read(cx).focus_handle().clone());
        cx.notify();
    }

    fn preview_history_retry(&mut self, id: shellune_core::BatchRunId, cx: &mut Context<Self>) {
        // View filters never restrict the original set of unfinished steps.
        if self.batch.stored_open() != Some(id)
            || !self
                .batch
                .stored_summary()
                .is_some_and(|run| library::unfinished_hosts(run) > 0)
        {
            return;
        }
        match self.batch.retry_saved(cx, id) {
            Ok(()) => {
                self.reset_target_browser(cx);
                self.field_focus_pending = Some(self.root_focus.clone());
            }
            Err(problem) => self.batch.set_problem(problem),
        }
        cx.notify();
    }

    fn set_history_host_filter(&mut self, clear: bool, cx: &mut Context<Self>) {
        let query = if clear {
            String::new()
        } else {
            self.batch.history_host_query.clone()
        };
        let failed = self.batch.history_failed_only;
        self.batch
            .filter_stored_hosts(&query, if clear { failed } else { !failed });
        self.reveal_stored_host();
        cx.notify();
    }

    fn reveal_stored_host(&self) {
        let Some(run) = self.batch.stored_summary() else {
            return;
        };
        let index = run
            .hosts()
            .iter()
            .filter(|h| self.batch.includes_stored_host(h))
            .position(|h| Some(h.target().host_id()) == self.batch.stored_host())
            .unwrap_or_default();
        self.batch_history_hosts_scroll
            .scroll_to_item(index, ScrollStrategy::Center);
    }

    /// Reads one host's output of the stored run that is open.
    pub(super) fn select_stored_host(
        &mut self,
        host: shellune_core::HostId,
        cx: &mut Context<Self>,
    ) {
        if let Err(problem) = self.batch.open_stored_host(host) {
            self.batch.set_problem(problem);
        }
        cx.notify();
    }

    /// Copies the diagnostics of one run, with the credentials taken out.
    ///
    /// The text is the run's own record - the hosts, the states, the exit statuses and
    /// the reasons - passed through the same sanitiser a failed session uses, so a
    /// password that a server echoed back cannot leave the application through it (R13).
    pub(super) fn copy_batch_diagnostics(
        &mut self,
        run: &shellune_core::BatchRun,
        cx: &mut Context<Self>,
    ) {
        let text = batch_diagnostics(run);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        let title = copy::ux().batch_diagnostics_copied.to_owned();
        self.toast(Tone::Positive, title, None, cx);
        cx.notify();
    }

    fn editor_button(
        &self,
        button: Stateful<Div>,
        action: EditorAction,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button
            .track_focus(self.editor_handle(action, cx))
            .focus(|s| {
                s.border_1()
                    .border_color(theme::swatch(palette::FOCUS_RING))
            })
            .on_click(cx.listener(move |this, event, _, cx| {
                // Keyboard activation is handled on key-down. Ignore GPUI's
                // synthesized key-up click, including after a page transition.
                if matches!(event, gpui::ClickEvent::Mouse(_)) {
                    this.editor_action(action, cx);
                }
            }))
    }

    fn editor_action(&mut self, action: EditorAction, cx: &mut Context<Self>) {
        match action {
            EditorAction::Cancel => self.close_batch(cx),
            EditorAction::Save => self.save_batch_draft(cx),
            EditorAction::Confirm | EditorAction::Start => self.confirm_batch(cx),
            EditorAction::Queue => self.queue_batch_from_editor(cx),
            EditorAction::Back => self.leave_batch_review(cx),
        }
    }

    fn editor_field(&self, handle: &gpui::FocusHandle, cx: &Context<Self>) -> Div {
        let reveal = self.batch_editor_reveal.clone();
        let weak = handle.downgrade();
        if reveal.borrow().as_ref() != Some(&weak) {
            return div();
        }
        let scroll = self.batch_editor_scroll.clone();
        let shell = cx.entity_id();
        let margin = self.metrics().space(spacing::TIGHT);
        div().on_children_prepainted(move |children, _, app| {
            let Some(field) = children.first() else {
                return;
            };
            let area = scroll.bounds();
            if area.size.height <= px(0.0) || reveal.borrow().as_ref() != Some(&weak) {
                return;
            }
            reveal.take();
            let mut offset = scroll.offset();
            if field.top() < area.top() {
                offset.y += area.top() - field.top() + margin;
            } else if field.bottom() > area.bottom() {
                offset.y -= field.bottom() - area.bottom() + margin;
            } else {
                return;
            }
            scroll.set_offset(offset);
            app.defer(move |app| app.notify(shell));
        })
    }

    fn editor_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use EditorAction::*;
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if mods.alt || mods.control || mods.platform || !matches!(key, "tab" | "enter" | "space") {
            return false;
        }
        if key != "tab" && mods.shift {
            return false;
        }
        let reviewing = self.batch.review.is_some();
        let mut actions = if reviewing {
            vec![Back, Start]
        } else {
            vec![Save, Cancel]
        };
        if !reviewing && self.batch.target_count() > 0 && self.unavailable_target().is_none() {
            actions.push(if self.batch.is_watching() {
                Queue
            } else {
                Confirm
            });
        }
        if key != "tab" {
            let Some(action) = actions
                .into_iter()
                .find(|a| self.editor_handle(*a, cx).is_focused(window))
            else {
                return false;
            };
            if !event.is_held {
                self.editor_action(action, cx);
            }
            return true;
        }
        let mut stops = Vec::new();
        if !reviewing {
            stops.push(self.batch_target_search.read(cx).focus_handle().clone());
            if !self.batch.is_retry() {
                for (i, field) in self.batch.steps().iter().enumerate() {
                    if self.batch.operation(i).is_none() {
                        stops.push(field.read(cx).focus_handle().clone());
                    }
                }
            }
            for field in [self.batch.concurrency(), self.batch.name()]
                .into_iter()
                .flatten()
            {
                stops.push(field.read(cx).focus_handle().clone());
            }
        }
        stops.extend(actions.iter().map(|a| self.editor_handle(*a, cx).clone()));
        let next = stops.iter().position(|h| h.is_focused(window)).map_or_else(
            || if mods.shift { stops.len() - 1 } else { 0 },
            |i| crate::app::palette::step(i, if mods.shift { -1 } else { 1 }, stops.len()),
        );
        // The footer stays fixed. Bring each field in the scrolling body into
        // view after layout, including a search field just expanded by Tab.
        self.batch_editor_reveal
            .replace((next < stops.len() - actions.len()).then(|| stops[next].downgrade()));
        if !reviewing && next == 0 && !self.batch_targets_expanded {
            self.batch_targets_expanded = true;
            self.field_focus_pending = Some(stops[next].clone());
        } else {
            window.focus(&stops[next]);
        }
        cx.notify();
        true
    }

    /// The keys the task centre's lists read while they are on screen.
    ///
    /// Up and Down move the mark, Enter opens the marked row: a saved task opens in the
    /// editor, a stored run opens its detail. Only the target search field in the
    /// editor consumes these keys, so typing commands keeps the normal field behavior.
    ///
    /// Returns whether the key was spent.
    pub(super) fn batch_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::app::batch::BatchCenterView;
        if self.mcp_focused_banner_stop_with_cx(window, cx).is_some()
            || self.picker_is_open(PickerKind::BatchMore)
        {
            return false;
        }
        if self.batch.template_browser.is_some() {
            return self.template_key(event, window, cx);
        }
        if self.workspace.destination() != crate::app::nav::Destination::Batch {
            return false;
        }
        if let Some(focus) = window.focused(cx)
            && !self.is_page_focus(&focus)
            && !self
                .batch
                .ui
                .scope
                .get()
                .is_some_and(|scope| scope.contains_focused(window, cx))
        {
            return false;
        }
        if !event.keystroke.modifiers.modified()
            && !event.is_held
            && event.keystroke.key == "f5"
            && self.reload_batch_list(cx)
        {
            return true;
        }
        if self.batch_scroll_key(event, window, cx) {
            return true;
        }
        if (self.batch.view() == BatchCenterView::Editor
            || (self.batch.view() == BatchCenterView::ActiveRun && self.batch.review.is_some()))
            && self.editor_key(event, window, cx)
        {
            return true;
        }
        if self.batch.view().is_open()
            && self.batch.review.is_none()
            && !event.keystroke.modifiers.modified()
            && event.keystroke.key == "f6"
        {
            self.batch.close_history_entry();
            self.open_batch_history(cx);
            self.field_focus_pending =
                Some(self.batch_history_search.read(cx).focus_handle().clone());
            return true;
        }
        if !event.keystroke.modifiers.modified() && event.keystroke.key == "f4" {
            match self.batch.view() {
                BatchCenterView::Library => return self.library_key(event, window, cx),
                BatchCenterView::Editor
                    if !self.batch.is_retry() && self.batch.review.is_none() =>
                {
                    self.browse_batch_templates(window, cx)
                }
                _ => return false,
            }
            return true;
        }
        match self.batch.view() {
            BatchCenterView::Editor | BatchCenterView::ActiveRun if self.batch.review.is_some() => {
                false
            }
            BatchCenterView::Editor => self.target_key(event, window, cx),
            BatchCenterView::Library => self.library_key(event, window, cx),
            BatchCenterView::ActiveRun => {
                let query = self.batch_run_search.read(cx).text().to_owned();
                match event.keystroke.key.as_str() {
                    "down" if !event.keystroke.modifiers.modified() => {
                        if let Some(next) = self.batch.step_run_host_filtered(1, &query) {
                            self.batch_run_hosts_scroll
                                .scroll_to_item(next, ScrollStrategy::Center);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    }
                    "up" if !event.keystroke.modifiers.modified() => {
                        if let Some(next) = self.batch.step_run_host_filtered(-1, &query) {
                            self.batch_run_hosts_scroll
                                .scroll_to_item(next, ScrollStrategy::Center);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            }
            BatchCenterView::History => {
                if event.keystroke.modifiers.modified() {
                    return false;
                }
                if let Some(id) = self.batch.stored_open() {
                    return match event.keystroke.key.as_str() {
                        "escape" => {
                            self.back_to_history_list(cx);
                            true
                        }
                        "r" if !event.is_held => {
                            self.preview_history_retry(id, cx);
                            true
                        }
                        "f" if !event.is_held => {
                            self.set_history_host_filter(false, cx);
                            true
                        }
                        "backspace" if !self.batch.history_host_query.is_empty() => {
                            self.set_history_host_filter(true, cx);
                            true
                        }
                        "down" => {
                            if let Some((host, next)) = self.batch.next_stored_host_index(1) {
                                self.select_stored_host(host, cx);
                                self.batch_history_hosts_scroll
                                    .scroll_to_item(next, ScrollStrategy::Center);
                                true
                            } else {
                                false
                            }
                        }
                        "up" => {
                            if let Some((host, next)) = self.batch.next_stored_host_index(-1) {
                                self.select_stored_host(host, cx);
                                self.batch_history_hosts_scroll
                                    .scroll_to_item(next, ScrollStrategy::Center);
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                }
                if event.keystroke.key == "f7" && !event.is_held {
                    let offered = self.batch_history_filters();
                    let next = self
                        .batch
                        .history_filter()
                        .and_then(|state| offered.iter().position(|&item| item == state))
                        .map_or(0, |i| i + 1);
                    self.batch.set_history_filter(offered.get(next).copied());
                    self.batch_history_scroll
                        .scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                    return true;
                }
                let query = self.batch_history_search.read(cx).text().to_owned();
                let visible: Vec<_> = self
                    .batch
                    .history_filtered(&query)
                    .into_iter()
                    .map(crate::app::batch::HistoryEntry::id)
                    .collect();
                let count = visible.len();
                let current = self.batch.history_selected().min(count.saturating_sub(1));
                match event.keystroke.key.as_str() {
                    "down" if count > 0 => {
                        let next = crate::app::palette::step(current, 1, count);
                        self.batch.select_history_row(next);
                        self.batch_history_scroll
                            .scroll_to_item(next, ScrollStrategy::Center);
                        cx.notify();
                        true
                    }
                    "up" if count > 0 => {
                        let next = crate::app::palette::step(current, -1, count);
                        self.batch.select_history_row(next);
                        self.batch_history_scroll
                            .scroll_to_item(next, ScrollStrategy::Center);
                        cx.notify();
                        true
                    }
                    "enter" if count > 0 && !event.is_held => {
                        let index = current.min(count - 1);
                        if let Some(id) = visible.get(index).copied() {
                            self.open_stored_batch(id, cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The active-run notice the top bar draws for the task centre (R1, R2, R11, R13).
    ///
    /// The saved-tasks library entry itself (`topbar.batch`) now lives at the bottom of the
    /// left global activity rail across non-terminal workspaces. This helper surfaces only an
    /// active run driven by this window; in a compact workspace row the run's badge folds onto
    /// the rail's `topbar.batch` button, while in a terminal view (where the rail is hidden)
    /// the active run still keeps its compact icon in the top bar.
    pub(in crate::app) fn batch_topbar_control(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let Some((label, tone)) = self.batch_notice() else {
            return Vec::new();
        };
        let ux = copy::ux();
        let metrics = self.metrics();
        let form = self.topbar_notice_form();
        let rail_shown = self.shows_activity_rail();
        let mut controls = Vec::new();
        let back = cx.listener(|this, _event: &gpui::ClickEvent, _window, cx| {
            if this.batch.show_active_run() {
                this.enter_batch_destination(cx);
            }
        });
        match form {
            NoticeForm::Folded if rail_shown => {}
            NoticeForm::Folded | NoticeForm::Icon => controls.push(
                super::shell::notice_icon(
                    "topbar.batch.active",
                    Icon::Play,
                    tone,
                    format!("{label} · {}", ux.batch_run_background_hint),
                    metrics,
                )
                .on_click(back),
            ),
            NoticeForm::Words => controls.push(
                super::shell::notice_words("topbar.batch.active", label, tone, metrics)
                    .tooltip(components::tooltip(SharedString::from(
                        ux.batch_run_background_hint,
                    )))
                    .on_click(back),
            ),
        }
        controls
    }

    /// What the top row says while this window drives a run: the run's state in words
    /// and its tone (R11, R13). None once the run ended.
    pub(super) fn batch_notice(&self) -> Option<(String, Tone)> {
        let ux = copy::ux();
        let page = self.batch.run()?;
        if page.is_finished() {
            return None;
        }
        let done = page.finished_hosts().to_string();
        let total = page.total_hosts().to_string();
        let label = if page.failed_hosts() > 0 {
            copy::fill(
                ux.batch_indicator_failed,
                &[("failed", &page.failed_hosts().to_string())],
            )
        } else {
            copy::fill(
                ux.batch_indicator_running,
                &[("done", &done), ("total", &total)],
            )
        };
        Some((label, run_state_tone(page.state())))
    }

    // -----------------------------------------------------------------------
    // The dialog
    // -----------------------------------------------------------------------

    /// Modal overlays owned by the task centre (only the short template picker dialog;
    /// the Batch workspace itself renders non-blocking inside `Destination::Batch`, R2).
    pub(super) fn batch_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        self.batch
            .template_browser
            .as_ref()
            .map(|browser| self.template_dialog(browser, window, cx))
    }

    fn batch_sheet_width(&self) -> gpui::Pixels {
        self.viewport_width
            - self.workbench_left_inline_width()
            - self.metrics().space(super::SESSION_SHEET_GUTTER)
    }

    fn batch_has_columns(&self) -> bool {
        self.batch_sheet_width() >= self.metrics().scale(TWO_COLUMN_MIN_WIDTH)
    }

    fn batch_inline_tabs(&self) -> bool {
        self.batch_sheet_width() >= self.metrics().scale(INLINE_TABS_MIN_WIDTH)
    }

    /// Renders the non-blocking Batch workspace (`Destination::Batch`) inside the
    /// workspace inset sheet (R2).
    pub(super) fn batch_workspace_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        use crate::app::batch::BatchCenterView;
        let surface = match self.batch.view() {
            BatchCenterView::Editor => self.batch_preview_dialog(window, cx),
            BatchCenterView::ActiveRun => self.batch_run_dialog(window, cx),
            BatchCenterView::History => self.batch_history_dialog(window, cx),
            BatchCenterView::Library | BatchCenterView::Closed => {
                self.batch_library_dialog(window, cx)
            }
        };
        let scope = self.batch.ui.scope.get_or_init(|| cx.focus_handle());
        let surface = surface.id("batch.workspace.scope").track_focus(scope);
        super::workspace_inset_sheet(surface, Some("batch.workspace.sheet"), self.metrics())
    }

    /// Non-blocking workspace card for Batch surfaces preserving all header/body/footer
    /// layout and debug selectors without dimming the rest of the window (R2).
    pub(super) fn batch_workspace_card(
        &self,
        selector: &'static str,
        content: ModalContent,
        scroll: gpui::ScrollHandle,
    ) -> Div {
        let body_selector = format!("{selector}.body");
        let bar = SharedString::from(format!("{selector}.scroll"));
        let body = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id(SharedString::from(body_selector.clone()))
                    .debug_selector(move || body_selector.clone())
                    .track_scroll(&scroll)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(content.subtitle)
                    .child(content.body),
            )
            .child(crate::app::scrollbar::bar(bar, scroll));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(super::PAGE_FLOOR))
            .debug_selector(move || selector.to_owned())
            .child(content.header)
            .child(body)
            .children(content.footer.map(|footer| {
                footer
                    .flex_none()
                    .w_full()
                    .debug_selector(move || format!("{selector}.footer"))
            }))
    }

    /// The head of every surface of the page: its title, what a search or a filter found,
    /// the switch where it fits, the "⋯" and the way out (R7).
    ///
    /// `run` is the run whose diagnostics the "⋯" copies. A run that failed has that
    /// command in its footer instead.
    fn batch_page_header(
        &self,
        title: &'static str,
        found: Option<(usize, usize)>,
        run: Option<&shellune_core::BatchRun>,
        close: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let more = run.filter(|run| !run_failed(run)).map(|run| {
            let id = run.id();
            let kind = PickerKind::BatchMore;
            let open = self.picker_is_open(kind);
            let button = components::toggle_icon_button(Icon::More, open, metrics)
                .id("batch.more")
                .debug_selector(|| "batch.more".to_owned())
                .when(!open, |button| {
                    button.tooltip(components::tooltip(ux.home_card_more))
                })
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.toggle_picker(kind, 1, window, cx);
                }));
            div()
                .relative()
                .flex_none()
                .child(components::tab_button(button))
                .children(self.picker_popover(
                    kind,
                    vec![
                        PickerItem::new("batch.more.diagnostics", ux.batch_diagnostics_copy)
                            .icon(Icon::Copy),
                    ],
                    move |this, _index, _window, cx| {
                        let run = this
                            .batch
                            .run()
                            .map(BatchRunPage::run)
                            .into_iter()
                            .chain(this.batch.stored_summary())
                            .find(|run| run.id() == id)
                            .cloned();
                        if let Some(run) = run {
                            this.copy_batch_diagnostics(&run, cx);
                        }
                    },
                    cx,
                ))
        });
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .when(self.batch_inline_tabs(), |actions| {
                actions.child(self.batch_surface_switch(cx))
            })
            .children(more)
            .child(self.batch_page_close(close, cx, Self::dismiss_batch));
        components::page_header(
            title,
            found.map(|(found, total)| {
                components::page_count(format!("{found} / {total}"), metrics).into_any_element()
            }),
            Some(actions.into_any_element()),
            metrics,
        )
    }

    fn batch_page_close(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
        close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        components::icon_only_button(Icon::Close, self.metrics())
            .id(id)
            .debug_selector(move || id.to_owned())
            .tooltip(components::tooltip(copy::ux().tool_close))
            .on_click(cx.listener(move |this, _event, _window, cx| close(this, cx)))
    }

    /// How many saved tasks the search found, of how many; `None` without a search.
    fn batch_library_count(&self, cx: &Context<Self>) -> Option<(usize, usize)> {
        let query = self.batch_library_search.read(cx).text();
        (!query.trim().is_empty()).then(|| {
            (
                self.batch.library_filtered(query).len(),
                self.batch.library().tasks().len(),
            )
        })
    }

    /// The same of the stored runs, while their list is shown.
    fn batch_history_count(&self, cx: &Context<Self>) -> Option<(usize, usize)> {
        let query = self.batch_history_search.read(cx).text();
        let narrowed = !query.trim().is_empty() || self.batch.history_filter().is_some();
        (narrowed && self.batch.stored_summary().is_none()).then(|| {
            (
                self.batch.history_filtered(query).len(),
                self.batch.history().entries().len(),
            )
        })
    }

    /// The same of the hosts of the run.
    fn batch_run_count(&self, page: &BatchRunPage, cx: &Context<Self>) -> Option<(usize, usize)> {
        let query = self.batch_run_search.read(cx).text();
        let filter = self.batch.run_host_filter();
        (!query.trim().is_empty() || filter.is_some())
            .then(|| (page.matching_hosts(filter, query).len(), page.total_hosts()))
    }

    /// The states the history can be narrowed to now: those a stored run ended in.
    fn batch_history_filters(&self) -> Vec<RunState> {
        HISTORY_FILTERS
            .into_iter()
            .filter(|&state| self.batch.history_has(state))
            .collect()
    }

    /// The switch between the four surfaces, drawn at the top of each of them.
    ///
    /// The run and the definition being edited are offered only when they exist: a
    /// switch to a page that has nothing to show would be a dead end. Everything here is
    /// a pointer target the size of a control and a keyboard stop in the lists, so the
    /// centre is reachable without a mouse (R4).
    fn batch_surface_switch(&self, cx: &mut Context<Self>) -> Div {
        use crate::app::batch::BatchCenterView;
        let ux = copy::ux();
        let metrics = self.metrics();
        let current = self.batch.view();
        let mut segments = components::segmented(metrics);
        let entries = [
            (
                BatchCenterView::Library,
                ux.batch_switch_library,
                "batch.switch.library",
                true,
            ),
            (
                BatchCenterView::Editor,
                ux.batch_switch_editor,
                "batch.switch.editor",
                self.batch.concurrency().is_some(),
            ),
            (
                BatchCenterView::ActiveRun,
                ux.batch_switch_run,
                "batch.switch.run",
                self.batch.has_active_run(),
            ),
            (
                BatchCenterView::History,
                ux.batch_switch_history,
                "batch.switch.history",
                true,
            ),
        ];
        for (surface, label, id, available) in entries {
            if !available {
                continue;
            }
            let selected = current == surface;
            segments = segments.child(
                components::segment(label, selected, metrics)
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .when(surface == BatchCenterView::History, |segment| {
                        segment.tooltip(components::tooltip(format!("{label} · F6")))
                    })
                    .when(!selected, |segment| {
                        segment.cursor_pointer().on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.show_batch_surface(surface, cx);
                            },
                        ))
                    }),
            );
        }
        let queued = self.batch.queued_runs().len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "batch.switch".to_owned())
            .child(segments)
            .when(queued > 0, |row| {
                let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                row.child(
                    components::status_words(
                        copy::fill(wb.batch_queued_count, &[("count", &queued.to_string())]),
                        Tone::Accent,
                        metrics,
                    )
                    .debug_selector(|| "batch.queue.badge".to_owned()),
                )
            })
    }

    fn batch_queue_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let queued = self.batch.queued_runs();
        if queued.is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let ux = copy::ux();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .pt(metrics.space(spacing::SNUG))
            .debug_selector(|| "batch.queue".to_owned())
            .child(components::section_label(wb.batch_queue_heading, metrics));
        for (idx, task) in queued.iter().enumerate() {
            let name = task.name().filter(|n| !n.trim().is_empty()).map_or_else(
                || {
                    task.steps()
                        .first()
                        .and_then(|s| s.command().lines().next())
                        .map(redact_batch_text)
                        .unwrap_or_else(|| ux.batch_untitled.to_owned())
                },
                str::to_owned,
            );
            let meta = labels::task_meta(ux, task.targets().len(), task.steps().len());
            let task_id = task.id();
            let run_id = self.batch.active_run().map(|page| page.run().id());
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(move || format!("batch.queue.item.{idx}"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(format!(
                                "#{} · {name} ({meta})",
                                idx + 1
                            ))),
                    )
                    .child(
                        components::compact_button(wb.batch_queue_remove, Variant::Ghost, metrics)
                            .id(SharedString::from(format!(
                                "batch.queue.remove.{run_id:?}.{idx}.{task_id}"
                            )))
                            .debug_selector(move || format!("batch.queue.remove.{idx}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.batch.active_run().map(|page| page.run().id()) == run_id
                                    && this
                                        .batch
                                        .queued_runs()
                                        .get(idx)
                                        .map(shellune_core::BatchTask::id)
                                        == Some(task_id)
                                {
                                    this.batch.remove_queued(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        Some(section)
    }

    /// The saved definitions: what is written down, what can be edited, and what goes.
    fn batch_library_dialog(&self, _window: &Window, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let wide = self.batch_has_columns();
        let header = self.batch_page_header(
            ux.batch_library_title,
            self.batch_library_count(cx),
            None,
            "batch.library.close",
            cx,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .px(metrics.space(components::PAGE_MARGIN))
            .pb(metrics.space(components::PAGE_MARGIN))
            .when(!self.batch_inline_tabs(), |el| {
                el.child(self.batch_surface_switch(cx))
            });
        if let Some(problem) = self.batch.problem() {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "batch.library.problem".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(redact_batch_text(problem))),
            );
        }
        if let Some(problem) = self.batch.library().problem() {
            body = body.child(self.batch_read_failure(
                crate::app::batch::BatchCenterView::Library,
                problem,
                cx,
            ));
        }
        let all_tasks = self.batch.library().tasks();
        if all_tasks.is_empty() && self.batch.library().problem().is_none() {
            body = body.child(
                components::empty_state(
                    Icon::Layers,
                    ux.batch_library_empty_title,
                    Some(ux.batch_library_empty_body.into()),
                    None,
                    metrics,
                )
                .debug_selector(|| "batch.library.empty".to_owned()),
            );
        } else if !all_tasks.is_empty() {
            let search = div()
                .debug_selector(|| "batch.library.search".to_owned())
                .child(self.batch_library_search.clone());
            let filtered = self
                .batch
                .library_filtered(self.batch_library_search.read(cx).text());
            if filtered.is_empty() {
                body = body.child(search).child(
                    components::empty_state(
                        Icon::Search,
                        ux.batch_filtered_empty,
                        None,
                        Some(
                            components::compact_button(
                                ux.batch_clear_filters,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("batch.library.clear_filters")
                            .debug_selector(|| "batch.library.clear_filters".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.batch_library_search
                                    .update(cx, |field, cx| field.set_text("", cx));
                                cx.notify();
                            }))
                            .into_any_element(),
                        ),
                        metrics,
                    )
                    .debug_selector(|| "batch.library.filtered_empty".to_owned()),
                );
            } else {
                let count = filtered.len();
                let selected_index = self.batch.library_selected().min(count.saturating_sub(1));
                let task = filtered[selected_index];
                let preview = self.task_preview(selected_index, task, cx);
                let row_height =
                    metrics.scale(LIBRARY_ROW_HEIGHT) + metrics.roomy(0.0, spacing::TIGHT);
                let list_height = (row_height * count as f32).min(metrics.scale(if wide {
                    360.0
                } else {
                    132.0
                }));
                let weak = cx.entity().downgrade();
                // Keep just the stable IDs in the list, not a copy of every host and command.
                let ids: Vec<_> = filtered
                    .into_iter()
                    .map(shellune_core::BatchTask::id)
                    .collect();
                let vlist = uniform_list("batch.library.rows", count, move |range, _, app| {
                    let Some(view) = weak.upgrade() else {
                        return Vec::new();
                    };
                    let library = view.read(app).batch.library();
                    range
                        .filter_map(|index| {
                            let task = library.task(ids[index])?;
                            Some(
                                batch_library_row_element(
                                    index,
                                    task,
                                    selected_index == index,
                                    row_height,
                                    &weak,
                                    metrics,
                                    ux,
                                )
                                .into_any_element(),
                            )
                        })
                        .collect()
                })
                .track_scroll(self.batch_library_scroll.clone())
                .h_full()
                .w_full()
                .debug_selector(|| "batch.library.rows".to_owned());
                let list = div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .when(wide, |pane| {
                        pane.w(metrics.scale(SIDEBAR_WIDTH))
                            .flex_none()
                            .pr(metrics.space(spacing::LOOSE))
                            .border_r_1()
                            .border_color(theme::swatch(palette::BORDER))
                    })
                    .child(search)
                    .child(
                        div()
                            .relative()
                            .h(list_height)
                            .w_full()
                            .overflow_hidden()
                            .child(vlist)
                            .child(crate::app::scrollbar::for_list(
                                "batch.library.rows.scrollbar",
                                &self.batch_library_scroll,
                            )),
                    );
                body = body.child(
                    div()
                        .flex()
                        .gap(metrics.space(spacing::LOOSE))
                        .when(!wide, |el| el.flex_col())
                        .child(list)
                        .child(preview.when(wide, |pane| pane.flex_1())),
                );
            }
        }
        let footer = if let Some(change) = self.batch.ui.library.change {
            self.change_draft_footer(change, cx)
        } else {
            components::modal_footer_noted(
                div()
                    .debug_selector(|| "batch.library.note".to_owned())
                    .child(
                        self.batch_label(
                            "Tasks run only after confirmation.",
                            "任务仅在确认后执行。",
                        ),
                    ),
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        self.library_button(
                            components::compact_button(ux.batch_close, Variant::Ghost, metrics)
                                .id("batch.library.dismiss")
                                .debug_selector(|| "batch.library.dismiss".to_owned()),
                            LibraryAction::Dismiss,
                            None,
                            cx,
                        ),
                    )
                    .when(self.batch.delete_asked().is_none(), |actions| {
                        actions.child(
                            self.library_button(
                                components::compact_button(
                                    ux.batch_library_new,
                                    Variant::Primary,
                                    metrics,
                                )
                                .id("batch.library.new")
                                .debug_selector(|| "batch.library.new".to_owned())
                                .tooltip(components::tooltip(format!(
                                    "{} · F4",
                                    ux.batch_library_new
                                ))),
                                LibraryAction::New,
                                None,
                                cx,
                            ),
                        )
                    }),
                metrics,
            )
        };
        self.batch_workspace_card(
            "batch.library",
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            self.batch.ui.library_scroll.clone(),
        )
    }

    fn task_preview(
        &self,
        index: usize,
        task: &shellune_core::BatchTask,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let id = task.id();
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .flex_wrap()
            .gap(metrics.space(spacing::TIGHT));
        if self.batch.delete_asked() == Some(id) {
            row = row
                .child(
                    components::form_hint(ux.batch_library_delete_ask, metrics)
                        .debug_selector(move || format!("batch.library.delete_ask.{index}")),
                )
                .child(
                    self.library_button(
                        components::compact_button(
                            ux.batch_library_delete_no,
                            Variant::Ghost,
                            metrics,
                        )
                        .id(SharedString::from(format!("batch.library.delete_no.{id}")))
                        .debug_selector(move || format!("batch.library.delete_no.{index}")),
                        LibraryAction::Cancel,
                        Some(id),
                        cx,
                    ),
                )
                .child(
                    self.library_button(
                        components::compact_button(
                            ux.batch_library_delete_yes,
                            Variant::Danger,
                            metrics,
                        )
                        .id(SharedString::from(format!("batch.library.delete_yes.{id}")))
                        .debug_selector(move || format!("batch.library.delete_yes.{index}")),
                        LibraryAction::ConfirmDelete,
                        Some(id),
                        cx,
                    ),
                );
        } else if self.batch.ui.library.change.is_none() {
            row = row
                .child(
                    self.library_button(
                        components::compact_button(ux.batch_library_edit, Variant::Ghost, metrics)
                            .id(SharedString::from(format!("batch.library.edit.{id}")))
                            .debug_selector(move || format!("batch.library.edit.{index}")),
                        LibraryAction::Edit,
                        Some(id),
                        cx,
                    ),
                )
                .child(
                    self.library_button(
                        components::compact_button(
                            ux.batch_library_delete,
                            Variant::Ghost,
                            metrics,
                        )
                        .id(SharedString::from(format!("batch.library.delete.{id}")))
                        .debug_selector(move || format!("batch.library.delete.{index}")),
                        LibraryAction::Delete,
                        Some(id),
                        cx,
                    ),
                );
        }
        let names = task
            .targets()
            .iter()
            .take(4)
            .map(BatchTarget::label)
            .collect::<Vec<_>>()
            .join(" · ");
        let rest = task.targets().len().saturating_sub(4);
        let names = if rest > 0 {
            format!("{names} +{rest}")
        } else {
            names
        };
        let scroll = self.batch.ui.library_commands.for_item(id);
        let mut commands = div()
            .id(SharedString::from(format!("batch.library.code.{id}")))
            .debug_selector(|| "batch.library.code".into())
            .track_scroll(&scroll)
            .overflow_y_scroll()
            .max_h(metrics.scale(TASK_PREVIEW_MAX_HEIGHT))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .p(metrics.space(spacing::SNUG))
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT));
        for (i, step) in task.steps().iter().enumerate() {
            commands = commands.child(
                div()
                    .flex()
                    .flex_none()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::form_hint((i + 1).to_string(), metrics))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.label_size())
                            .font_family(crate::app::terminal::monospace_family())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(redact_batch_text(&self.step_label(step))),
                    ),
            );
        }
        let policy = match task.on_failure() {
            FailurePolicy::SkipHost => ux.batch_failure_skip,
            FailurePolicy::StopAfterFailure => ux.batch_failure_stop,
        };
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "batch.library.preview".into())
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .id("batch.library.title")
                            .min_w_0()
                            .truncate()
                            .tooltip(components::tooltip(
                                task.name().unwrap_or(ux.batch_untitled).to_owned(),
                            ))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(metrics.title_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(task.name().unwrap_or(ux.batch_untitled).to_owned()),
                    )
                    .child(row),
            )
            .child(components::form_hint(
                format!("{}  ·  {names}", ux.batch_targets_section),
                metrics,
            ))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .min_w_0()
                    .child(commands)
                    .child(crate::app::scrollbar::bar(
                        "batch.library.code.scroll",
                        scroll,
                    )),
            )
            .child(components::form_hint(
                format!("{}  ·  {policy}", ux.batch_failure),
                metrics,
            ))
    }

    /// The stored runs: a list to scan, and the detail of the one that was opened.
    fn batch_history_dialog(&self, _window: &Window, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let header = self.batch_page_header(
            ux.batch_history_title,
            self.batch_history_count(cx),
            self.batch.stored_summary(),
            "batch.history.close",
            cx,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .px(metrics.space(components::PAGE_MARGIN))
            .pb(metrics.space(spacing::SNUG))
            .when(!self.batch_inline_tabs(), |el| {
                el.child(self.batch_surface_switch(cx))
            });
        if let Some(problem) = self.batch.problem() {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "batch.history.problem".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(redact_batch_text(problem))),
            );
        }
        if let Some(problem) = self.batch.history().problem() {
            body = body.child(self.batch_read_failure(
                crate::app::batch::BatchCenterView::History,
                problem,
                cx,
            ));
        }
        body = body.child(match self.batch.stored_open() {
            Some(id) if self.batch.history().entry(id).is_some() => {
                self.batch_history_detail(id, cx)
            }
            _ => self.batch_history_list(cx),
        });
        let footer = components::modal_footer_noted(
            div()
                .debug_selector(|| "batch.history.note".to_owned())
                .child(if self.batch.stored_open().is_some() {
                    self.batch_label(
                        "Retries run unfinished steps only. Completed changes stay in place.",
                        "重试仅执行未完成的步骤，已执行的更改不会撤销。",
                    )
                } else {
                    self.batch_label(
                        "Runs are stored locally. Interrupted runs never resume automatically.",
                        "运行记录保存在本机。中断的任务不会自动恢复。",
                    )
                }),
            div().child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(metrics.space(spacing::TIGHT))
                    .children(
                        self.batch
                            .stored_summary()
                            .filter(|run| run_failed(run))
                            .map(|_| {
                                components::compact_button(
                                    ux.batch_diagnostics_copy,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id("batch.history.diagnostics")
                                .debug_selector(|| "batch.history.diagnostics".to_owned())
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        let Some(run) = this.batch.stored_summary().cloned() else {
                                            return;
                                        };
                                        this.copy_batch_diagnostics(&run, cx);
                                    },
                                ))
                            }),
                    )
                    .child(
                        components::compact_button(ux.batch_close, Variant::Ghost, metrics)
                            .id("batch.history.dismiss")
                            .debug_selector(|| "batch.history.dismiss".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.dismiss_batch(cx);
                            })),
                    ),
            ),
            metrics,
        );
        self.batch_workspace_card(
            "batch.history",
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            if self.batch.stored_open().is_some() {
                self.batch.ui.history_detail_scroll.clone()
            } else {
                self.batch.ui.history_list_scroll.clone()
            },
        )
    }

    /// The stored runs the filter keeps, newest first.
    fn batch_history_list(&self, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let offered = self.batch_history_filters();
        // What the word before the choices leaves of the line.
        let room = self.batch_sheet_width()
            - metrics.space(components::PAGE_MARGIN) * 2.0
            - components::segment_reserved_width(ux.batch_history_filter, metrics);
        let labels = offered
            .iter()
            .map(|&state| run_state_text(state, ux))
            .chain([ux.batch_history_filter_any]);
        let mut filters = components::segmented_in(room, labels, metrics)
            .debug_selector(|| "batch.history.filter".to_owned());
        let any_selected = self.batch.history_filter().is_none();
        filters = filters.child(
            components::segment(ux.batch_history_filter_any, any_selected, metrics)
                .id("batch.history.filter.any")
                .debug_selector(|| "batch.history.filter.any".to_owned())
                .tooltip(components::tooltip(format!(
                    "{} · F7",
                    ux.batch_history_filter
                )))
                .when(!any_selected, |segment| {
                    segment
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.batch.set_history_filter(None);
                            this.batch_history_scroll
                                .scroll_to_item(0, ScrollStrategy::Top);
                            cx.notify();
                        }))
                }),
        );
        for state in offered.iter().copied() {
            let selected = self.batch.history_filter() == Some(state);
            let id = history_filter_selector(state);
            filters = filters.child(
                components::segment(run_state_text(state, ux), selected, metrics)
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .when(!selected, |segment| {
                        segment.cursor_pointer().on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.batch.set_history_filter(Some(state));
                                this.batch_history_scroll
                                    .scroll_to_item(0, ScrollStrategy::Top);
                                cx.notify();
                            },
                        ))
                    }),
            );
        }
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .when(!offered.is_empty(), |bar| {
                        bar.child(components::section_label(ux.batch_history_filter, metrics))
                            .child(filters)
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(metrics.scale(HISTORY_SEARCH_MIN_WIDTH))
                            .debug_selector(|| "batch.history.search".to_owned())
                            .child(self.batch_history_search.clone()),
                    ),
            );
        let query = self.batch_history_search.read(cx).text().to_owned();
        let entries: Vec<_> = self
            .batch
            .history_filtered(&query)
            .into_iter()
            .map(crate::app::batch::HistoryEntry::id)
            .collect();
        let unreadable = self
            .batch
            .history()
            .entries()
            .iter()
            .filter(|entry| entry.summary().is_none())
            .count();
        if unreadable > 0 {
            column = column.child(
                components::form_hint(
                    format!(
                        "{} · {unreadable}",
                        self.batch_label(
                            "Unreadable summaries excluded from host search",
                            "摘要无法读取，未参与主机搜索"
                        )
                    ),
                    metrics,
                )
                .debug_selector(|| "batch.history.unreadable_count".into()),
            );
        }
        if entries.is_empty() {
            if self.batch.history().problem().is_some() && self.batch.history().entries().is_empty()
            {
                return column;
            }
            let has_filter = !query.trim().is_empty() || self.batch.history_filter().is_some();
            if has_filter && !self.batch.history().entries().is_empty() {
                column = column.child(
                    components::empty_state(
                        Icon::Search,
                        ux.batch_filtered_empty,
                        None,
                        Some(
                            components::compact_button(
                                ux.batch_clear_filters,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("batch.history.clear_filters")
                            .debug_selector(|| "batch.history.clear_filters".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.batch_history_search
                                    .update(cx, |field, cx| field.set_text("", cx));
                                this.batch.set_history_filter(None);
                                this.batch_history_scroll
                                    .scroll_to_item(0, ScrollStrategy::Top);
                                cx.notify();
                            }))
                            .into_any_element(),
                        ),
                        metrics,
                    )
                    .debug_selector(|| "batch.history.empty".to_owned()),
                );
            } else {
                column = column.child(
                    components::empty_state(
                        Icon::Clock,
                        ux.batch_history_empty,
                        Some(ux.batch_history_subtitle.into()),
                        None,
                        metrics,
                    )
                    .debug_selector(|| "batch.history.empty".to_owned()),
                );
            }
        } else {
            let count = entries.len();
            let selected_index = self.batch.history_selected().min(count.saturating_sub(1));
            let locale = self.workspace.locale();
            let now = crate::app::remote::now_unix();
            let row_height = metrics.scale(HISTORY_ROW_HEIGHT) + metrics.roomy(0.0, spacing::TIGHT);
            let list_height = (row_height * count as f32).min(metrics.scale(LIST_MAX_HEIGHT));
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            let vlist = uniform_list("batch.history.rows", count, move |range, _window, app| {
                let Some(view) = weak.upgrade() else {
                    return Vec::new();
                };
                let history = view.read(app).batch.history();
                let mut items: Vec<AnyElement> = Vec::with_capacity(range.len());
                for index in range {
                    let Some(entry) = history.entry(entries[index]) else {
                        continue;
                    };
                    items.push(
                        batch_history_row_element(
                            index,
                            entry,
                            selected_index == index,
                            locale,
                            now,
                            row_height,
                            &weak,
                            metrics,
                            ux,
                        )
                        .into_any_element(),
                    );
                }
                items
            })
            .track_scroll(self.batch_history_scroll.clone())
            .h_full()
            .w_full()
            .debug_selector(|| "batch.history.rows".to_owned());
            column = column.child(
                div()
                    .relative()
                    .h(list_height)
                    .w_full()
                    .overflow_hidden()
                    .child(vlist)
                    .child(crate::app::scrollbar::for_list(
                        "batch.history.rows.scrollbar",
                        &self.batch_history_scroll,
                    )),
            );
        }
        let hidden = self.batch.history().omitted();
        if hidden > 0 {
            column = column.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "batch.history.more".to_owned())
                    .child(copy::fill(
                        ux.batch_history_omitted,
                        &[("count", &hidden.to_string())],
                    )),
            );
        }
        column
    }

    /// One stored run in full: its hosts, their steps, the exit statuses, the timeline
    /// and the output of the host that is chosen.
    fn batch_history_detail(&self, id: shellune_core::BatchRunId, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let entry = self.batch.history().entry(id);
        let Some(run) = entry.and_then(crate::app::batch::HistoryEntry::summary) else {
            return self.batch_history_list(cx);
        };
        let name = run
            .task()
            .name()
            .map_or_else(|| ux.batch_untitled.to_owned(), str::to_owned);
        let when = copy::fill(
            ux.batch_history_when,
            &[(
                "time",
                &copy::relative_time(
                    run.started_at_unix(),
                    crate::app::remote::now_unix(),
                    self.workspace.locale(),
                ),
            )],
        );
        let selected = self.batch.stored_host();
        let retry_count = library::unfinished_hosts(run);
        let rows = self.batch.stored_rows();
        let failed: Vec<_> = rows
            .iter()
            .enumerate()
            .filter_map(|(position, &index)| {
                let host = &run.hosts()[index];
                BatchHostFilter::Failed
                    .matches(host.state())
                    .then_some((position, host.target().host_id()))
            })
            .collect();
        let any_failed = !failed.is_empty();
        let next_failure = any_failed.then(|| {
            let i = failed
                .iter()
                .position(|(_, id)| Some(*id) == selected)
                .map_or(0, |at| (at + 1) % failed.len());
            failed[i]
        });
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "batch.history.detail".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .id("batch.history.detail.title")
                            .min_w_0()
                            .truncate()
                            .tooltip(components::tooltip(name.clone()))
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(name)),
                    )
                    .child(components::status_words(
                        run_state_text(run.state(), ux),
                        run_state_tone(run.state()),
                        metrics,
                    ))
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "batch.history.detail.when".to_owned())
                            .child(SharedString::from(when)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(copy::fill(
                                ux.batch_count_steps,
                                &[("count", &run.task().steps().len().to_string())],
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        components::compact_button(ux.batch_history_back, Variant::Ghost, metrics)
                            .id("batch.history.back")
                            .debug_selector(|| "batch.history.back".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.back_to_history_list(cx);
                            })),
                    )
                    .when(!self.batch.history_host_query.is_empty(), |bar| {
                        bar.child(
                            components::compact_button(
                                format!(
                                    "{} · {} ×",
                                    self.batch_label("Host", "主机"),
                                    self.batch
                                        .history_host_query
                                        .chars()
                                        .take(24)
                                        .collect::<String>()
                                ),
                                Variant::Ghost,
                                metrics,
                            )
                            .id("batch.history.clear_host")
                            .tooltip(components::tooltip(format!(
                                "{} · {}",
                                self.batch_label(
                                    "Clear host filter (Backspace)",
                                    "清除主机筛选 (Backspace)"
                                ),
                                self.batch.history_host_query
                            )))
                            .debug_selector(|| "batch.history.clear_host".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_history_host_filter(true, cx);
                            })),
                        )
                    })
                    .when(any_failed, |bar| {
                        bar.child(
                            components::marked_choice(
                                components::compact_button(
                                    self.batch_label(
                                        "Failed or interrupted hosts",
                                        "失败或中断的主机",
                                    ),
                                    Variant::Ghost,
                                    metrics,
                                ),
                                self.batch.history_failed_only,
                                metrics,
                            )
                            .id("batch.history.failed_only")
                            .tooltip(components::tooltip(
                                self.batch_label("Toggle host filter (F)", "切换主机筛选 (F)"),
                            ))
                            .debug_selector(|| "batch.history.failed_only".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_history_host_filter(false, cx);
                            })),
                        )
                    })
                    .children(next_failure.map(|(index, host)| {
                        components::compact_button(
                            format!(
                                "{} · {}",
                                self.batch_label("Next failure", "定位失败主机"),
                                failed.len()
                            ),
                            Variant::Ghost,
                            metrics,
                        )
                        .id("batch.history.next_failure")
                        .debug_selector(|| "batch.history.next_failure".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_stored_host(host, cx);
                            this.batch_history_hosts_scroll
                                .scroll_to_item(index, ScrollStrategy::Center);
                        }))
                    }))
                    .child(
                        components::button_with_state(
                            if retry_count > 0 {
                                format!("{} · {retry_count}", ux.batch_run_retry)
                            } else {
                                ux.batch_run_retry.to_owned()
                            },
                            Variant::Ghost,
                            if retry_count == 0 {
                                ControlState::Disabled
                            } else {
                                ControlState::Resting
                            },
                            metrics,
                        )
                        .h(metrics.compact_control_height())
                        .px(metrics.space(spacing::SNUG))
                        .text_size(metrics.caption_size())
                        .id(SharedString::from(format!("batch.history.retry.{id}")))
                        .debug_selector(|| "batch.history.retry".to_owned())
                        .tooltip(components::tooltip(if retry_count > 0 {
                            self.batch_label("Preview retry (R)", "预览重试 (R)")
                        } else if !run.state().is_finished() {
                            self.batch_label("Wait for this run to finish.", "请等待本次运行结束。")
                        } else {
                            self.batch_label(
                                "No unfinished steps to retry.",
                                "所有步骤已完成，无需重试。",
                            )
                        }))
                        .when(retry_count > 0, |button| {
                            button.on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.preview_history_retry(id, cx)
                                }),
                            )
                        }),
                    ),
            );
        column = column.children(selected.and_then(|host| run.host(host)).and_then(|record| {
            if !BatchHostFilter::Failed.matches(record.state()) {
                return None;
            }
            let step = record
                .steps()
                .iter()
                .find(|step| matches!(step.state(), StepState::Failed | StepState::Interrupted))
                .or_else(|| {
                    record
                        .steps()
                        .iter()
                        .find(|step| !step.state().is_successful())
                })?;
            let index = step.index();
            let mut label = vec![
                record.target().label().to_owned(),
                copy::fill(ux.batch_run_step, &[("index", &(index + 1).to_string())]),
                host_state_text(record.state(), ux).to_owned(),
            ];
            if let Some(code) = step.exit() {
                label.push(copy::fill(ux.batch_exit, &[("code", &code.to_string())]));
            }
            if let Some(reason) = step
                .detail()
                .filter(|reason| Some(*reason) != record.detail())
                .or_else(|| results::failure_detail(record))
            {
                label.push(redact_batch_text(reason));
            }
            Some(
                div()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .whitespace_normal()
                    .debug_selector(move || format!("batch.history.problem_step.{index}"))
                    .child(label.join(" · ")),
            )
        }));
        let count = rows.len();
        if count == 0 {
            return column.child(
                components::form_hint(
                    self.batch_label("No hosts match these filters", "没有符合筛选条件的主机"),
                    metrics,
                )
                .debug_selector(|| "batch.history.no_matching_hosts".into()),
            );
        }
        let row_height =
            metrics.scale(HISTORY_HOST_ROW_HEIGHT) + metrics.roomy(0.0, spacing::TIGHT);
        let list_height =
            (row_height * count as f32).min(metrics.scale(if self.batch.ui.history_expanded {
                HOSTS_MAX_HEIGHT
            } else {
                300.0
            }));
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        let hosts = uniform_list("batch.history.hosts", count, move |range, _window, app| {
            let Some(view) = weak.upgrade() else {
                return Vec::new();
            };
            let Some(run) = view.read(app).batch.stored_summary() else {
                return Vec::new();
            };
            let mut items: Vec<AnyElement> = Vec::with_capacity(range.len());
            for &index in &rows[range] {
                let host = &run.hosts()[index];
                let host_id = host.target().host_id();
                let shell = view.read(app);
                let progress = shell.batch_step_progress(run, host);
                let tooltip = format!(
                    "{} · {}",
                    host.target().label(),
                    host.target().destination()
                );
                let weak_click = weak.clone();
                let row = components::list_row_frame(
                    if selected == Some(host_id) {
                        ControlState::Selected
                    } else {
                        ControlState::Resting
                    },
                    metrics,
                )
                .flex_col()
                .items_start()
                .justify_center()
                .py(metrics.space(spacing::HALF))
                .h(row_height - metrics.space(spacing::HAIRLINE))
                .overflow_hidden()
                .gap(metrics.space(spacing::HAIRLINE))
                .id(SharedString::from(format!(
                    "batch.history.host.{}.{host_id}",
                    run.id()
                )))
                .cursor_pointer()
                .tooltip(components::tooltip(tooltip))
                .debug_selector(move || format!("batch.history.host.{index}"))
                .on_click(move |_, _, cx| {
                    let _ = weak_click.update(cx, |this, cx| {
                        this.select_stored_host(host_id, cx);
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .w_full()
                        .min_w_0()
                        .child(results::host_identity(host.target(), metrics))
                        .child(results::host_status(host.state(), metrics, ux)),
                )
                .child(shell.batch_result_line(
                    "batch.history",
                    index,
                    progress,
                    results::failure_detail(host).map(str::to_owned),
                    metrics,
                ));
                items.push(
                    div()
                        .h(row_height)
                        .pb(metrics.space(spacing::HAIRLINE))
                        .child(row)
                        .into_any_element(),
                );
            }
            items
        })
        .track_scroll(self.batch_history_hosts_scroll.clone())
        .h_full()
        .w_full()
        .debug_selector(|| "batch.history.hosts".to_owned());
        let list = div()
            .relative()
            .h(list_height)
            .overflow_hidden()
            .child(hosts)
            .child(crate::app::scrollbar::for_list(
                "batch.history.hosts.scrollbar",
                &self.batch_history_hosts_scroll,
            ));
        let output = self.batch_history_output(run, cx);
        column = column.child(if self.batch.ui.history_expanded {
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::SNUG))
                .child(output)
                .child(list.w_full())
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(metrics.space(spacing::LOOSE))
                .child(list.flex_1().min_w(metrics.scale(RUN_HOSTS_MIN_WIDTH)))
                .child(output.flex_1().min_w(metrics.scale(RUN_SIDE_MIN_WIDTH)))
        });
        column
    }

    /// The output and the step times of the chosen host of a stored run.
    fn batch_history_output(&self, run: &shellune_core::BatchRun, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let Some(host) = self.batch.stored_host() else {
            return div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "batch.history.output.no_host".to_owned())
                .child(ux.batch_history_no_host);
        };
        let detail = self.batch.stored_detail_open();
        let (heading, output) = self.batch_output_sections(
            results::OutputPane::History,
            run.id(),
            host,
            detail.map(|detail| &detail.output),
            cx,
        );
        // The times come from the log, so the offsets are the run's own and not the
        // wall clock the page was opened at.
        let mut timeline = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "batch.history.timeline".to_owned())
            .child(components::section_label(ux.batch_run_timeline, metrics));
        let start = run.started_at_unix();
        if let Some(record) = run.host(host) {
            for (index, step) in record.steps().iter().enumerate() {
                let command = run
                    .task()
                    .steps()
                    .get(index)
                    .map(|step| self.step_label(step))
                    .unwrap_or_default();
                let offsets = detail
                    .and_then(|detail| detail.time_of(step.index()))
                    .map(|time| match (time.started, time.finished) {
                        (Some(started), Some(finished)) => format!(
                            "{} → {}",
                            offset_text(start, started),
                            offset_text(start, finished)
                        ),
                        (Some(started), None) => offset_text(start, started),
                        _ => String::new(),
                    })
                    .unwrap_or_default();
                timeline = timeline.child(self.batch_timeline_entry(
                    "batch.history",
                    step,
                    command,
                    offsets,
                ));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .when(detail.is_some_and(|detail| detail.partial), |el| {
                el.child(
                    components::form_hint(
                        self.batch_label(
                            "Partial log · some events are unavailable",
                            "日志不完整，部分事件未载入",
                        ),
                        metrics,
                    )
                    .debug_selector(|| "batch.history.output.partial".into()),
                )
            })
            .child(heading)
            .children(run.host(host).map(|record| {
                components::form_hint(
                    format!(
                        "{} · {}",
                        record.target().label(),
                        record.target().destination()
                    ),
                    metrics,
                )
            }))
            .children(
                run.host(host)
                    .and_then(results::failure_detail)
                    .map(|reason| components::form_hint(redact_batch_text(reason), metrics)),
            )
            .child(output)
            .child(timeline)
    }

    fn batch_preview_dialog(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        if let Some(task) = self.batch.review.as_ref() {
            return self.review_maintenance(task, cx);
        }
        let ux = copy::ux();
        let metrics = self.metrics();
        let wide = self.batch_has_columns();
        let inline_tabs = self.batch_inline_tabs();
        let header = self.batch_page_header(ux.batch_title, None, None, "batch.dialog.close", cx);
        let mut editor = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.roomy(spacing::SNUG, spacing::LOOSE))
            .when(wide, |pane| pane.flex_1())
            .debug_selector(|| "batch.editor".into());
        if let Some(note) = self.batch.note() {
            editor = editor
                .child(
                    components::form_hint(note.to_owned(), metrics)
                        .debug_selector(|| "batch.note".to_owned()),
                )
                .child(
                    components::form_hint(ux.batch_retry_confirm, metrics)
                        .debug_selector(|| "batch.retry.confirm_note".to_owned()),
                );
        }
        if !self.batch.is_retry() {
            editor = editor.child(self.maintenance_controls(cx));
        }
        let settings = self.batch_limits_section(cx);
        editor = editor
            .child(self.batch_steps_section(cx))
            .child(settings)
            .children(self.batch_queue_section(cx));
        let missing = self.unavailable_target();
        let invalid = self.batch_draft_warning(cx);
        if let Some(problem) = missing.as_deref().or(self.batch.problem()) {
            editor = editor.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "batch.problem".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(redact_batch_text(problem))),
            );
        }
        let targets = self
            .batch_targets_section(wide, window, cx)
            .when(wide, |pane| {
                pane.flex_none()
                    .w(metrics.scale(SIDEBAR_WIDTH))
                    .pr(metrics.space(spacing::LOOSE))
                    .border_r_1()
                    .border_color(theme::swatch(palette::BORDER))
            });
        let body = div()
            .flex()
            .flex_none()
            .flex_col()
            .px(metrics.space(components::PAGE_MARGIN))
            .pb(metrics.space(components::PAGE_MARGIN))
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .when(!inline_tabs, |el| el.child(self.batch_surface_switch(cx)))
            .child(
                div()
                    .flex()
                    .gap(metrics.space(spacing::LOOSE))
                    .when(!wide, |el| el.flex_col())
                    .child(targets)
                    .child(editor),
            );
        let summary = labels::run_meta(
            ux,
            self.batch.target_count(),
            self.batch.steps().len(),
            self.batch.concurrency_value(cx).ok(),
        );
        let can_queue =
            self.batch.is_watching() && self.batch.target_count() > 0 && missing.is_none();
        let footer = components::modal_footer_noted(
            div()
                .debug_selector(|| "batch.footer.note".to_owned())
                .child(summary)
                .children(invalid.map(|issue| {
                    div()
                        .debug_selector(|| "batch.editor.invalid".into())
                        .text_color(theme::swatch(palette::DANGER))
                        .whitespace_normal()
                        .child(issue)
                })),
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
                .child(
                    // Saving is the other half of the editor: it writes the
                    // definition and starts nothing, which is what makes a task
                    // reusable after a restart (R12).
                    self.editor_button(
                        components::compact_button(
                            ux.batch_save_draft,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("batch.preview.save")
                        .debug_selector(|| "batch.preview.save".to_owned()),
                        EditorAction::Save,
                        cx,
                    ),
                )
                .child(
                    self.editor_button(
                        components::compact_button(ux.batch_cancel, Variant::Ghost, metrics)
                            .id("batch.preview.cancel")
                            .debug_selector(|| "batch.preview.cancel".to_owned()),
                        EditorAction::Cancel,
                        cx,
                    ),
                )
                .child(
                    if can_queue {
                        let label = if self.batch.maintenance() {
                            self.batch_label("Review to queue", "核对后加入队列")
                        } else {
                            self.batch_queue_label(false)
                        };
                        self.editor_button(
                            components::compact_button(label, Variant::Primary, metrics)
                                .id("batch.preview.queue")
                                .debug_selector(|| "batch.preview.queue".to_owned())
                                .tooltip(components::tooltip(self.batch_label(
                                    "Another run is active. Queued tasks start in order when it finishes.",
                                    "当前有任务运行，结束后会按顺序执行队列中的任务。",
                                ))),
                            EditorAction::Queue, cx,
                        )
                    } else if self.batch.second_run_refusal().is_some()
                        || self.batch.target_count() == 0
                        || missing.is_some()
                    {
                        // A second run would replace the page of the one already going,
                        // so the button is drawn unable to answer instead of answering
                        // with a refusal after the click (R13).
                        components::compact_button_with_state(
                            ux.batch_confirm,
                            Variant::Primary,
                            ControlState::Disabled,
                            metrics,
                        )
                        .id("batch.preview.confirm.disabled")
                        .debug_selector(|| "batch.preview.confirm".to_owned())
                        .tooltip(components::tooltip(SharedString::from(
                            missing.unwrap_or_else(|| {
                                if self.batch.target_count() == 0 {
                                    ux.batch_no_targets
                                } else {
                                    ux.batch_run_in_progress_refusal
                                }
                                .to_owned()
                            }),
                        )))
                    } else {
                        self.editor_button(
                            components::compact_button(
                                if self.batch.maintenance() {
                                    self.batch_label("Review task", "核对任务")
                                } else {
                                    ux.batch_confirm
                                },
                                Variant::Primary,
                                metrics,
                            )
                            .id("batch.preview.confirm")
                            .debug_selector(|| "batch.preview.confirm".to_owned())
                            .tooltip(components::tooltip(ux.batch_preview_subtitle)),
                            EditorAction::Confirm,
                            cx,
                        )
                    },
                ),
            metrics,
        );
        self.batch_workspace_card(
            "batch.dialog",
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            self.batch_editor_scroll.clone(),
        )
    }

    /// The commands: one field per step, with add and remove.
    fn batch_steps_section(&self, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let count = self.batch.steps().len();
        if self.batch.is_retry() {
            let mut review = div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::TIGHT))
                .child(components::section_label(ux.batch_steps_section, metrics));
            for (i, command) in self.batch.commands(cx).into_iter().enumerate() {
                let command = self
                    .batch
                    .operation(i)
                    .map_or(command, |kind| self.operation_name(kind).to_owned());
                review = review.child(
                    div()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(format!("{}   {}", i + 1, command)),
                );
            }
            return review;
        }
        let mut fields = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .debug_selector(|| "batch.steps".to_owned());
        for (index, field) in self.batch.steps().iter().enumerate() {
            if let Some(op) = self.batch.operation(index) {
                fields = fields.child(self.operation_row(index, op, cx));
                continue;
            }
            let number = format!("{}", index + 1);
            fields = fields.child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(move || format!("batch.step.{index}"))
                    .child(
                        div()
                            .flex_none()
                            .pt(metrics.space(spacing::HAIRLINE))
                            .w(metrics.scale(STEP_NUMBER_WIDTH))
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(number)),
                    )
                    .child(
                        // The text field draws its own border; a frame around it drew a
                        // second one.
                        self.editor_field(field.read(cx).focus_handle(), cx)
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(move || format!("batch.step.field.{index}"))
                            .child(field.clone()),
                    )
                    .child(
                        // The order is the order they run in, so it is moved here
                        // rather than retyped: two steps swap, and the first and the
                        // last say they have nowhere to go (R12).
                        components::icon_only_button(Icon::ChevronUp, metrics)
                            .id(SharedString::from(format!("batch.step.up.{index}")))
                            .debug_selector(move || format!("batch.step.up.{index}"))
                            .tooltip(components::tooltip(SharedString::from(ux.batch_step_up)))
                            .when(index == 0, |button| button.opacity(0.38))
                            .when(index > 0, |button| {
                                button.cursor_pointer().on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        let _ = this.batch.move_step_up(index);
                                        cx.notify();
                                    },
                                ))
                            }),
                    )
                    .child(
                        components::icon_only_button(Icon::ChevronDown, metrics)
                            .id(SharedString::from(format!("batch.step.down.{index}")))
                            .debug_selector(move || format!("batch.step.down.{index}"))
                            .tooltip(components::tooltip(SharedString::from(ux.batch_step_down)))
                            .when(index + 1 >= count, |button| button.opacity(0.38))
                            .when(index + 1 < count, |button| {
                                button.cursor_pointer().on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        let _ = this.batch.move_step_down(index);
                                        cx.notify();
                                    },
                                ))
                            }),
                    )
                    .child(
                        components::compact_button(
                            ux.batch_step_from_snippet,
                            Variant::Ghost,
                            metrics,
                        )
                        .id(SharedString::from(format!("batch.step.snippet.{index}")))
                        .debug_selector(move || format!("batch.step.snippet.{index}"))
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.open_batch_command_picker(index, cx);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        components::icon_only_button_with_state(
                            Icon::Trash,
                            if count > 1 {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id(SharedString::from(format!("batch.step.remove.{index}")))
                        .debug_selector(move || format!("batch.step.remove.{index}"))
                        .tooltip(components::tooltip(ux.batch_step_remove))
                        .when(count > 1, |button| {
                            button.on_click(cx.listener(move |this, _event, _window, cx| {
                                let _ = this.batch.remove_step(index);
                                cx.notify();
                            }))
                        }),
                    ),
            );
        }
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::section_label(ux.batch_steps_section, metrics))
                    .child(
                        components::compact_button_with_state(
                            ux.batch_step_add,
                            Variant::Ghost,
                            if count < shellune_core::MAX_BATCH_STEPS {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id("batch.step.add")
                        .debug_selector(|| "batch.step.add".to_owned())
                        .when(count >= shellune_core::MAX_BATCH_STEPS, |el| {
                            el.tooltip(components::tooltip(self.batch_issue_label(
                                &shellune_core::BatchProblem::TooManySteps {
                                    max: shellune_core::MAX_BATCH_STEPS,
                                    found: count + 1,
                                },
                            )))
                        })
                        .when(
                            count < shellune_core::MAX_BATCH_STEPS,
                            |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    if this.batch.add_step(cx).is_ok()
                                        && let Some(step) = this.batch.steps().last()
                                    {
                                        this.batch_reveal_field(
                                            step.read(cx).focus_handle().clone(),
                                        );
                                    }
                                    cx.notify();
                                }))
                            },
                        ),
                    ),
            )
            .child(components::form_hint(wb.batch_multiline_hint, metrics))
            .child(fields.flex_none())
    }

    pub(super) fn insert_snippet_into_batch_step(
        &mut self,
        step_index: usize,
        snippet_body: &str,
        cx: &mut Context<Self>,
    ) {
        let command = command_for_step(snippet_body);
        if let Some(field) = self.batch.steps().get(step_index).cloned() {
            field.update(cx, |field, cx| {
                let existing = field.text().trim_matches('\n').to_owned();
                let next = if existing.trim().is_empty() {
                    command
                } else if command.is_empty() {
                    existing
                } else {
                    format!("{existing}\n{command}")
                };
                field.replace_all(&next, cx);
            });
        }
        cx.notify();
    }

    /// The concurrency, the failure policy and the optional name.
    fn batch_limits_section(&self, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let mut policies = components::segmented(metrics);
        for policy in FailurePolicy::ALL {
            let selected = self.batch.on_failure() == policy;
            let label = match policy {
                FailurePolicy::SkipHost => ux.batch_failure_skip,
                FailurePolicy::StopAfterFailure => ux.batch_failure_stop,
            };
            policies = policies.child(
                components::segment(label, selected, metrics)
                    .id(batch_policy_selector(policy))
                    .debug_selector(move || batch_policy_selector(policy).to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.batch.set_on_failure(policy);
                        cx.notify();
                    })),
            );
        }
        let concurrency = self.batch.concurrency().cloned();
        let name = self.batch.name().cloned();
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .pt(metrics.space(spacing::SNUG))
            .debug_selector(|| "batch.limits".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::section_label(ux.batch_failure, metrics))
                    .child(policies),
            )
            // The two numbers of the run sit side by side as one row of the form grid
            // and stack in a narrow dialog (ADR-7).
            .child(
                components::form_row(metrics)
                    .child(components::form_field(
                        ux.batch_concurrency,
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(metrics.space(spacing::TIGHT))
                            .children(concurrency.map(|field| {
                                self.editor_field(field.read(cx).focus_handle(), cx)
                                    .flex()
                                    .w(metrics.scale(CONCURRENCY_WIDTH))
                                    .debug_selector(|| "batch.concurrency".to_owned())
                                    .child(field)
                            }))
                            .child(components::form_hint(
                                copy::fill(
                                    ux.batch_concurrency_hint,
                                    &[("max", &shellune_core::MAX_BATCH_CONCURRENCY.to_string())],
                                ),
                                metrics,
                            )),
                        0.4,
                        components::FORM_FIELD_MIN_WIDTH,
                        metrics,
                    ))
                    .child(components::form_field(
                        ux.batch_name,
                        div().flex().w_full().children(name.map(|field| {
                            self.editor_field(field.read(cx).focus_handle(), cx)
                                .flex()
                                .flex_1()
                                .min_w(metrics.scale(NAME_MIN_WIDTH))
                                .debug_selector(|| "batch.name".to_owned())
                                .child(field)
                        })),
                        0.6,
                        components::FORM_FIELD_MIN_WIDTH,
                        metrics,
                    )),
            )
    }

    // -----------------------------------------------------------------------
    // The run
    // -----------------------------------------------------------------------

    fn batch_run_dialog(&self, _window: &Window, cx: &mut Context<Self>) -> Div {
        if let Some(task) = &self.batch.review {
            return self.review_maintenance(task, cx);
        }
        let ux = copy::ux();
        let metrics = self.metrics();
        let Some(page) = self.batch.run() else {
            return div();
        };
        let wide = self.batch_has_columns();
        let header = self.batch_page_header(
            ux.batch_title,
            self.batch_run_count(page, cx),
            Some(page.run()),
            "batch.run.close",
            cx,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .px(metrics.space(components::PAGE_MARGIN))
            .pb(metrics.space(spacing::SNUG))
            .when(!self.batch_inline_tabs(), |el| {
                el.child(self.batch_surface_switch(cx))
            })
            .child(self.batch_run_status(page, cx))
            .children(self.batch_queue_section(cx));
        if let Some(problem) = page.problem() {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "batch.run.problem".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(redact_batch_text(problem))),
            );
        }
        if let Some(problem) = self.batch.problem() {
            body = body.child(components::banner(Tone::Danger, metrics).child(problem.to_owned()));
        }
        let reviewing_key = page
            .selected()
            .and_then(|id| page.question(id))
            .is_some_and(|q| {
                matches!(
                    q,
                    crate::app::batch::BatchQuestion::HostKey {
                        previous: Some(_),
                        ..
                    }
                )
            });
        body = body.child(if self.batch_output_expanded || (!wide && reviewing_key) {
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::SNUG))
                .child(self.batch_run_side(page, cx))
                .child(self.batch_run_hosts(page, cx))
        } else {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(metrics.space(spacing::LOOSE))
                .child(self.batch_run_hosts(page, cx))
                .child(self.batch_run_side(page, cx))
        });
        let footer = components::modal_footer_noted(
            div()
                .debug_selector(|| "batch.run.note".to_owned())
                .child(if page.is_update_check() {
                    self.batch_label(
                        "APT uses the local index · Select hosts to review upgrades",
                        "APT 使用本地索引 · 勾选主机后核对升级",
                    )
                } else if page.state() == RunState::Running {
                    self.batch_label(
                        "Pausing stops new steps. Commands already running continue.",
                        "暂停后不再启动新步骤，运行中的命令会继续执行。",
                    )
                } else if page.is_finished() {
                    ux.batch_no_rollback
                } else {
                    self.batch_label(
                        "You can switch to another workspace and return from the top bar.",
                        "可切换至其他工作区，之后从顶部状态栏返回。",
                    )
                }),
            // In one row of its own: a width rounded down would wrap the last button
            // below the footer.
            div().child(self.batch_run_controls(page, cx).flex_none()),
            metrics,
        );
        self.batch_workspace_card(
            "batch.run",
            ModalContent {
                header,
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            self.batch.ui.run_scroll.clone(),
        )
    }

    /// The state line, determinate progress bar, quick trust jump, and state explanation.
    fn batch_run_status(&self, page: &BatchRunPage, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let tone = run_state_tone(page.state());
        let pending_trust = page.pending_trust_hosts();
        let failed = page.failed_hosts();
        let text = self.batch_run_progress_label(page);
        let name = page.confirmed().task().name().map(str::to_owned);
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .debug_selector(|| "batch.run.status".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .children(name.map(|name| {
                        div()
                            .id("batch.run.name")
                            .debug_selector(|| "batch.run.name".to_owned())
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .tooltip(components::tooltip(name.clone()))
                            .child(name)
                    }))
                    .child(components::status_words(
                        self.batch_run_label(page.state()),
                        tone,
                        metrics,
                    ))
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "batch.run.progress".to_owned())
                            .child(SharedString::from(text)),
                    )
                    .when(failed > 0, |row| {
                        let label = copy::fill_count(
                            self.batch_label("Review failures · {count}", "查看失败主机 · {count}"),
                            failed,
                        );
                        row.child(
                            components::compact_button(label, Variant::Ghost, metrics)
                                .id("batch.run.failed")
                                .debug_selector(|| "batch.run.failed".into())
                                .tooltip(components::tooltip(ux.batch_filter_failed))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.filter_batch_run(Some(BatchHostFilter::Failed), true, cx);
                                })),
                        )
                    })
                    .when(pending_trust > 0, |row| {
                        row.child(
                            components::compact_button(
                                copy::fill(
                                    ux.batch_pending_trust_jump,
                                    &[("count", &pending_trust.to_string())],
                                ),
                                Variant::Ghost,
                                metrics,
                            )
                            .id("batch.run.pending_trust")
                            .debug_selector(|| "batch.run.pending_trust".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.filter_batch_run(
                                        Some(BatchHostFilter::PendingTrust),
                                        true,
                                        cx,
                                    );
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .debug_selector(|| "batch.run.progress.bar".to_owned())
                    .child(components::progress_bar(
                        "batch.run.progress.bar",
                        components::Progress::Determinate(page.progress_fraction()),
                        metrics,
                    )),
            );
        // The state's own sentence, where it changes what the user expects: a pause is
        // not a stop, and a cancel is a request until the remote command has ended.
        let explanation = match page.state() {
            RunState::Paused => Some(ux.batch_run_paused),
            RunState::Cancelling => Some(ux.batch_run_cancelling),
            _ => None,
        };
        if let Some(explanation) = explanation {
            column = column.child(
                components::banner(tone, metrics)
                    .debug_selector(|| "batch.run.explanation".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(explanation),
            );
        }
        column
    }

    /// Pause, resume, cancel, retry and close, in the state the run allows.
    fn batch_run_controls(&self, page: &BatchRunPage, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let finished = page.is_finished();
        let mut controls = div()
            .flex()
            .items_center()
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .debug_selector(|| "batch.run.controls".to_owned());
        if finished && page.is_update_check() {
            let count = page.upgrade_selection.len();
            let label = format!(
                "{} ({count})",
                self.batch_label("Review upgrades", "升级已选")
            );
            controls = controls.child(
                components::button_with_state(
                    label,
                    Variant::Primary,
                    if count == 0 {
                        ControlState::Disabled
                    } else {
                        ControlState::Resting
                    },
                    metrics,
                )
                .id("batch.upgrade.review")
                .debug_selector(|| "batch.upgrade.review".into())
                .when(count > 0, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        this.batch.ui.queue_after = None;
                        this.batch.ui.review_scroll.set_offset(Default::default());
                        this.batch.ui.review_targets.set_offset(Default::default());
                        this.batch.review_upgrade();
                        this.field_focus_pending = Some(this.root_focus.clone());
                        cx.notify();
                    }))
                }),
            );
        }
        if !finished {
            let cancelling = page.state() == RunState::Cancelling;
            if page.state() == RunState::Paused {
                controls = controls.child(
                    components::compact_button(ux.batch_run_resume, Variant::Ghost, metrics)
                        .id("batch.run.resume")
                        .debug_selector(|| "batch.run.resume".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.resume_batch(cx);
                        })),
                );
            } else {
                controls = controls.child(
                    components::button_with_state(
                        ux.batch_run_pause,
                        Variant::Ghost,
                        if cancelling {
                            ControlState::Disabled
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::SNUG))
                    .text_size(metrics.caption_size())
                    .id("batch.run.pause")
                    .debug_selector(|| "batch.run.pause".to_owned())
                    .when(!cancelling, |button| {
                        button.on_click(cx.listener(|this, _event, _window, cx| {
                            this.pause_batch(cx);
                        }))
                    }),
                );
            }
            controls = controls.child(
                components::button_with_state(
                    if cancelling {
                        self.batch_run_label(RunState::Cancelling)
                    } else {
                        ux.batch_run_cancel
                    },
                    Variant::Ghost,
                    if cancelling {
                        ControlState::Disabled
                    } else {
                        ControlState::Resting
                    },
                    metrics,
                )
                .h(metrics.compact_control_height())
                .px(metrics.space(spacing::SNUG))
                .text_size(metrics.caption_size())
                .id("batch.run.cancel")
                .debug_selector(|| "batch.run.cancel".to_owned())
                .when(!cancelling, |button| {
                    button.on_click(cx.listener(|this, _event, _window, cx| {
                        this.cancel_batch(cx);
                    }))
                }),
            );
        }
        if page.can_retry() && library::unfinished_hosts(page.run()) > 0 {
            controls = controls.child(
                components::compact_button(ux.batch_run_retry, Variant::Ghost, metrics)
                    .id("batch.run.retry")
                    .debug_selector(|| "batch.run.retry".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.retry_batch(cx);
                    })),
            );
        }
        // The report of the run can leave the application as text, with the credentials
        // taken out (R13). It is at hand once something failed, and in the "⋯" until then.
        controls = controls.children(run_failed(page.run()).then(|| {
            components::compact_button(ux.batch_diagnostics_copy, Variant::Ghost, metrics)
                .id("batch.run.diagnostics")
                .debug_selector(|| "batch.run.diagnostics".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    let Some(run) = this.batch.run().map(|page| page.run().clone()) else {
                        return;
                    };
                    this.copy_batch_diagnostics(&run, cx);
                }))
        }));
        if finished {
            controls = controls.child(
                components::compact_button(
                    if self.batch.has_command_draft(cx) {
                        self.batch_label("Back to draft", "返回草稿")
                    } else {
                        ux.batch_close
                    },
                    if page.is_update_check() {
                        Variant::Ghost
                    } else {
                        Variant::Primary
                    },
                    metrics,
                )
                .id("batch.run.close.action")
                .debug_selector(|| "batch.run.close.action".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.dismiss_batch(cx);
                })),
            );
        } else {
            // Leaving is not stopping: the runner keeps its page and the top bar
            // indicator brings this one back, with the chosen host and its output
            // still in place (R11, R13).
            controls = controls.child(
                components::compact_button(
                    self.batch_label("Run in background", "转入后台"),
                    Variant::Primary,
                    metrics,
                )
                .id("batch.run.background")
                .debug_selector(|| "batch.run.background".to_owned())
                .tooltip(components::tooltip(SharedString::from(
                    ux.batch_run_background_hint,
                )))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.background_batch(cx);
                })),
            );
        }
        controls
    }

    /// One row per host (virtualized via `uniform_list`), with search, status/trust filters,
    /// its steps, its exit results and its reason.
    fn batch_run_hosts(&self, page: &BatchRunPage, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let selected = page.selected();
        let active_filter = self.batch.run_host_filter();
        let mut filter_bar = None;
        if page.total_hosts() > 1 || page.pending_trust_hosts() > 0 {
            let pill = |selector: &'static str,
                        label: &'static str,
                        choice: Option<BatchHostFilter>,
                        cx: &mut Context<Self>| {
                components::segment(label, active_filter == choice, metrics)
                    .px(metrics.space(spacing::NARROW))
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.filter_batch_run(choice, false, cx);
                    }))
            };
            let mut pills = components::segmented_lines(metrics)
                .debug_selector(|| "batch.run.filters".to_owned())
                .child(pill("batch.run.filter.all", ux.batch_filter_all, None, cx));
            for filter in BatchHostFilter::ALL
                .into_iter()
                .filter(|&filter| page.offers_filter(filter))
            {
                let (sel, label) = match filter {
                    BatchHostFilter::Failed => ("batch.run.filter.failed", ux.batch_filter_failed),
                    BatchHostFilter::PendingTrust => {
                        ("batch.run.filter.trust", ux.batch_filter_trust)
                    }
                    BatchHostFilter::Waiting => {
                        ("batch.run.filter.waiting", ux.batch_filter_waiting)
                    }
                    BatchHostFilter::Running => {
                        ("batch.run.filter.running", ux.batch_filter_running)
                    }
                    BatchHostFilter::Done => ("batch.run.filter.done", ux.batch_filter_done),
                };
                pills = pills.child(pill(sel, label, Some(filter), cx));
            }
            filter_bar = Some(pills);
        }
        let search_box = (page.total_hosts() > 1).then(|| {
            div()
                .w_full()
                .debug_selector(|| "batch.run.search".to_owned())
                .child(self.batch_run_search.clone())
        });
        let query = self.batch_run_search.read(cx).text().to_owned();
        let matching_hosts: Vec<_> = page
            .matching_hosts(active_filter, &query)
            .into_iter()
            .map(|host| host.target().host_id())
            .collect();
        let list_el: AnyElement = if matching_hosts.is_empty() {
            components::empty_state(
                Icon::Search,
                ux.batch_filtered_empty,
                None,
                Some(
                    components::compact_button(ux.batch_clear_filters, Variant::Secondary, metrics)
                        .id("batch.run.clear_filters")
                        .debug_selector(|| "batch.run.clear_filters".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.filter_batch_run(None, true, cx);
                        }))
                        .into_any_element(),
                ),
                metrics,
            )
            .debug_selector(|| "batch.run.hosts.empty".to_owned())
            .into_any_element()
        } else {
            let count = matching_hosts.len();
            let row_height =
                metrics.scale(RUN_HOST_ROW_HEIGHT) + metrics.roomy(0.0, spacing::TIGHT);
            let list_height = (row_height * count as f32).min(metrics.scale(RUN_HOSTS_MAX_HEIGHT));
            let weak: WeakEntity<Self> = cx.entity().downgrade();
            let vlist = uniform_list("batch.run.hosts", count, move |range, _window, app| {
                let Some(view) = weak.upgrade() else {
                    return Vec::new();
                };
                let Some(page) = view.read(app).batch.run() else {
                    return Vec::new();
                };
                let mut items: Vec<AnyElement> = Vec::with_capacity(range.len());
                for index in range {
                    let id = matching_hosts[index];
                    let Some(host) = page.run().host(id) else {
                        continue;
                    };
                    let question = page.question(id);
                    let is_selected = selected == Some(id);
                    let shell = view.read(app);
                    let progress = shell.batch_step_progress(page.run(), host);
                    let tooltip = format!(
                        "{} · {}",
                        host.target().label(),
                        host.target().destination()
                    );
                    let changed = matches!(
                        question,
                        Some(crate::app::batch::BatchQuestion::HostKey {
                            previous: Some(_),
                            ..
                        })
                    );
                    let active = host
                        .steps()
                        .iter()
                        .find(|step| step.state() == StepState::Running)
                        .and_then(|step| page.run().task().steps().get(step.index() as usize))
                        .filter(|step| step.operation().is_some());
                    let reason = if changed {
                        Some(
                            shell
                                .batch_label(
                                    "Key changed · select to review",
                                    "指纹已变化 · 选择主机核对",
                                )
                                .to_owned(),
                        )
                    } else if question.is_none()
                        && host.state() == HostState::Connecting
                        && active.is_some_and(|step| {
                            step.operation()
                                .is_some_and(shellune_core::MaintenanceStep::reboots)
                        })
                    {
                        Some(
                            shell
                                .batch_label(
                                    "Reconnecting · verifying boot ID",
                                    "正在重新登录并核对启动标识",
                                )
                                .to_owned(),
                        )
                    } else {
                        results::failure_detail(host)
                            .map(str::to_owned)
                            .or_else(|| question.as_ref().map(|q| q.text(ux)))
                            .or_else(|| active.map(|step| shell.step_label(step)))
                    };
                    let summary = page.update_summary(id);
                    let can_upgrade = page.is_finished() && summary.is_some_and(|s| s.count > 0);
                    let reason = if page.is_update_check() && host.state() == HostState::Succeeded {
                        Some(match summary {
                            Some(s) => {
                                let reboot = match s.reboot {
                                    Some(true) => shell.batch_label("Reboot required", "需要重启"),
                                    Some(false) => {
                                        shell.batch_label("No reboot requested", "未请求重启")
                                    }
                                    None => shell.batch_label("Reboot unknown", "重启状态未知"),
                                };
                                format!(
                                    "{} {} · {reboot}",
                                    s.count,
                                    shell.batch_label("updates", "个可更新")
                                )
                            }
                            None => shell
                                .batch_label("Count unknown · see output", "数量未知 · 查看输出")
                                .to_owned(),
                        })
                    } else if host.state() == HostState::Failed
                        && (page.is_update_check() || reason.is_none())
                    {
                        page.output(id)
                            .and_then(|o| {
                                o.lines()
                                    .iter()
                                    .rev()
                                    .find(|l| l.is_error() && !l.text.trim().is_empty())
                            })
                            .map(|l| l.text.clone())
                            .or(reason)
                    } else if !page.is_update_check() && reason.is_none() {
                        page.output(id)
                            .and_then(|o| {
                                o.lines().iter().rev().find(|l| !l.text.trim().is_empty())
                            })
                            .map(|l| l.text.clone())
                    } else {
                        reason
                    };
                    let weak_toggle = weak.clone();
                    let weak_select = weak.clone();
                    let mut top_row = div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .w_full()
                        .min_w_0()
                        .when(can_upgrade, |row| {
                            row.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "batch.upgrade.select.{}.{id}",
                                        page.run().id()
                                    )))
                                    .debug_selector(move || format!("batch.upgrade.select.{index}"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = weak_toggle.update(cx, |this, cx| {
                                            this.batch.toggle_upgrade(id);
                                            cx.notify();
                                        });
                                    })
                                    .child(components::checkbox_box(
                                        page.upgrade_selection.contains(&id),
                                        metrics,
                                    )),
                            )
                        })
                        .child(results::host_identity(host.target(), metrics))
                        .child(results::host_status(host.state(), metrics, ux));
                    if question.is_some() && !changed {
                        let request = TrustRequest::new(page, id);
                        let weak_accept = weak.clone();
                        let weak_decline = weak.clone();
                        top_row = top_row.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(metrics.space(spacing::HAIRLINE))
                                .debug_selector(move || format!("batch.run.question.{index}"))
                                .child(
                                    components::compact_button(
                                        ux.batch_trust_accept,
                                        Variant::Secondary,
                                        metrics,
                                    )
                                    .id(request.button_id("batch.run.accept"))
                                    .debug_selector(move || format!("batch.run.accept.{index}"))
                                    .on_click(
                                        move |_event, _window, cx| {
                                            cx.stop_propagation();
                                            let _ = weak_accept.update(cx, |this, cx| {
                                                this.answer_batch_trust(
                                                    request,
                                                    TrustAction::Accept,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                                .child(
                                    components::compact_button(
                                        ux.batch_trust_decline,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .id(request.button_id("batch.run.decline"))
                                    .debug_selector(move || format!("batch.run.decline.{index}"))
                                    .on_click(
                                        move |_event, _window, cx| {
                                            cx.stop_propagation();
                                            let _ = weak_decline.update(cx, |this, cx| {
                                                this.answer_batch_trust(
                                                    request,
                                                    TrustAction::Decline,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                ),
                        );
                    }
                    let row = components::list_row_frame(
                        if is_selected {
                            ControlState::Selected
                        } else {
                            ControlState::Resting
                        },
                        metrics,
                    )
                    .flex_col()
                    .items_start()
                    .justify_center()
                    .py(metrics.space(spacing::HALF))
                    .h(row_height - metrics.space(spacing::HAIRLINE))
                    .overflow_hidden()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .id(SharedString::from(format!(
                        "batch.run.host.{}.{id}",
                        page.run().id()
                    )))
                    .cursor_pointer()
                    .tooltip(components::tooltip(tooltip))
                    .debug_selector(move || format!("batch.run.host.{index}"))
                    .on_click(move |_, _, cx| {
                        let _ = weak_select.update(cx, |this, cx| {
                            this.batch.select_host(id);
                            cx.notify();
                        });
                    })
                    .child(top_row)
                    .child(shell.batch_result_line(
                        "batch.run",
                        index,
                        progress,
                        reason,
                        metrics,
                    ));
                    items.push(
                        div()
                            .h(row_height)
                            .pb(metrics.space(spacing::HAIRLINE))
                            .child(row)
                            .into_any_element(),
                    );
                }
                items
            })
            .track_scroll(self.batch_run_hosts_scroll.clone())
            .h_full()
            .w_full()
            .debug_selector(|| "batch.run.hosts".to_owned());
            div()
                .relative()
                .h(list_height)
                .w_full()
                .overflow_hidden()
                .child(vlist)
                .child(crate::app::scrollbar::for_list(
                    "batch.run.hosts.scrollbar",
                    &self.batch_run_hosts_scroll,
                ))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(metrics.scale(RUN_HOSTS_MIN_WIDTH))
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .children(search_box)
            .children(filter_bar)
            .child(list_el)
    }

    /// The output of one host and the times of its steps.
    fn batch_run_side(&self, page: &BatchRunPage, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let mut column = div()
            .flex()
            .flex_col()
            .when(self.batch_output_expanded, |el| el.w_full())
            .when(!self.batch_output_expanded, |el| {
                el.flex_1().min_w(metrics.scale(RUN_SIDE_MIN_WIDTH))
            })
            .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
            .debug_selector(|| "batch.run.side".to_owned());
        let Some(host) = page.selected() else {
            return column;
        };
        let (heading, output) = self.batch_output_sections(
            results::OutputPane::Live {
                update_check: page.is_update_check(),
            },
            page.run().id(),
            host,
            page.output(host),
            cx,
        );
        let changed = matches!(
            page.question(host),
            Some(crate::app::batch::BatchQuestion::HostKey {
                previous: Some(_),
                ..
            })
        );
        let mut heading = Some(heading);
        if !changed {
            column = column.children(heading.take());
        }
        if let Some(record) = page.run().host(host) {
            column = column.child(
                components::form_hint(
                    format!(
                        "{} · {}",
                        record.target().label(),
                        record.target().destination()
                    ),
                    metrics,
                )
                .debug_selector(|| "batch.run.output.host".into()),
            );
            if let Some(reason) = results::failure_detail(record) {
                column = column.child(components::form_hint(redact_batch_text(reason), metrics));
            }
        }
        if let Some(crate::app::batch::BatchQuestion::HostKey {
            label,
            previous: Some(previous),
            algorithm,
            fingerprint,
        }) = page.question(host)
        {
            column = column
                .child(self.changed_key_review(
                    TrustRequest::new(page, host),
                    label,
                    previous,
                    algorithm,
                    fingerprint,
                    cx,
                ))
                .children(heading);
        } else if let Some(question) = page.question(host) {
            let request = TrustRequest::new(page, host);
            column = column.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "batch.run.side.question".to_owned())
                    .flex_col()
                    .items_start()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(question.text(ux))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                components::compact_button(
                                    ux.batch_trust_accept,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id(request.button_id("batch.run.side.accept"))
                                .debug_selector(|| "batch.run.side.accept".to_owned())
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.answer_batch_trust(request, TrustAction::Accept, cx);
                                    },
                                )),
                            )
                            .child(
                                components::compact_button(
                                    ux.batch_trust_decline,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id(request.button_id("batch.run.side.decline"))
                                .debug_selector(|| "batch.run.side.decline".to_owned())
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.answer_batch_trust(request, TrustAction::Decline, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }
        column = column.child(output).child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .debug_selector(|| "batch.run.timeline".to_owned())
                .child(components::section_label(ux.batch_run_timeline, metrics)),
        );
        let Some(record) = page.run().host(host) else {
            return column;
        };
        let start = page.run().started_at_unix();
        for (index, step) in record.steps().iter().enumerate() {
            let time = page.time_of(host, step.index());
            let command = page
                .confirmed()
                .task()
                .steps()
                .get(index)
                .map(|step| self.step_label(step))
                .unwrap_or_default();
            let offsets = match (time.started, time.finished) {
                (Some(started), Some(finished)) => format!(
                    "{} → {}",
                    offset_text(start, started),
                    offset_text(start, finished)
                ),
                (Some(started), None) => offset_text(start, started),
                _ => String::new(),
            };
            column = column.child(self.batch_timeline_entry("batch.run", step, command, offsets));
        }
        column
    }
}

/// A clock offset from the run's start, which is what a timeline reads as.
fn offset_text(start: u64, at: u64) -> String {
    format!("+{}s", at.saturating_sub(start))
}

/// Debug selector of one failure policy segment.
fn batch_policy_selector(policy: FailurePolicy) -> &'static str {
    match policy {
        FailurePolicy::SkipHost => "batch.failure.skip",
        FailurePolicy::StopAfterFailure => "batch.failure.stop",
    }
}

/// The sentence for a run state.
fn run_state_text(state: RunState, ux: &UxStrings) -> &'static str {
    match state {
        RunState::Running => ux.batch_run_running,
        RunState::Paused => ux.batch_run_paused,
        RunState::Cancelling => ux.batch_run_cancelling,
        RunState::Completed => ux.batch_run_completed,
        RunState::Failed => ux.batch_run_failed,
        RunState::Cancelled => ux.batch_run_cancelled,
        RunState::Interrupted => ux.batch_run_interrupted,
    }
}

/// Whether a run has something to report: a host that failed, or an end it did not reach.
fn run_failed(run: &shellune_core::BatchRun) -> bool {
    matches!(run.state(), RunState::Failed | RunState::Interrupted)
        || run
            .hosts()
            .iter()
            .any(|host| BatchHostFilter::Failed.matches(host.state()))
}

/// The tone of a run state: a state is never told by colour alone, but the colour has to
/// agree with the word beside it.
fn run_state_tone(state: RunState) -> Tone {
    match state {
        RunState::Running => Tone::Accent,
        RunState::Paused | RunState::Cancelling => Tone::Warning,
        RunState::Completed => Tone::Positive,
        RunState::Failed | RunState::Interrupted => Tone::Danger,
        RunState::Cancelled => Tone::Neutral,
    }
}

/// The sentence for one host's state.
fn host_state_text(state: HostState, ux: &UxStrings) -> &'static str {
    match state {
        HostState::Queued => ux.batch_host_queued,
        HostState::Connecting => ux.batch_host_connecting,
        HostState::Running => ux.batch_host_running,
        HostState::WaitingForUser => ux.batch_host_waiting,
        HostState::Succeeded => ux.batch_host_succeeded,
        HostState::Failed => ux.batch_host_failed,
        HostState::Cancelled => ux.batch_host_cancelled,
        HostState::Skipped => ux.batch_host_skipped,
        HostState::Interrupted => ux.batch_host_interrupted,
    }
}

/// The tone of one host's state.
fn host_state_tone(state: HostState) -> Tone {
    match state {
        HostState::Queued | HostState::Connecting | HostState::Running => Tone::Accent,
        HostState::WaitingForUser => Tone::Warning,
        HostState::Succeeded => Tone::Positive,
        HostState::Failed | HostState::Interrupted => Tone::Danger,
        HostState::Cancelled | HostState::Skipped => Tone::Neutral,
    }
}

/// The sentence for one step's state.
fn step_state_text(state: StepState, ux: &UxStrings) -> &'static str {
    match state {
        StepState::Pending => ux.batch_step_pending,
        StepState::Running => ux.batch_step_running,
        StepState::Succeeded => ux.batch_step_succeeded,
        StepState::Failed => ux.batch_step_failed,
        StepState::Skipped => ux.batch_step_skipped,
        StepState::Cancelled => ux.batch_step_cancelled,
        StepState::AlreadyDone => ux.batch_step_already_done,
        StepState::Interrupted => ux.batch_step_interrupted,
    }
}

/// The tone of one step's state.
fn step_state_tone(state: StepState) -> Tone {
    match state {
        StepState::Pending | StepState::AlreadyDone => Tone::Neutral,
        StepState::Running => Tone::Accent,
        StepState::Succeeded => Tone::Positive,
        StepState::Failed | StepState::Interrupted => Tone::Danger,
        StepState::Skipped | StepState::Cancelled => Tone::Neutral,
    }
}
// ---------------------------------------------------------------------------
// A run with no network (tests and the capture)
// ---------------------------------------------------------------------------

/// A batch run that produces real runner state without a network.
///
/// The runner, its scheduler, its events, the fold and the page are the production ones;
/// only the transport is a fixture. That is what makes a shot of a running page evidence
/// about this page rather than about a mock: [BatchRunner] really ran, and the host, step
/// and output states came from it.
///
/// The one addition is a gate: a fixture command can hold until the gate is released, so
/// the state a shot shows does not move between the two frames the capture compares. A
/// cancelled run keeps saying cancelling until the command ends, which the gate decides,
/// so that state can be photographed instead of raced.
#[cfg(any(test, feature = "ui-capture"))]
pub mod fixture {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    use shellune_core::{BatchTarget, OutputStream};
    use shellune_ssh::batch::{HostControl, HostTransport, StepFailure, TransportFactory};

    /// The handle the caller of a fixture keeps: while it is held, held commands wait.
    pub struct Gate {
        inner: Arc<GateInner>,
    }

    impl Gate {
        /// A closed gate.
        #[must_use]
        pub fn new() -> Self {
            Self {
                inner: Arc::new(GateInner {
                    open: Mutex::new(false),
                    ready: Condvar::new(),
                }),
            }
        }

        /// Lets every waiting command end, and every later one too.
        pub fn release(&self) {
            let mut open = match self.inner.open.lock() {
                Ok(open) => open,
                Err(poisoned) => poisoned.into_inner(),
            };
            *open = true;
            self.inner.ready.notify_all();
        }
    }

    impl Default for Gate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            // A fixture that goes away must not leave a command blocked forever: the
            // threads that would wait belong to the runner this fixture started.
            self.release();
        }
    }

    pub(super) struct GateInner {
        open: Mutex<bool>,
        ready: Condvar,
    }

    fn wait(gate: &GateInner) {
        let mut open = match gate.open.lock() {
            Ok(open) => open,
            Err(poisoned) => poisoned.into_inner(),
        };
        while !*open {
            open = match gate.ready.wait(open) {
                Ok(open) => open,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
    }

    /// What one command of the fixture does.
    #[derive(Clone, Debug, Default)]
    pub struct StepScript {
        /// What it writes to the standard output.
        pub stdout: String,
        /// What it writes to the error stream.
        pub stderr: String,
        /// The exit status it reports.
        pub exit: u32,
        /// Whether it waits for the gate before it ends.
        pub hold: bool,
    }

    impl StepScript {
        /// A command that prints one line and succeeds.
        #[must_use]
        pub fn ok(stdout: impl Into<String>) -> Self {
            Self {
                stdout: stdout.into(),
                ..Self::default()
            }
        }

        /// A command that prints an error and fails with a status.
        #[must_use]
        pub fn failing(exit: u32, stderr: impl Into<String>) -> Self {
            Self {
                stderr: stderr.into(),
                exit,
                ..Self::default()
            }
        }

        /// A command that prints one line and then waits for the gate.
        #[must_use]
        pub fn holding(stdout: impl Into<String>) -> Self {
            Self {
                stdout: stdout.into(),
                hold: true,
                ..Self::default()
            }
        }
    }

    /// What one host of the fixture runs, in order.
    #[derive(Clone, Debug, Default)]
    pub struct HostScript {
        /// Its steps.
        pub steps: Vec<StepScript>,
        /// Present a changed identity on the first reconnection.
        pub changed_key: bool,
    }

    impl HostScript {
        /// A host that runs the given steps.
        #[must_use]
        pub fn new(steps: Vec<StepScript>) -> Self {
            Self {
                steps,
                changed_key: false,
            }
        }
    }

    /// Which host runs what, by the label the task snapshot carries.
    #[derive(Clone, Debug, Default)]
    pub struct Plan {
        hosts: BTreeMap<String, HostScript>,
    }

    impl Plan {
        /// A plan with no host in it yet.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Gives one host its script.
        #[must_use]
        pub fn host(mut self, label: impl Into<String>, script: HostScript) -> Self {
            self.hosts.insert(label.into(), script);
            self
        }

        /// Gives every named host the same script.
        #[must_use]
        pub fn every(mut self, labels: &[&str], script: HostScript) -> Self {
            for label in labels {
                self.hosts.insert((*label).to_owned(), script.clone());
            }
            self
        }
    }

    /// The factory that hands the runner one fixture transport per target.
    pub struct Factory {
        plan: Arc<Plan>,
        gate: Arc<GateInner>,
        opens: Arc<AtomicUsize>,
    }

    impl Factory {
        /// A factory for a plan and the gate its commands wait on.
        #[must_use]
        pub fn new(plan: Arc<Plan>, gate: &Gate) -> Self {
            Self {
                plan,
                gate: Arc::clone(&gate.inner),
                opens: Arc::new(AtomicUsize::new(0)),
            }
        }

        /// How many transports the runner asked for, which is how many hosts it tried to
        /// reach. A preview that was never confirmed leaves this at zero.
        #[cfg(test)]
        #[must_use]
        pub fn opens(&self) -> usize {
            self.opens.load(Ordering::SeqCst)
        }
    }

    impl TransportFactory for Factory {
        fn open(&self, target: &BatchTarget) -> Result<Box<dyn HostTransport>, String> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let script = self
                .plan
                .hosts
                .get(target.label())
                .cloned()
                .unwrap_or_default();
            Ok(Box::new(Transport {
                script,
                at: 0,
                gate: Arc::clone(&self.gate),
            }))
        }
    }

    struct Transport {
        script: HostScript,
        at: usize,
        gate: Arc<GateInner>,
    }

    impl HostTransport for Transport {
        fn connect(&mut self, control: &HostControl) -> Result<(), String> {
            if self.at > 0
                && std::mem::take(&mut self.script.changed_key)
                && control.ask(shellune_ssh::batch::TrustQuestion::ChangedKey {
                    label: "build-01 · 192.0.2.11:22".to_owned(),
                    previous: "SHA256:DU0H8deV72i0ZwQxZScRwZ9bFtPb1jLuQrCk4NG8m7M".to_owned(),
                    algorithm: "ssh-ed25519".to_owned(),
                    fingerprint: "SHA256:dI44ZYAsaQ2ZpPY8ZArH5KnDH28UfPh1YEu6e97ZwCs".to_owned(),
                }) != Some(true)
            {
                return Err("Key rejected".into());
            }
            Ok(())
        }

        fn exec(
            &mut self,
            _command: &str,
            control: &HostControl,
            output: &mut dyn FnMut(OutputStream, &[u8]),
        ) -> Result<Option<u32>, StepFailure> {
            let step = self
                .script
                .steps
                .get(self.at)
                .cloned()
                .unwrap_or_else(|| StepScript::ok(""));
            self.at += 1;
            if !step.stdout.is_empty() {
                output(OutputStream::Stdout, step.stdout.as_bytes());
            }
            if !step.stderr.is_empty() {
                output(OutputStream::Stderr, step.stderr.as_bytes());
            }
            if step.hold {
                wait(&self.gate);
            }
            if control.is_cancelled() {
                return Err(StepFailure::Cancelled);
            }
            Ok(Some(step.exit))
        }

        fn disconnect(&mut self) {}
    }
}

#[cfg(any(test, feature = "ui-capture"))]
impl ShelluneView {
    /// The batch panel, for a test or a scenario that reads the state a shot is of.
    pub fn batch_panel(&self) -> &crate::app::batch::BatchPanel {
        &self.batch
    }

    /// Opens the preview for what the selection and the scope mean right now.
    pub fn capture_batch_preview(&mut self, cx: &mut Context<Self>) {
        self.open_batch_preview(cx);
    }

    /// Selects the first hosts the filters keep, as the list's own control does (R18).
    pub fn capture_batch_select(&mut self, count: usize, cx: &mut Context<Self>) {
        let list = self
            .hosts
            .list(&self.book, &self.groups, &|id| self.host_is_open(id));
        let picked: Vec<HostId> = list
            .ids_in_scope(self.hosts.scope())
            .iter()
            .copied()
            .take(count)
            .collect();
        self.hosts.select(picked);
        cx.notify();
    }

    /// Confirms the preview with a fixture that never dials.
    ///
    /// Returns the factory, so a caller can show that no transport was opened before the
    /// confirmation and one per host after it, and the gate that lets the fixture's
    /// commands end.
    pub fn capture_batch_start(
        &mut self,
        plan: fixture::Plan,
        cx: &mut Context<Self>,
    ) -> (std::sync::Arc<fixture::Factory>, fixture::Gate) {
        let gate = fixture::Gate::new();
        let factory = std::sync::Arc::new(fixture::Factory::new(std::sync::Arc::new(plan), &gate));
        let shared: std::sync::Arc<dyn shellune_ssh::batch::TransportFactory> = factory.clone();
        let _ = self.batch.confirm(cx, shared);
        self.batch_polling = false;
        (factory, gate)
    }

    /// Types one command per step into the preview, adding the steps a person would add.
    ///
    /// # Errors
    ///
    /// Returns the model's refusal when a step cannot be added, such as the step limit.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn capture_batch_commands(
        &mut self,
        commands: &[&str],
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        while self.batch.steps().len() < commands.len() {
            self.batch.add_step(cx).map_err(|error| error.to_string())?;
        }
        for (field, command) in self.batch.steps().iter().zip(commands) {
            field.update(cx, |field, cx| field.replace_all(command, cx));
        }
        cx.notify();
        Ok(())
    }

    /// Pauses the run on screen.
    #[cfg(feature = "ui-capture")]
    pub fn capture_batch_pause(&mut self, cx: &mut Context<Self>) {
        self.pause_batch(cx);
    }

    /// Asks the run on screen to stop.
    #[cfg(feature = "ui-capture")]
    pub fn capture_batch_cancel(&mut self, cx: &mut Context<Self>) {
        self.cancel_batch(cx);
    }

    /// Opens the saved tasks, for a test or a shot.
    pub fn capture_batch_library(&mut self, cx: &mut Context<Self>) {
        self.open_batch_library(cx);
    }

    /// Writes maintenance steps into the preview and asks to run them, which opens their
    /// review. With `start` the review is confirmed on a scripted transport by the caller.
    #[cfg(feature = "ui-capture")]
    pub fn capture_batch_maintenance(
        &mut self,
        steps: &[shellune_core::MaintenanceStep],
        cx: &mut Context<Self>,
    ) {
        self.batch.add_maintenance(steps, cx);
        self.confirm_batch(cx);
    }

    /// Opens the templates over the preview, for a shot.
    #[cfg(feature = "ui-capture")]
    pub fn capture_batch_templates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browse_batch_templates(window, cx);
    }

    /// Opens the stored runs, for a test or a shot.
    pub fn capture_batch_history(&mut self, cx: &mut Context<Self>) {
        self.open_batch_history(cx);
    }

    /// Opens the detail of one stored run, by its place in the list the filter keeps.
    pub fn capture_batch_stored(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let id = self
            .batch
            .history_visible()
            .get(index)
            .map(|entry| entry.id());
        match id {
            Some(id) => {
                self.open_stored_batch(id, cx);
                true
            }
            None => false,
        }
    }

    /// Leaves the run page with the run still going.
    pub fn capture_batch_background(&mut self, cx: &mut Context<Self>) {
        self.background_batch(cx);
    }

    /// Reads the runner until the page is in a state the caller names, or until the
    /// attempts run out.
    ///
    /// This waits for a fixture command that has already been scripted, not for a
    /// network: what it waits for is the runner's own report.
    pub fn capture_batch_wait(
        &mut self,
        cx: &mut Context<Self>,
        mut done: impl FnMut(&ShelluneView) -> bool,
    ) -> bool {
        for _ in 0..600 {
            if done(self) {
                self.batch.normalize_times_for_capture();
                return true;
            }
            self.poll_batch(cx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let arrived = done(self);
        if arrived {
            self.batch.normalize_times_for_capture();
        }
        arrived
    }
}

/// Renders one saved task row inside the virtualized batch library `uniform_list`.
fn batch_library_row_element(
    index: usize,
    task: &shellune_core::BatchTask,
    selected: bool,
    row_height: gpui::Pixels,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
    ux: &UxStrings,
) -> Div {
    let select = weak.clone();
    let name = task.name().unwrap_or(ux.batch_untitled).to_owned();
    let meta = labels::task_meta(ux, task.targets().len(), task.steps().len());
    let row = components::list_row_frame(
        if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        },
        metrics,
    )
    .h(row_height - metrics.space(spacing::HAIRLINE))
    .overflow_hidden()
    .id(SharedString::from(format!(
        "batch.library.row.{}",
        task.id()
    )))
    .debug_selector(move || format!("batch.library.row.{index}"))
    .cursor_pointer()
    .on_click(move |_, _, cx| {
        let _ = select.update(cx, |this, cx| {
            this.batch.select_library_row(index);
            this.clear_library_prompt();
            cx.notify();
        });
    })
    .child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(name)),
            )
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(meta)),
            ),
    );
    div()
        .h(row_height)
        .pb(metrics.space(spacing::HAIRLINE))
        .child(row)
}

/// Renders one stored run row inside the virtualized batch history `uniform_list`.
#[allow(clippy::too_many_arguments)]
fn batch_history_row_element(
    index: usize,
    entry: &crate::app::batch::HistoryEntry,
    selected: bool,
    locale: crate::app::copy::Locale,
    now_unix: u64,
    row_height: gpui::Pixels,
    weak: &WeakEntity<ShelluneView>,
    metrics: Metrics,
    ux: &UxStrings,
) -> Div {
    let id = entry.id();
    let row = components::list_row_frame(
        if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        },
        metrics,
    )
    .h(row_height - metrics.space(spacing::HAIRLINE))
    .overflow_hidden()
    .id(SharedString::from(format!("batch.history.row.{id}")))
    .debug_selector(move || format!("batch.history.row.{index}"));
    let Some(run) = entry.summary() else {
        let row = row.child(
            div()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(id.to_string())),
                )
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::DANGER))
                        .debug_selector(move || format!("batch.history.damaged.{index}"))
                        .child(
                            entry
                                .problem()
                                .map_or_else(|| ux.batch_history_damaged.to_owned(), str::to_owned),
                        ),
                ),
        );
        return div()
            .h(row_height)
            .pb(metrics.space(spacing::HAIRLINE))
            .child(row);
    };
    let name = run
        .task()
        .name()
        .map_or_else(|| ux.batch_untitled.to_owned(), str::to_owned);
    let when = copy::fill(
        ux.batch_history_when,
        &[(
            "time",
            &copy::relative_time(run.started_at_unix(), now_unix, locale),
        )],
    );
    let weak_open = weak.clone();
    let row = row
        .cursor_pointer()
        .on_click(move |_event, _window, cx| {
            let _ = weak_open.update(cx, |this, cx| {
                this.batch.select_history_row(index);
                this.open_stored_batch(id, cx);
            });
        })
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(format!(
                            "{when} · {}",
                            labels::finished_hosts(run, ux)
                        ))),
                ),
        )
        // A run that ended well is the ordinary case and carries no mark.
        .when(run.state() != RunState::Completed, |row| {
            row.child(
                components::status_words(
                    run_state_text(run.state(), ux),
                    run_state_tone(run.state()),
                    metrics,
                )
                .debug_selector(move || format!("batch.history.state.{index}")),
            )
        });
    div()
        .h(row_height)
        .pb(metrics.space(spacing::HAIRLINE))
        .child(row)
}
